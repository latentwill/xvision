//! Automatic DPO / PRM Dataset Factory over MAP-Elites + Multi-Lens Judges.
//!
//! Harvests structured preference pairs (`prompt`, `chosen_response`, `rejected_response`)
//! and Process Reward Model (`prm_steps`) traces from three complementary sources:
//!   A. `autooptimizer_tournament_contrasts`: `(Parent Spec, Child A, Child B, 3-Lens
//!      Judge Scores, Deterministic Gate Verdict)`, flagging `JUDGE_MISMATCH` whenever
//!      a specialist lens persona disagreed with the backtest gate.
//!   B. `autooptimizer_map_elites` + `lineage_nodes` + `autooptimizer_gate_records`:
//!      cross-cell archive contrasts and same-parent accepted-vs-rejected mutation pairs.
//!   C. `autooptimizer_findings` (`code = 'JUDGE_MISMATCH'`) joined with gate records:
//!      retroactive preference pairs where the deterministic gate exposed judge bias.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, SqlitePool};

use super::blob_store::BlobStore;
use super::content_hash::ContentHash;
use super::mutator::{empty_mutation, MutationDiff};
use super::tournament::{BordaVote, CandidateKind, JudgePersona, TournamentCandidate};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContrastCandidate {
    pub index: usize,
    pub kind: CandidateKind,
    pub bundle_hash: String,
    pub borda_score: u32,
    pub diff_json: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LensVoteRecord {
    pub persona: String,
    pub ranking: Vec<usize>,
    pub top_candidate: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TournamentContrastSnapshot {
    pub cycle_id: String,
    pub parent_hash: String,
    pub winner_hash: String,
    pub winner_index: usize,
    pub candidates: Vec<ContrastCandidate>,
    pub lens_votes: Vec<LensVoteRecord>,
    pub map_elites_cell: Option<String>,
    pub gate_verdict: String,
    pub gate_reason: Option<String>,
    pub delta_day: Option<f64>,
    pub delta_holdout: Option<f64>,
    pub judge_mismatch: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrmStepLabel {
    pub step_name: String,
    pub label: String,
    pub score: f64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DpoPreferencePair {
    pub pair_id: String,
    pub source: String,
    pub judge_mismatch: bool,
    pub parent_hash: String,
    pub chosen_hash: String,
    pub rejected_hash: String,
    pub map_elites_cell: Option<String>,
    pub prompt: String,
    pub chosen_response: String,
    pub rejected_response: String,
    pub prm_steps: Vec<PrmStepLabel>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DpoExportSummary {
    pub out_dir: String,
    pub total_pairs: usize,
    pub tournament_contrast_pairs: usize,
    pub map_elites_pairs: usize,
    pub judge_mismatch_pairs: usize,
    pub prm_trace_count: usize,
    pub exported_at: DateTime<Utc>,
}

pub async fn ensure_contrast_schema(pool: &SqlitePool) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS autooptimizer_tournament_contrasts (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            cycle_id TEXT NOT NULL,
            parent_hash TEXT NOT NULL,
            winner_hash TEXT NOT NULL,
            winner_index INTEGER NOT NULL,
            candidates_json TEXT NOT NULL,
            lens_votes_json TEXT NOT NULL,
            map_elites_cell TEXT,
            gate_verdict TEXT NOT NULL,
            gate_reason TEXT,
            delta_day REAL,
            delta_holdout REAL,
            judge_mismatch INTEGER NOT NULL,
            created_at TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await
    .context("create autooptimizer_tournament_contrasts")?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_atc_cycle ON autooptimizer_tournament_contrasts(cycle_id)",
    )
    .execute(pool)
    .await
    .context("create idx_atc_cycle")?;
    Ok(())
}

/// Build a [`TournamentContrastSnapshot`] from tournament outputs and deterministic gate scores.
#[allow(clippy::too_many_arguments)]
pub fn build_tournament_contrast_snapshot(
    cycle_id: &str,
    parent_hash: &ContentHash,
    winner_hash: &ContentHash,
    winner_index: usize,
    candidates: &[TournamentCandidate],
    borda_scores: &[u32; 3],
    per_persona_votes: &[(JudgePersona, BordaVote)],
    map_elites_cell: Option<String>,
    gate_passed: bool,
    gate_reason: Option<String>,
    delta_day: Option<f64>,
    delta_holdout: Option<f64>,
) -> TournamentContrastSnapshot {
    let contrast_candidates = candidates
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            let hash = ContentHash::of_json(
                &serde_json::to_value(&c.strategy).unwrap_or(Value::Null),
            )
            .to_hex();
            ContrastCandidate {
                index: idx,
                kind: c.kind,
                bundle_hash: hash,
                borda_score: borda_scores.get(idx).copied().unwrap_or(0),
                diff_json: serde_json::to_value(&c.diff).unwrap_or(Value::Null),
            }
        })
        .collect();

    let mut any_mismatch = !gate_passed;
    let lens_votes = per_persona_votes
        .iter()
        .map(|(persona, vote)| {
            let top = vote.ranking[0];
            if gate_passed && top != winner_index {
                any_mismatch = true;
            }
            LensVoteRecord {
                persona: persona.label().to_string(),
                ranking: vote.ranking.to_vec(),
                top_candidate: top,
            }
        })
        .collect();

    TournamentContrastSnapshot {
        cycle_id: cycle_id.to_string(),
        parent_hash: parent_hash.to_hex(),
        winner_hash: winner_hash.to_hex(),
        winner_index,
        candidates: contrast_candidates,
        lens_votes,
        map_elites_cell,
        gate_verdict: if gate_passed { "pass" } else { "fail" }.to_string(),
        gate_reason,
        delta_day,
        delta_holdout,
        judge_mismatch: any_mismatch,
        created_at: Utc::now(),
    }
}

pub async fn persist_tournament_contrast(
    pool: &SqlitePool,
    snap: &TournamentContrastSnapshot,
) -> Result<()> {
    ensure_contrast_schema(pool).await?;
    let candidates_json = serde_json::to_string(&snap.candidates)?;
    let lens_votes_json = serde_json::to_string(&snap.lens_votes)?;
    sqlx::query(
        "INSERT INTO autooptimizer_tournament_contrasts (
            cycle_id, parent_hash, winner_hash, winner_index,
            candidates_json, lens_votes_json, map_elites_cell,
            gate_verdict, gate_reason, delta_day, delta_holdout,
            judge_mismatch, created_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&snap.cycle_id)
    .bind(&snap.parent_hash)
    .bind(&snap.winner_hash)
    .bind(snap.winner_index as i64)
    .bind(&candidates_json)
    .bind(&lens_votes_json)
    .bind(&snap.map_elites_cell)
    .bind(&snap.gate_verdict)
    .bind(&snap.gate_reason)
    .bind(snap.delta_day)
    .bind(snap.delta_holdout)
    .bind(i64::from(snap.judge_mismatch))
    .bind(snap.created_at.to_rfc3339())
    .execute(pool)
    .await
    .context("insert autooptimizer_tournament_contrasts")?;
    Ok(())
}

async fn table_exists(pool: &SqlitePool, table_name: &str) -> Result<bool> {
    let row = sqlx::query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ? LIMIT 1")
        .bind(table_name)
        .fetch_optional(pool)
        .await?;
    Ok(row.is_some())
}

async fn load_strategy_summary(blobs: &BlobStore, hash_hex: &str) -> String {
    let Ok(hash) = ContentHash::from_hex(hash_hex) else {
        return format!("{{\"bundle_hash\":\"{hash_hex}\"}}");
    };
    match blobs.get_json(&hash).await {
        Ok(val) => compact_strategy_snapshot(&val),
        Err(_) => format!("{{\"bundle_hash\":\"{hash_hex}\"}}"),
    }
}

fn compact_strategy_snapshot(val: &Value) -> String {
    let mut out = serde_json::Map::new();
    if let Some(m) = val.get("manifest") {
        if let Some(id) = m.get("id") {
            out.insert("id".into(), id.clone());
        }
        if let Some(name) = m.get("display_name") {
            out.insert("display_name".into(), name.clone());
        }
    }
    for key in [
        "risk",
        "filter",
        "mechanistic_config",
        "exit_policy",
        "execution_policy",
    ] {
        if let Some(v) = val.get(key) {
            if !v.is_null() {
                out.insert(key.into(), v.clone());
            }
        }
    }
    serde_json::to_string(&Value::Object(out)).unwrap_or_else(|_| "{}".to_string())
}

fn build_meta_mutation_prompt(
    parent_hash: &str,
    parent_spec: &str,
    map_elites_cell: Option<&str>,
    context_note: &str,
) -> String {
    let cell_label = map_elites_cell.unwrap_or("unspecified");
    format!(
        "You are an Xvision AutoOptimizer Meta-Mutator.\n\
         Target MAP-Elites Cell: {cell_label} | Parent Hash: {parent_hash}\n\
         Context: {context_note}\n\
         Parent Strategy Spec:\n{parent_spec}\n\
         Propose a mechanical MutationDiff JSON that survives execution friction (maker_bps/slippage), \
         drawdown bounds, and multi-regime holdout generalization."
    )
}

async fn harvest_tournament_contrasts(
    pool: &SqlitePool,
    blobs: &BlobStore,
    seen_keys: &mut HashSet<(String, String, String)>,
) -> Result<(Vec<DpoPreferencePair>, usize)> {
    if !table_exists(pool, "autooptimizer_tournament_contrasts").await? {
        return Ok((Vec::new(), 0));
    }
    let rows = sqlx::query(
        "SELECT id, cycle_id, parent_hash, winner_hash, winner_index,
                candidates_json, lens_votes_json, map_elites_cell,
                gate_verdict, gate_reason, delta_day, delta_holdout,
                judge_mismatch, created_at
         FROM autooptimizer_tournament_contrasts
         ORDER BY id ASC",
    )
    .fetch_all(pool)
    .await?;

    let mut pairs = Vec::new();
    let mut mismatch_count = 0usize;

    for row in rows {
        let row_id: i64 = row.get("id");
        let cycle_id: String = row.get("cycle_id");
        let parent_hash: String = row.get("parent_hash");
        let winner_hash: String = row.get("winner_hash");
        let winner_index: i64 = row.get("winner_index");
        let candidates_raw: String = row.get("candidates_json");
        let votes_raw: String = row.get("lens_votes_json");
        let map_elites_cell: Option<String> = row.get("map_elites_cell");
        let gate_verdict: String = row.get("gate_verdict");
        let gate_reason: Option<String> = row.get("gate_reason");
        let delta_day: Option<f64> = row.get("delta_day");
        let delta_holdout: Option<f64> = row.get("delta_holdout");
        let judge_mismatch: bool = row.get::<i64, _>("judge_mismatch") != 0;
        let created_at: String = row.get("created_at");

        let candidates: Vec<ContrastCandidate> =
            serde_json::from_str(&candidates_raw).unwrap_or_default();
        let votes: Vec<LensVoteRecord> = serde_json::from_str(&votes_raw).unwrap_or_default();
        if candidates.len() < 2 {
            continue;
        }

        let parent_spec = load_strategy_summary(blobs, &parent_hash).await;
        let gate_passed = gate_verdict.eq_ignore_ascii_case("pass");

        let mut prm_steps: Vec<PrmStepLabel> = votes
            .iter()
            .map(|v| {
                let agrees = (v.top_candidate as i64 == winner_index) == gate_passed;
                PrmStepLabel {
                    step_name: format!("lens:{}", v.persona),
                    label: if agrees { "aligned" } else { "JUDGE_MISMATCH" }.to_string(),
                    score: if agrees { 1.0 } else { -1.0 },
                    detail: format!(
                        "ranking={:?}, top_candidate={}, tournament_winner={}",
                        v.ranking, v.top_candidate, winner_index
                    ),
                }
            })
            .collect();
        prm_steps.push(PrmStepLabel {
            step_name: "deterministic_backtest_gate".to_string(),
            label: gate_verdict.clone(),
            score: delta_holdout.or(delta_day).unwrap_or(if gate_passed { 1.0 } else { -1.0 }),
            detail: format!(
                "delta_day={:?}, delta_holdout={:?}, reason={}",
                delta_day,
                delta_holdout,
                gate_reason.as_deref().unwrap_or("passed")
            ),
        });

        let winner_cand = candidates
            .iter()
            .find(|c| c.index as i64 == winner_index)
            .unwrap_or(&candidates[0]);
        let incumbent_cand = candidates
            .iter()
            .find(|c| c.kind == CandidateKind::Incumbent)
            .unwrap_or(&candidates[0]);
        let runner_up = candidates
            .iter()
            .filter(|c| c.index != winner_cand.index && c.kind != CandidateKind::Incumbent)
            .max_by_key(|c| c.borda_score);

        let (chosen_hash, chosen_resp, rejected_hash, rejected_resp, ctx_note) = if gate_passed {
            let loser = runner_up.unwrap_or(incumbent_cand);
            (
                winner_hash.clone(),
                serde_json::to_string(&winner_cand.diff_json).unwrap_or_default(),
                loser.bundle_hash.clone(),
                serde_json::to_string(&loser.diff_json).unwrap_or_default(),
                format!(
                    "Cycle {cycle_id}: winner passed gate (delta_day={delta_day:?}, delta_holdout={delta_holdout:?})."
                ),
            )
        } else {
            // Tournament winner FAILED the deterministic backtest gate -> prefer Incumbent / safe baseline over the overfit tournament winner!
            (
                incumbent_cand.bundle_hash.clone(),
                serde_json::to_string(&incumbent_cand.diff_json).unwrap_or_default(),
                winner_hash.clone(),
                serde_json::to_string(&winner_cand.diff_json).unwrap_or_default(),
                format!(
                    "JUDGE_MISMATCH in cycle {cycle_id}: 3-lens tournament picked challenger that FAILED backtest gate ({}).",
                    gate_reason.as_deref().unwrap_or("gate fail")
                ),
            )
        };

        let dedup = (parent_hash.clone(), chosen_hash.clone(), rejected_hash.clone());
        if !seen_keys.insert(dedup) {
            continue;
        }
        if judge_mismatch {
            mismatch_count += 1;
        }
        let source = if judge_mismatch {
            "tournament_judge_mismatch_prm"
        } else {
            "tournament_contrast"
        };
        pairs.push(DpoPreferencePair {
            pair_id: format!("tc-{row_id}"),
            source: source.to_string(),
            judge_mismatch,
            parent_hash: parent_hash.clone(),
            chosen_hash,
            rejected_hash,
            map_elites_cell: map_elites_cell.clone(),
            prompt: build_meta_mutation_prompt(
                &parent_hash,
                &parent_spec,
                map_elites_cell.as_deref(),
                &ctx_note,
            ),
            chosen_response: chosen_resp,
            rejected_response: rejected_resp,
            prm_steps,
            created_at,
        });
    }

    Ok((pairs, mismatch_count))
}

async fn harvest_map_elites_and_lineage(
    pool: &SqlitePool,
    blobs: &BlobStore,
    seen_keys: &mut HashSet<(String, String, String)>,
) -> Result<Vec<DpoPreferencePair>> {
    if !table_exists(pool, "lineage_nodes").await? {
        return Ok(Vec::new());
    }

    // Load MAP-Elites cell metadata keyed by bundle_hash when available.
    let mut cell_by_hash: HashMap<String, (String, f64)> = HashMap::new();
    if table_exists(pool, "autooptimizer_map_elites").await? {
        let elite_rows = sqlx::query(
            "SELECT bundle_hash, trade_frequency, regime_profile, fitness
             FROM autooptimizer_map_elites",
        )
        .fetch_all(pool)
        .await?;
        for r in elite_rows {
            let bh: String = r.get("bundle_hash");
            let tf: String = r.get("trade_frequency");
            let rp: String = r.get("regime_profile");
            let fit: f64 = r.get("fitness");
            cell_by_hash.insert(bh, (format!("{tf}x{rp}"), fit));
        }
    }

    // Load gate records when present.
    let mut gate_by_hash: HashMap<String, (Option<f64>, Option<f64>, String, Option<String>)> =
        HashMap::new();
    if table_exists(pool, "autooptimizer_gate_records").await? {
        let gate_rows = sqlx::query(
            "SELECT bundle_hash, delta_day, delta_holdout, verdict, reason
             FROM autooptimizer_gate_records",
        )
        .fetch_all(pool)
        .await?;
        for r in gate_rows {
            gate_by_hash.insert(
                r.get("bundle_hash"),
                (
                    r.get("delta_day"),
                    r.get("delta_holdout"),
                    r.get("verdict"),
                    r.get("reason"),
                ),
            );
        }
    }

    // Group children by parent_hash from lineage_nodes.
    let node_rows = sqlx::query(
        "SELECT bundle_hash, parent_hash, gate_verdict, status, mutation_diff_json, created_at
         FROM lineage_nodes
         WHERE parent_hash IS NOT NULL
         ORDER BY created_at ASC",
    )
    .fetch_all(pool)
    .await?;

    #[derive(Clone)]
    struct ChildInfo {
        hash: String,
        status: String,
        gate_verdict: String,
        diff_json: Option<String>,
        created_at: String,
    }

    let mut by_parent: BTreeMap<String, Vec<ChildInfo>> = BTreeMap::new();
    for r in node_rows {
        let Some(parent_hash) = r.get::<Option<String>, _>("parent_hash") else {
            continue;
        };
        by_parent.entry(parent_hash).or_default().push(ChildInfo {
            hash: r.get("bundle_hash"),
            status: r.get("status"),
            gate_verdict: r.get("gate_verdict"),
            diff_json: r.get("mutation_diff_json"),
            created_at: r.get("created_at"),
        });
    }

    let mut pairs = Vec::new();
    let mut counter = 0usize;
    for (parent_hash, children) in by_parent {
        let winners: Vec<&ChildInfo> = children
            .iter()
            .filter(|c| c.status == "active" || c.gate_verdict.eq_ignore_ascii_case("pass"))
            .collect();
        let losers: Vec<&ChildInfo> = children
            .iter()
            .filter(|c| c.status == "rejected")
            .collect();
        if winners.is_empty() || losers.is_empty() {
            continue;
        }
        let parent_spec = load_strategy_summary(blobs, &parent_hash).await;
        for w in &winners {
            for l in losers.iter().take(2) {
                let dedup = (parent_hash.clone(), w.hash.clone(), l.hash.clone());
                if !seen_keys.insert(dedup) {
                    continue;
                }
                counter += 1;
                let cell = cell_by_hash.get(&w.hash).map(|(c, _)| c.clone());
                let chosen_resp = match &w.diff_json {
                    Some(d) if !d.trim().is_empty() => d.clone(),
                    _ => load_strategy_summary(blobs, &w.hash).await,
                };
                let rejected_resp = match &l.diff_json {
                    Some(d) if !d.trim().is_empty() => d.clone(),
                    _ => load_strategy_summary(blobs, &l.hash).await,
                };
                let w_gate = gate_by_hash.get(&w.hash);
                let l_gate = gate_by_hash.get(&l.hash);

                let prm_steps = vec![
                    PrmStepLabel {
                        step_name: "chosen_gate".to_string(),
                        label: "pass".to_string(),
                        score: w_gate.and_then(|g| g.1.or(g.0)).unwrap_or(1.0),
                        detail: format!(
                            "delta_day={:?}, delta_holdout={:?}, elite_fitness={:?}",
                            w_gate.and_then(|g| g.0),
                            w_gate.and_then(|g| g.1),
                            cell_by_hash.get(&w.hash).map(|(_, f)| *f),
                        ),
                    },
                    PrmStepLabel {
                        step_name: "rejected_gate".to_string(),
                        label: "fail".to_string(),
                        score: l_gate.and_then(|g| g.1.or(g.0)).unwrap_or(-1.0),
                        detail: l_gate
                            .and_then(|g| g.3.clone())
                            .unwrap_or_else(|| l.gate_verdict.clone()),
                    },
                ];

                pairs.push(DpoPreferencePair {
                    pair_id: format!("me-{counter}"),
                    source: if cell.is_some() {
                        "map_elites_lineage"
                    } else {
                        "lineage_gate_contrast"
                    }
                    .to_string(),
                    judge_mismatch: false,
                    parent_hash: parent_hash.clone(),
                    chosen_hash: w.hash.clone(),
                    rejected_hash: l.hash.clone(),
                    map_elites_cell: cell.clone(),
                    prompt: build_meta_mutation_prompt(
                        &parent_hash,
                        &parent_spec,
                        cell.as_deref(),
                        "Contrast passing MAP-Elites/lineage mutation against gate-rejected sibling.",
                    ),
                    chosen_response: chosen_resp,
                    rejected_response: rejected_resp,
                    prm_steps,
                    created_at: w.created_at.clone(),
                });
            }
        }
    }

    Ok(pairs)
}

async fn harvest_judge_mismatch_findings(
    pool: &SqlitePool,
    blobs: &BlobStore,
    seen_keys: &mut HashSet<(String, String, String)>,
) -> Result<Vec<DpoPreferencePair>> {
    if !table_exists(pool, "autooptimizer_findings").await?
        || !table_exists(pool, "lineage_nodes").await?
    {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT f.id, f.bundle_hash, f.summary, f.detail, f.created_at,
                ln.parent_hash, ln.mutation_diff_json
         FROM autooptimizer_findings f
         JOIN lineage_nodes ln ON ln.bundle_hash = f.bundle_hash
         WHERE f.code = 'JUDGE_MISMATCH'
         ORDER BY f.id ASC",
    )
    .fetch_all(pool)
    .await?;

    let mut pairs = Vec::new();
    for row in rows {
        let fid: i64 = row.get("id");
        let bundle_hash: String = row.get("bundle_hash");
        let summary: String = row.get("summary");
        let detail: Option<String> = row.get("detail");
        let created_at: String = row.get("created_at");
        let Some(parent_hash) = row.get::<Option<String>, _>("parent_hash") else {
            continue;
        };
        let diff_json: Option<String> = row.get("mutation_diff_json");

        let dedup = (parent_hash.clone(), bundle_hash.clone(), format!("finding:{fid}"));
        if !seen_keys.insert(dedup) {
            continue;
        }
        let parent_spec = load_strategy_summary(blobs, &parent_hash).await;
        let chosen_resp = match diff_json {
            Some(d) if !d.trim().is_empty() => d,
            _ => load_strategy_summary(blobs, &bundle_hash).await,
        };
        let mut empty_diff = empty_mutation();
        empty_diff.kind = super::mutator::MutationKind::Param;
        empty_diff.rationale = format!(
            "Judge preferred alternative candidate, but deterministic gate passed winner: {summary}"
        );
        let empty_diff = serde_json::to_string(&empty_diff).unwrap_or_default();

        pairs.push(DpoPreferencePair {
            pair_id: format!("jm-{fid}"),
            source: "judge_mismatch_finding".to_string(),
            judge_mismatch: true,
            parent_hash: parent_hash.clone(),
            chosen_hash: bundle_hash,
            rejected_hash: parent_hash.clone(),
            map_elites_cell: None,
            prompt: build_meta_mutation_prompt(
                &parent_hash,
                &parent_spec,
                None,
                &format!(
                    "JUDGE_MISMATCH calibration: {summary} ({})",
                    detail.as_deref().unwrap_or("")
                ),
            ),
            chosen_response: chosen_resp,
            rejected_response: empty_diff,
            prm_steps: vec![PrmStepLabel {
                step_name: "judge_mismatch_finding".to_string(),
                label: "JUDGE_MISMATCH".to_string(),
                score: 1.0,
                detail: summary,
            }],
            created_at,
        });
    }

    Ok(pairs)
}

/// Export DPO preference pairs (`dpo_pairs.jsonl`), PRM traces (`prm_traces.jsonl`),
/// and `manifest.json` from MAP-Elites, 3-lens tournament contrasts, and `JUDGE_MISMATCH` findings.
pub async fn export_dpo_pairs_from_db(
    pool: &SqlitePool,
    blobs: &BlobStore,
    out_dir: &Path,
) -> Result<DpoExportSummary> {
    ensure_contrast_schema(pool).await?;
    let mut seen_keys: HashSet<(String, String, String)> = HashSet::new();

    let (tc_pairs, tc_mismatches) = harvest_tournament_contrasts(pool, blobs, &mut seen_keys).await?;
    let me_pairs = harvest_map_elites_and_lineage(pool, blobs, &mut seen_keys).await?;
    let jm_pairs = harvest_judge_mismatch_findings(pool, blobs, &mut seen_keys).await?;

    let tournament_contrast_pairs = tc_pairs.len();
    let map_elites_pairs = me_pairs.len();
    let judge_mismatch_pairs = tc_mismatches + jm_pairs.len();

    let mut all_pairs = Vec::with_capacity(tc_pairs.len() + me_pairs.len() + jm_pairs.len());
    all_pairs.extend(tc_pairs);
    all_pairs.extend(me_pairs);
    all_pairs.extend(jm_pairs);

    fs::create_dir_all(out_dir)
        .with_context(|| format!("create dpo export dir {}", out_dir.display()))?;

    let dpo_file = File::create(out_dir.join("dpo_pairs.jsonl"))?;
    let mut dpo_writer = BufWriter::new(dpo_file);
    let prm_file = File::create(out_dir.join("prm_traces.jsonl"))?;
    let mut prm_writer = BufWriter::new(prm_file);

    for pair in &all_pairs {
        serde_json::to_writer(&mut dpo_writer, pair)?;
        dpo_writer.write_all(b"\n")?;
        let prm_row = serde_json::json!({
            "pair_id": pair.pair_id,
            "source": pair.source,
            "judge_mismatch": pair.judge_mismatch,
            "parent_hash": pair.parent_hash,
            "chosen_hash": pair.chosen_hash,
            "rejected_hash": pair.rejected_hash,
            "map_elites_cell": pair.map_elites_cell,
            "prm_steps": pair.prm_steps,
        });
        serde_json::to_writer(&mut prm_writer, &prm_row)?;
        prm_writer.write_all(b"\n")?;
    }
    dpo_writer.flush()?;
    prm_writer.flush()?;

    let summary = DpoExportSummary {
        out_dir: out_dir.display().to_string(),
        total_pairs: all_pairs.len(),
        tournament_contrast_pairs,
        map_elites_pairs,
        judge_mismatch_pairs,
        prm_trace_count: all_pairs.len(),
        exported_at: Utc::now(),
    };
    fs::write(
        out_dir.join("manifest.json"),
        serde_json::to_string_pretty(&summary)? + "\n",
    )?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autooptimizer::evidence::ensure_evidence_schema;
    use crate::autooptimizer::lineage::ensure_lineage_schema;
    use crate::autooptimizer::mutator::{MutationKind, ParamChange};
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn exports_dpo_pairs_from_tournament_map_elites_and_judge_mismatch() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        ensure_lineage_schema(&pool).await.unwrap();
        ensure_evidence_schema(&pool).await.unwrap();
        ensure_contrast_schema(&pool).await.unwrap();

        let tmp_blobs = tempfile::tempdir().unwrap();
        let blobs = BlobStore::open(tmp_blobs.path().to_path_buf()).await.unwrap();

        let p_hash = blobs
            .put_json(&serde_json::json!({"manifest": {"id": "strat-1", "display_name": "Parent"}}))
            .await
            .unwrap();
        let w_hash = blobs
            .put_json(&serde_json::json!({"manifest": {"id": "strat-1", "display_name": "Winner"}}))
            .await
            .unwrap();
        let l_hash = blobs
            .put_json(&serde_json::json!({"manifest": {"id": "strat-1", "display_name": "Loser"}}))
            .await
            .unwrap();

        // 1. Tournament contrast where gate failed -> JUDGE_MISMATCH
        let snap = TournamentContrastSnapshot {
            cycle_id: "cyc-1".into(),
            parent_hash: p_hash.to_hex(),
            winner_hash: w_hash.to_hex(),
            winner_index: 1,
            candidates: vec![
                ContrastCandidate {
                    index: 0,
                    kind: CandidateKind::Incumbent,
                    bundle_hash: p_hash.to_hex(),
                    borda_score: 1,
                    diff_json: serde_json::to_value(empty_mutation()).unwrap(),
                },
                ContrastCandidate {
                    index: 1,
                    kind: CandidateKind::Adversarial,
                    bundle_hash: w_hash.to_hex(),
                    borda_score: 5,
                    diff_json: serde_json::to_value({
                        let mut d = empty_mutation();
                        d.kind = MutationKind::Param;
                        d.rationale = "widen leverage".into();
                        d.params.push(ParamChange {
                            key: "risk.max_leverage".into(),
                            before: serde_json::json!(1.0),
                            after: serde_json::json!(5.0),
                        });
                        d
                    })
                    .unwrap(),
                },
            ],
            lens_votes: vec![LensVoteRecord {
                persona: "execution_friction_skeptic".into(),
                ranking: vec![1, 0, 2],
                top_candidate: 1,
            }],
            map_elites_cell: Some("mediumxall_weather".into()),
            gate_verdict: "fail".into(),
            gate_reason: Some("execution friction degraded holdout".into()),
            delta_day: Some(0.2),
            delta_holdout: Some(-0.4),
            judge_mismatch: true,
            created_at: Utc::now(),
        };
        persist_tournament_contrast(&pool, &snap).await.unwrap();

        // 2. Lineage active vs rejected + MAP-Elites cell
        sqlx::query(
            "INSERT INTO lineage_nodes (bundle_hash, parent_hash, gate_verdict, status, cycle_id, created_at, mutation_diff_json)
             VALUES (?, ?, 'pass', 'active', 'cyc-2', '2026-12-09T00:00:00Z', '{\"kind\":\"param\"}'),
                    (?, ?, 'fail', 'rejected', 'cyc-2', '2026-12-09T00:01:00Z', '{\"kind\":\"filter\"}')",
        )
        .bind(w_hash.to_hex())
        .bind(p_hash.to_hex())
        .bind(l_hash.to_hex())
        .bind(p_hash.to_hex())
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO autooptimizer_map_elites (root_bundle_hash, trade_frequency, regime_profile, bundle_hash, fitness, trimmed_mean_net_return_pct, sortino, calmar, profitable_fraction, mean_trades_per_window, window_count, updated_at)
             VALUES (?, 'medium', 'all_weather', ?, 1.85, 2.5, 1.4, 1.2, 0.75, 8.0, 4, '2026-12-09T00:00:00Z')",
        )
        .bind(p_hash.to_hex())
        .bind(w_hash.to_hex())
        .execute(&pool)
        .await
        .unwrap();

        // 3. Historical JUDGE_MISMATCH finding
        sqlx::query(
            "INSERT INTO autooptimizer_findings (bundle_hash, severity, code, summary, detail, model, created_at)
             VALUES (?, 'Warn', 'JUDGE_MISMATCH', 'persona ranked 2 over winner', 'delta_sharpe=0.3', 'vertex/gemini', '2026-12-09T00:02:00Z')",
        )
        .bind(w_hash.to_hex())
        .execute(&pool)
        .await
        .unwrap();

        let out_dir = tempfile::tempdir().unwrap();
        let summary = export_dpo_pairs_from_db(&pool, &blobs, out_dir.path())
            .await
            .unwrap();
        assert_eq!(summary.tournament_contrast_pairs, 1);
        assert_eq!(summary.map_elites_pairs, 1);
        assert_eq!(summary.judge_mismatch_pairs, 2);
        assert_eq!(summary.total_pairs, 3);
        assert!(out_dir.path().join("dpo_pairs.jsonl").is_file());
        assert!(out_dir.path().join("prm_traces.jsonl").is_file());
        assert!(out_dir.path().join("manifest.json").is_file());
    }
}
