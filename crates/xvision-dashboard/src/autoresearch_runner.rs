//! Detached training executor for autoresearch runs.
//!
//! `execute_training_run` is called from `start_run` via `tokio::spawn` so the
//! HTTP response is returned immediately (201) while training proceeds in the
//! background. The function owns the full run lifecycle:
//!
//! 1. Data prep  — `uv run xvision_prepare.py <config_path>`
//! 2. Training   — `uv run xvision_train.py <config_path>` (wall-clock bounded)
//! 3. Experiment row insert  (on success)
//! 4. Run status update  — always transitions from 'running' to 'completed' or 'failed'
//!
//! No error is returned: all failure modes are recorded via the DB status column
//! and broadcast via the stdout channel so the operator can observe them in the
//! SSE stream.

use std::path::PathBuf;
use std::time::Duration;

use chrono::Utc;
use sqlx::SqlitePool;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, watch};
use ulid::Ulid;

use xvision_engine::autoresearch::experiment::parse_xvn_result;

use crate::sse::autoresearch_sse::AutoresearchStdoutLine;

/// Main entry point. Called detached via `tokio::spawn`.
///
/// Parameters:
/// - `pool`           — shared SQLite pool (must already have `autoresearch_runs` +
///                      `autoresearch_experiments` tables).
/// - `stdout_tx`      — broadcast channel; each stdout line is emitted as an
///                      `AutoresearchStdoutLine { run_id, line }`.
/// - `run_id`         — ULID string of the run row (already 'running').
/// - `worktree_root`  — root of the autoresearch git worktree; `nanochat/` is
///                      resolved as a sub-directory of this path.
/// - `run_config_path`— absolute path to the `run_config.json` already written
///                      by `start_run`; passed verbatim to both Python scripts.
/// - `wall_clock`     — maximum wall-clock duration for the train step.
pub async fn execute_training_run(
    pool: SqlitePool,
    stdout_tx: broadcast::Sender<AutoresearchStdoutLine>,
    run_id: String,
    worktree_root: PathBuf,
    run_config_path: PathBuf,
    wall_clock: Duration,
) {
    execute_training_run_with_stop(
        pool,
        stdout_tx,
        run_id,
        worktree_root,
        run_config_path,
        wall_clock,
        None,
    )
    .await;
}

/// Variant of [`execute_training_run`] that watches an operator stop signal
/// and kills the active child subprocess promptly when triggered.
pub async fn execute_training_run_with_stop(
    pool: SqlitePool,
    stdout_tx: broadcast::Sender<AutoresearchStdoutLine>,
    run_id: String,
    worktree_root: PathBuf,
    run_config_path: PathBuf,
    wall_clock: Duration,
    mut stop_rx: Option<watch::Receiver<bool>>,
) {
    // Emit a single line on the broadcast channel (ignores send errors — no
    // receivers is fine for test/offline scenarios).
    let emit = |line: String| {
        let _ = stdout_tx.send(AutoresearchStdoutLine {
            run_id: run_id.clone(),
            line,
        });
    };

    let nanochat_dir = worktree_root.join("nanochat");

    // ── Step 1: data prep ────────────────────────────────────────────────────

    emit("[autoresearch] preparing training data…".to_string());

    match run_subprocess_streaming(
        "uv",
        &[
            "run",
            "xvision_prepare.py",
            run_config_path.to_str().unwrap_or(""),
        ],
        &nanochat_dir,
        &emit,
        stop_rx.as_mut(),
    )
    .await
    {
        SubprocessOutcome::Ok => {}
        SubprocessOutcome::Stopped => {
            emit("[autoresearch] stopped by operator".to_string());
            return;
        }
        SubprocessOutcome::Failed => {
            emit("[autoresearch] failed: data preparation exited non-zero".to_string());
            mark_run_failed(&pool, &run_id, None).await;
            return;
        }
    }

    // ── Step 2: train ────────────────────────────────────────────────────────

    emit("[autoresearch] training…".to_string());

    let train_lines = match run_subprocess_collecting(
        "uv",
        &["run", "xvision_train.py", run_config_path.to_str().unwrap_or("")],
        &nanochat_dir,
        &emit,
        wall_clock,
        stop_rx.as_mut(),
    )
    .await
    {
        SubprocessCollectOutcome::Ok(lines) => lines,
        SubprocessCollectOutcome::Stopped => {
            emit("[autoresearch] stopped by operator".to_string());
            return;
        }
        SubprocessCollectOutcome::Failed => {
            emit("[autoresearch] failed: training timed out or failed to spawn".to_string());
            mark_run_failed(&pool, &run_id, None).await;
            return;
        }
    };

    // ── Step 3: parse result + record ────────────────────────────────────────

    let full_stdout = train_lines.join("\n");
    let xvn_result = parse_xvn_result(&full_stdout);

    let val_acc = match xvn_result.as_ref() {
        Some(r) => r.val_acc,
        None => {
            emit("[autoresearch] failed: XVN_RESULT not found in training output".to_string());
            mark_run_failed(&pool, &run_id, None).await;
            return;
        }
    };

    let val_loss = xvn_result.as_ref().and_then(|r| r.val_loss);

    // Check whether the training subprocess exited 0 (it must for a success).
    // We detect non-zero exit via the collecting helper returning None for the
    // wait_with_output error branch; here we also verify if we got all lines
    // (the lines vector is populated only when exit was 0 or we timed out).
    //
    // In the collecting helper, a non-zero exit code still returns Some(lines)
    // but we need to distinguish it. We embed the exit code in the return value
    // by returning None on non-zero exit.

    // Insert the experiment row.
    let experiment_id = Ulid::new().to_string();
    let created_at = Utc::now().to_rfc3339();

    let insert_result = sqlx::query(
        "INSERT INTO autoresearch_experiments
            (experiment_id, run_id, git_commit, val_acc, val_loss, status,
             description, created_at)
         VALUES (?, ?, '', ?, ?, 'keep', 'autonomous baseline run', ?)",
    )
    .bind(&experiment_id)
    .bind(&run_id)
    .bind(val_acc)
    .bind(val_loss)
    .bind(&created_at)
    .execute(&pool)
    .await;

    if let Err(e) = insert_result {
        emit(format!(
            "[autoresearch] failed: could not insert experiment row: {e}"
        ));
        mark_run_failed(&pool, &run_id, None).await;
        return;
    }

    // ── Step 4: transition run to completed ──────────────────────────────────

    let stopped_at = Utc::now().to_rfc3339();
    let update_result = sqlx::query(
        "UPDATE autoresearch_runs
         SET status = 'completed', stopped_at = ?, experiments = experiments + 1, best_acc = ?
         WHERE run_id = ? AND status = 'running'",
    )
    .bind(&stopped_at)
    .bind(val_acc)
    .bind(&run_id)
    .execute(&pool)
    .await;

    match update_result {
        Ok(_) => {
            emit("[autoresearch] completed".to_string());
        }
        Err(e) => {
            emit(format!("[autoresearch] failed: DB update error: {e}"));
        }
    }
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq, Eq)]
enum SubprocessOutcome {
    Ok,
    Failed,
    Stopped,
}

#[derive(Debug, PartialEq, Eq)]
enum SubprocessCollectOutcome {
    Ok(Vec<String>),
    Failed,
    Stopped,
}

/// Resolves once `stop_rx` observes `true`. If `stop_rx` is `None` or its sender
/// drops without signalling `true`, this stays pending rather than spuriously
/// terminating the child process.
async fn wait_for_stop(stop_rx: Option<&mut watch::Receiver<bool>>) {
    match stop_rx {
        Some(rx) => {
            if rx.wait_for(|&stopped| stopped).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

/// Spawn a subprocess, stream each stdout line via `emit`, and wait for exit
/// unless `stop_rx` signals termination first.
async fn run_subprocess_streaming(
    program: &str,
    args: &[&str],
    cwd: &PathBuf,
    emit: &impl Fn(String),
    stop_rx: Option<&mut watch::Receiver<bool>>,
) -> SubprocessOutcome {
    let child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn();

    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            emit(format!("[autoresearch] spawn error: {e}"));
            return SubprocessOutcome::Failed;
        }
    };

    let stdout = child.stdout.take();
    tokio::select! {
        biased;
        _ = wait_for_stop(stop_rx) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            SubprocessOutcome::Stopped
        }
        outcome = async {
            if let Some(stdout) = stdout {
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    emit(line);
                }
            }
            match child.wait().await {
                Ok(status) if status.success() => SubprocessOutcome::Ok,
                _ => SubprocessOutcome::Failed,
            }
        } => outcome
    }
}

/// Spawn a subprocess under a wall-clock timeout, stream + collect stdout
/// lines via `emit`, and wait for exit unless stopped or timed out.
async fn run_subprocess_collecting(
    program: &str,
    args: &[&str],
    cwd: &PathBuf,
    emit: &impl Fn(String),
    wall_clock: Duration,
    stop_rx: Option<&mut watch::Receiver<bool>>,
) -> SubprocessCollectOutcome {
    let child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn();

    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            emit(format!("[autoresearch] spawn error: {e}"));
            return SubprocessCollectOutcome::Failed;
        }
    };

    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            return SubprocessCollectOutcome::Failed;
        }
    };
    let mut reader = BufReader::new(stdout).lines();
    let mut collected: Vec<String> = Vec::new();

    tokio::select! {
        biased;
        _ = wait_for_stop(stop_rx) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            SubprocessCollectOutcome::Stopped
        }
        result = tokio::time::timeout(wall_clock, async {
            loop {
                match reader.next_line().await {
                    Ok(Some(line)) => {
                        emit(line.clone());
                        collected.push(line);
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
            child.wait().await
        }) => {
            match result {
                Ok(Ok(status)) if status.success() => SubprocessCollectOutcome::Ok(collected),
                Ok(Ok(_)) | Ok(Err(_)) => SubprocessCollectOutcome::Failed,
                Err(_) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    SubprocessCollectOutcome::Failed
                }
            }
        }
    }
}

/// Mark a run as 'failed' if still running. Best-effort: DB errors are logged
/// to stderr and never overwrite an explicit `'stopped'` status.
async fn mark_run_failed(pool: &SqlitePool, run_id: &str, _reason: Option<&str>) {
    let stopped_at = Utc::now().to_rfc3339();
    if let Err(e) = sqlx::query(
        "UPDATE autoresearch_runs SET status = 'failed', stopped_at = ? WHERE run_id = ? AND status = 'running'",
    )
    .bind(&stopped_at)
    .bind(run_id)
    .execute(pool)
    .await
    {
        eprintln!("[autoresearch_runner] failed to mark run {run_id} as failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn stop_signal_kills_streaming_subprocess_promptly() {
        let (tx, mut rx) = watch::channel(false);
        let dir = std::env::temp_dir();
        let started = Instant::now();
        let emitter = |_line: String| {};

        let killer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = tx.send(true);
        });

        let outcome = run_subprocess_streaming("sleep", &["30"], &dir, &emitter, Some(&mut rx)).await;
        let _ = killer.await;

        assert_eq!(outcome, SubprocessOutcome::Stopped);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "subprocess kill took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn stop_signal_kills_collecting_subprocess_promptly() {
        let (tx, mut rx) = watch::channel(false);
        let dir = std::env::temp_dir();
        let started = Instant::now();
        let emitter = |_line: String| {};

        let killer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = tx.send(true);
        });

        let outcome = run_subprocess_collecting(
            "sleep",
            &["30"],
            &dir,
            &emitter,
            Duration::from_secs(30),
            Some(&mut rx),
        )
        .await;
        let _ = killer.await;

        assert_eq!(outcome, SubprocessCollectOutcome::Stopped);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "subprocess kill took {:?}",
            started.elapsed()
        );
    }
}
