//! Optimizer cycle orchestrator — AR-2 Task 9.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use sqlx::SqlitePool;
use ulid::Ulid;

use crate::autooptimizer::blob_store::BlobStore;
use crate::autooptimizer::canary::{run_honesty_check, HonestyCheckResult};
use crate::autooptimizer::config::{
    validate_regime_set, AutoOptimizerConfig, RegimeSide, RegimeWindow, TradeDirection,
};
use crate::autooptimizer::content_hash::ContentHash;
// [loosening-disabled 2026-06-22] preserved for later opt-in re-enablement
// use crate::autooptimizer::cycle_loosen::effective_min_improvement_for_cycle;
use crate::autooptimizer::diversity::diversity_decay_for_cycle;
use crate::autooptimizer::dspy_flywheel::{handle_cycle_dspy, query_dsr_prefix, DspyContext};
use crate::autooptimizer::eval_adapter::PaperTestRunner;
use crate::autooptimizer::evidence::{
    load_recent_gate_records_for_hashes, persist_finding, persist_gate_record, GateRecord,
};
use crate::autooptimizer::grid::{mutation_diff_for_combination, GridCombination};
use crate::autooptimizer::gate::{
    aggregate_regime_verdicts, check_map_elites_pool_gate, check_net_return, check_pool_consistency,
    check_simplicity_equal_or_simpler, evaluate, has_safety_failure, GateInput, GateVerdict,
    Objective, SimplicityStats,
};
use crate::autooptimizer::judge::{run_judge, Finding, Judge};
use crate::autooptimizer::lineage::{LineageNode, LineageStatus, LineageStore};
use crate::autooptimizer::map_elites::{
    elite_from_pool_evaluation, load_archive, upsert_archive_elite, MapElitesArchive,
};
use crate::autooptimizer::mutator::{MutationDiff, MutationKind, Mutator};
use crate::autooptimizer::mutator_ladder::{record_outcome, record_proposal};
use crate::autooptimizer::parent_policy::{select_parents_for_root, ParentPolicy};
use crate::autooptimizer::pool_eval::{
    compare_pool_evaluations, evaluate_pool, PoolComparison, PoolEvaluation,
};
use crate::autooptimizer::progress::{CycleProgressEvent, Phase};
use crate::autooptimizer::regime_results::{insert_regime_results, RegimeResultRow};
use crate::eval::run::MetricsSummary;
use crate::eval::scenario::Scenario;
use crate::strategies::Strategy;

#[derive(Debug, Clone, serde::Serialize)]
pub struct GridEvaluationOutcome {
    pub combination: GridCombination,
    pub child_hash: Option<String>,
    pub gate_verdict: String,
    pub lineage_status: Option<String>,
    pub objective_metric: Option<f64>,
}

/// Evaluate every grid combination through the cycle's normal gate, paper-test,
/// content-hash, and lineage persistence path. The caller owns scenario and
/// paper-tester setup; this function deliberately does not truncate or swallow
/// evaluation errors.
pub async fn run_grid_evaluation(
    pool: &SqlitePool,
    strategy_blob_store: &BlobStore,
    config: &AutoOptimizerConfig,
    cycle_config: &CycleConfig,
    parent_node: &LineageNode,
    strategy: &Strategy,
    combinations: &[GridCombination],
    paper_tester: &dyn PaperTestRunner,
    cycle_id: &str,
    seed: u64,
) -> Result<Vec<GridEvaluationOutcome>> {
    let scenario_pool_active =
        cycle_config.regime_set.is_empty() && !cycle_config.scenario_pool.is_empty();
    let min_window_trades = config.min_window_trades;
    let (parent_day, parent_untouched, parent_pool) = if scenario_pool_active {
        let evaluation =
            evaluate_pool(paper_tester, strategy, &cycle_config.scenario_pool).await?;
        (MetricsSummary::default(), MetricsSummary::default(), Some(evaluation))
    } else {
        let parent_day = paper_tester.run(strategy, &cycle_config.day_scenario).await?;
        let parent_untouched = paper_tester
            .run(strategy, &cycle_config.baseline_scenario)
            .await?;
        (parent_day, parent_untouched, None)
    };
    let low_trade_rescue = min_window_trades > 0
        && if let Some(ref evaluation) = parent_pool {
            let total: usize = evaluation.outcomes.iter().map(|o| o.n_trades).sum();
            let mean = total as f64 / evaluation.outcomes.len().max(1) as f64;
            mean < min_window_trades as f64
        } else {
            parent_day.n_trades < min_window_trades
                || parent_untouched.n_trades < min_window_trades
        };
    let parent_regime_metrics = if cycle_config.regime_set.is_empty() {
        HashMap::new()
    } else {
        let mut metrics = HashMap::with_capacity(cycle_config.regime_set.len());
        for regime in &cycle_config.regime_set {
            let (day, baseline) = build_regime_scenario_pair(cycle_config, regime)?;
            let day_metrics = paper_tester.run(strategy, &day).await?;
            let baseline_metrics = paper_tester.run(strategy, &baseline).await?;
            metrics.insert(
                regime.label.clone(),
                (day_metrics, baseline_metrics),
            );
        }
        metrics
    };
    let baseline_cache = tokio::sync::Mutex::new(HashMap::new());
    let parent_hash = ContentHash::of_json(&serde_json::to_value(strategy)?);
    let lineage = LineageStore::new(pool.clone());
    let mut seen = HashSet::new();
    let progress = |_event: CycleProgressEvent| {};
    let mut outcomes = Vec::with_capacity(combinations.len());

    for combination in combinations {
        let diff = mutation_diff_for_combination(strategy, combination)?;
        let candidate = diff.apply_to(strategy);
        let child_hash = ContentHash::of_json(&serde_json::to_value(&candidate)?);
        let child_hash_hex = child_hash.to_hex();
        if child_hash == parent_hash {
            outcomes.push(GridEvaluationOutcome {
                combination: combination.clone(),
                child_hash: None,
                gate_verdict: "identity".to_string(),
                lineage_status: None,
                objective_metric: None,
            });
            continue;
        }
        if !seen.insert(child_hash) {
            outcomes.push(GridEvaluationOutcome {
                combination: combination.clone(),
                child_hash: Some(child_hash_hex),
                gate_verdict: "deduplicated".to_string(),
                lineage_status: None,
                objective_metric: None,
            });
            continue;
        }
        // A prior active/rejected node already represents this content hash. Do
        // not spend another backtest on a content-addressed candidate.
        if lineage.get(&child_hash).await?.is_some() {
            outcomes.push(GridEvaluationOutcome {
                combination: combination.clone(),
                child_hash: Some(child_hash_hex),
                gate_verdict: "already_evaluated".to_string(),
                lineage_status: None,
                objective_metric: None,
            });
            continue;
        }

        let simplicity = simplicity_stats(&diff);
        let pool_comparison = if scenario_pool_active {
            let parent_pool = parent_pool
                .as_ref()
                .expect("scenario pool parent evaluation is present");
            Some(compare_pool_evaluations(
                evaluate_pool(paper_tester, &candidate, &cycle_config.scenario_pool).await?,
                parent_pool,
            ))
        } else {
            None
        };
        let outcome = gate_and_classify(
            strategy,
            diff,
            cycle_config,
            paper_tester,
            config.baseline_direction,
            &baseline_cache,
            &parent_day,
            &parent_untouched,
            config.min_improvement,
            config.holdout_min_improvement,
            config.min_trade_retention_ratio,
            config.min_realized_return_ratio,
            &parent_regime_metrics,
            &cycle_config.day_scenario,
            &cycle_config.baseline_scenario,
            pool_comparison.as_ref(),
            None,
            Some(simplicity.clone()),
            low_trade_rescue,
            &progress,
            cycle_id,
            &parent_node.bundle_hash.to_hex(),
        )
        .await?;
        let objective_metric = objective_metric(
            cycle_config.objective,
            &outcome.child_day,
            outcome.child_pool.as_ref(),
            simplicity.added,
            cycle_config.simplicity_penalty,
        );
        let (node, resolved_status) = build_and_insert_node(
            pool,
            strategy_blob_store,
            &outcome,
            parent_node,
            cycle_id,
            cycle_config.objective,
            seed,
        )
        .await?;
        outcomes.push(GridEvaluationOutcome {
            combination: combination.clone(),
            child_hash: Some(node.bundle_hash.to_hex()),
            gate_verdict: outcome.verdict.as_str().to_string(),
            lineage_status: Some(resolved_status.as_str().to_string()),
            objective_metric: Some(objective_metric),
        });
    }
    outcomes.sort_by(|a, b| {
        b.objective_metric
            .partial_cmp(&a.objective_metric)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(outcomes)
}

/// Per-cycle configuration.
#[derive(Clone)]
pub struct CycleConfig {
    pub num_parents: usize,
    pub mutations_per_parent: usize,
    pub sabotage_seed: u64,
    pub judge_provider: String,
    pub judge_model: String,
    pub prompt_version: String,
    /// Consecutive cycles with zero merges; drives threshold loosening.
    pub sustained_no_pass_cycles: u32,
    /// Day-window scenario for primary evaluation.
    pub day_scenario: Scenario,
    /// Held-out baseline-untouched scenario for overfitting guard.
    pub baseline_scenario: Scenario,
    /// bundle_hash hex → Strategy for seed parents selected this cycle.
    pub parent_strategies: HashMap<String, Strategy>,
    /// Optional explicit parent bundle hashes.
    pub explicit_parent_hashes: Vec<ContentHash>,
    /// Optional root bundle hash scoping `active_leaves` selection to a single
    /// strategy lineage tree while allowing multi-generation auto-advance.
    pub root_bundle_hash: Option<ContentHash>,
    /// F24: the metric this cycle optimizes (gate objective). Defaults to Sharpe.
    pub objective: Objective,
    /// Regime windows for the regime-matrix feature (Phase 2).
    /// When empty the orchestrator uses the single day+baseline path unchanged.
    /// Populated from `AutoOptimizerConfig.regime_set`.
    pub regime_set: Vec<RegimeWindow>,
    /// B19: pre-synthesized pool of `(day_scenario, baseline_scenario)` pairs.
    /// When non-empty, every candidate is evaluated across the full pool.
    ///
    /// Synthesized from `AutoOptimizerConfig.scenario_pool` (one entry per
    /// `ScenarioWindowPair`). EMPTY (the default) ⇒ every candidate uses
    /// the single `day_scenario`/`baseline_scenario` pair above, exactly as before
    /// (back-compat). Ignored on the regime-matrix path (`regime_set` non-empty),
    /// which has its own multi-window semantics.
    pub scenario_pool: Vec<(Scenario, Scenario)>,
    /// Minimum fraction of pool windows where the child must beat its parent.
    /// Default: 0.5.
    pub min_pool_win_fraction: f64,
    /// Minimum mean child−parent delta above the pool noise floor.
    /// Default: 0.0.
    pub noise_floor_min_delta: f64,
    /// Per-added-change ranking penalty. Zero disables the penalty.
    /// Default: 0.0.
    pub simplicity_penalty: f64,
    /// Tolerance for equal-improvement simplicity checks.
    /// Default: 1e-9.
    pub simplicity_equal_tolerance: f64,
    /// Strict per-call output-token cap applied to EVERY LLM dispatch this
    /// cycle (candidate paper-test trader decisions, the experiment writer,
    /// and the judge). `None` = no cycle-level cap; each slot keeps its own
    /// `max_tokens`. `Some(n)` is the cap the CLI installs via
    /// [`crate::autooptimizer::metering_dispatch::MaxTokensCapDispatch`] —
    /// enforcement happens at the provider boundary, so this field is the
    /// recorded cycle-level intent that travels with the config.
    ///
    /// Set by `xvn optimize run --max-output-tokens N`.
    pub max_output_tokens: Option<u32>,
    /// Circuit-breaker limit: how many consecutive candidate eval failures halt
    /// the session with a loud error (systemic misconfiguration). `0` disables
    /// the breaker (never halts). Default: 3.
    ///
    /// WU-13 will wire --max-consecutive-errors from the CLI args.
    pub max_consecutive_errors: u32,
}

pub struct CycleResult {
    pub cycle_id: String,
    pub active_nodes: Vec<LineageNode>,
    /// Nodes that passed on some regimes but not all (Quarantined / "Suspect").
    /// These are distinct from `rejected_nodes` — they partially improved the
    /// strategy and deserve their own tier in summaries and CLI output.
    pub suspect_nodes: Vec<LineageNode>,
    pub rejected_nodes: Vec<LineageNode>,
    pub honesty_check: HonestyCheckResult,
    pub diversity_score: f64,
    pub findings_by_node: HashMap<ContentHash, Vec<Finding>>,
    /// Number of (parent × mutation) iterations that yielded no usable
    /// candidate — the experiment writer could not produce a distinct, valid
    /// experiment (e.g. only no-op/identity diffs). Lets the CLI/panel
    /// distinguish a genuinely empty cycle from one that gated a real candidate
    /// (F14, QA 2026-06-04).
    pub no_candidate_count: usize,
    /// Number of candidate eval errors that were caught and skipped (non-fatal)
    /// this cycle. Distinct from `no_candidate_count` (which tracks writer
    /// failures) — this tracks eval/backtest failures. Aggregated from
    /// `process_parent_mutations`. 2026-06-13 trader-failure resilience.
    pub errored_count: usize,
}

async fn resolve_selected_parent_strategy(
    cycle_config: &CycleConfig,
    strategy_blob_store: &BlobStore,
    parent_node: &LineageNode,
) -> Result<Strategy> {
    let parent_hash = parent_node.bundle_hash.to_hex();
    if let Some(strategy) = cycle_config.parent_strategies.get(&parent_hash) {
        return Ok(strategy.clone());
    }
    let json = strategy_blob_store
        .get_json(&parent_node.bundle_hash)
        .await
        .with_context(|| {
            format!(
                "selected parent {parent_hash} missing from parent_strategies and strategy_blob_store"
            )
        })?;
    serde_json::from_value::<Strategy>(json).with_context(|| {
        format!("selected parent {parent_hash} blob is not a valid Strategy JSON")
    })
}

struct MutationOutcome {
    child: Strategy,
    diff: MutationDiff,
    child_hash: ContentHash,
    verdict: GateVerdict,
    status: LineageStatus,
    delta_sharpe: f64,
    /// F13: the candidate's metrics on the day + held-out windows, persisted so
    /// the historic-run detail can show per-candidate backtest results.
    child_day: MetricsSummary,
    child_untouched: MetricsSummary,
    /// Full scenario-pool evaluation when the pool path is active.
    child_pool: Option<PoolEvaluation>,
    /// Phase 2: per-regime evaluation rows. Empty when `regime_set` is empty
    /// (legacy / single-window path).
    regime_rows: Vec<RegimeResultRow>,
    /// Gate record scores — the oriented objective values for parent+child on
    /// both windows, plus the epsilon threshold and drawdown ratio.  `None` for
    /// regime-matrix paths where no single day/holdout pair is definitive.
    gate_scores: Option<GateScores>,
    /// WS-11b: the persisted eval `Run.id` for this candidate's PRIMARY
    /// day-window evaluation.
    eval_run_id: Option<String>,
    /// Exact window set used for this candidate's evaluation.
    data_window_json: Option<String>,
}

/// Numeric gate inputs captured at gate-verdict time so they can be persisted
/// to `autooptimizer_gate_records` by `process_parent_mutations`.
struct GateScores {
    pub parent_day_score: f64,
    pub child_day_score: f64,
    pub parent_holdout_score: f64,
    pub child_holdout_score: f64,
    pub gate_epsilon: f64,
    pub delta_day: f64,
    /// Holdout (untouched) gate threshold, separate from day `gate_epsilon`.
    pub holdout_epsilon: f64,
    pub delta_holdout: f64,
    pub drawdown_ratio: Option<f64>,
    /// Edge vs a fixed-seed random baseline (informational, never gating).
    /// `None` when the baseline run was unavailable for this cycle.
    pub edge_over_random: Option<f64>,
    pub parent_edge: Option<f64>,
    pub edge_delta: Option<f64>,
    pub parent_n_trades: Option<u32>,
    pub child_n_trades: Option<u32>,
    pub min_trade_retention_ratio: Option<f64>,
    pub parent_realized_return_ratio: Option<f64>,
    pub child_realized_return_ratio: Option<f64>,
    pub gate_min_realized_return_ratio: Option<f64>,
}

/// Circuit-breaker tracking consecutive candidate eval failures.
///
/// Each `gate_and_classify` failure calls `record_failure()` which returns
/// `true` when the trip threshold is reached. A successful eval resets the
/// consecutive counter via `record_success()`. `max == 0` disables the breaker
/// (never trips). 2026-06-13 trader-failure resilience.
pub(crate) struct ConsecutiveErrors {
    count: u32,
    max: u32,
}

impl ConsecutiveErrors {
    pub(crate) fn new(max: u32) -> Self {
        Self { count: 0, max }
    }

    /// Increment the consecutive-failure counter.
    /// Returns `true` when the circuit trips (`count >= max` and `max > 0`).
    pub(crate) fn record_failure(&mut self) -> bool {
        self.count += 1;
        self.max > 0 && self.count >= self.max
    }

    /// Reset the consecutive-failure counter (a success breaks the streak).
    pub(crate) fn record_success(&mut self) {
        self.count = 0;
    }
}

#[cfg(test)]
mod consecutive_errors_tests {
    use super::ConsecutiveErrors;

    #[test]
    fn trips_at_max_consecutive() {
        let mut b = ConsecutiveErrors::new(3);
        assert!(!b.record_failure(), "1st failure must not trip");
        assert!(!b.record_failure(), "2nd failure must not trip");
        assert!(b.record_failure(), "3rd consecutive failure must trip");
    }

    #[test]
    fn success_resets_the_streak() {
        let mut b = ConsecutiveErrors::new(3);
        assert!(!b.record_failure());
        assert!(!b.record_failure()); // streak = 2
        b.record_success(); // reset
        assert!(!b.record_failure());
        assert!(!b.record_failure()); // streak = 2 again; 4 total failures, never 3 in a row
    }

    #[test]
    fn zero_max_disables_the_breaker() {
        let mut b = ConsecutiveErrors::new(0);
        for _ in 0..10 {
            assert!(!b.record_failure(), "max=0 must never trip");
        }
    }
}

/// Per-cycle memoization of the random-baseline objective score, keyed by
/// (day-scenario id, direction). The baseline depends only on the training
/// window + direction, so it is computed once and reused for every candidate.
type BaselineCache = tokio::sync::Mutex<std::collections::HashMap<(String, TradeDirection), f64>>;

/// Compute (memoized) the random-baseline objective score for `day_scenario`
/// under `direction`, using `structure_strategy` for risk sizing / filters.
/// Returns `f64::NAN` when the baseline run is unavailable; the caller maps NAN
/// to "no edge metrics" (the metric is informational and never blocks).
async fn random_baseline_score(
    paper_tester: &dyn PaperTestRunner,
    structure_strategy: &Strategy,
    day_scenario: &Scenario,
    direction: TradeDirection,
    objective: Objective,
    cache: &BaselineCache,
) -> f64 {
    let key = (day_scenario.id.clone(), direction);
    if let Some(v) = cache.lock().await.get(&key).copied() {
        return v;
    }
    let score = match paper_tester
        .run_random_baseline(structure_strategy, day_scenario, direction)
        .await
    {
        Ok(metrics) => objective.oriented_value(&metrics),
        Err(e) => {
            tracing::warn!(error = %e, "random baseline run failed; edge metrics omitted this cycle");
            f64::NAN
        }
    };
    cache.lock().await.insert(key, score);
    score
}

pub async fn run_cycle(
    pool: &SqlitePool,
    strategy_blob_store: &BlobStore,
    config: &AutoOptimizerConfig,
    cycle_config: &CycleConfig,
    parent_policy: &ParentPolicy,
    mutator: &Mutator,
    judge: &Judge,
    paper_tester: &dyn PaperTestRunner,
    progress: impl Fn(CycleProgressEvent) + Send + Sync,
    dspy_ctx: Option<&DspyContext>,
    // P2 (cortex-memory): when `Some`, the Judge recalls prior distilled
    // findings before judging and records new ones back to
    // `autooptimizer:judge`. `None` = today's behavior (default off).
    memory: Option<&crate::agent::memory_recorder::MemoryRecorder>,
    cycle_id_override: Option<String>,
    // F28: a cooperative cancel flag. When set, the cycle stops launching further
    // mutations/backtests (checked between candidates and parents) so an operator
    // can halt a long/expensive run. `None` = never cancelled.
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    // P4: a cooperative pause flag. When set, the cycle suspends at its next safe
    // checkpoint (between candidates) and polls every 1s until the flag is cleared
    // (resume) or the cancel flag is set. `None` = never paused.
    pause: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<CycleResult> {
    // [loosening-disabled 2026-06-22] use config value directly;
    // was: effective_min_improvement_for_cycle(pool, config, 0, cycle_config.sustained_no_pass_cycles)
    //         .await?.effective_min_improvement
    let cycle_id = cycle_id_override.unwrap_or_else(|| Ulid::new().to_string());
    let min_improvement = config.min_improvement;
    let holdout_min_improvement = config.holdout_min_improvement;
    let dsr_prefix: Option<String> = match dspy_ctx {
        Some(ctx) if config.dspy_enabled => query_dsr_prefix(&ctx.store, &ctx.namespace).await?,
        _ => None,
    };

    let lineage_store = LineageStore::new(pool.clone());
    let parents = if cycle_config.explicit_parent_hashes.is_empty() {
        select_parents_for_root(
            parent_policy,
            &lineage_store,
            cycle_config.root_bundle_hash.as_ref(),
            cycle_config.num_parents,
            cycle_config.sabotage_seed,
        )
        .await?
    } else {
        let mut explicit = Vec::with_capacity(cycle_config.explicit_parent_hashes.len());
        for hash in &cycle_config.explicit_parent_hashes {
            let Some(node) = lineage_store.get(hash).await? else {
                bail!("explicit parent {} not found in lineage", hash.to_hex());
            };
            if node.status != LineageStatus::Active {
                bail!("explicit parent {} is not active", hash.to_hex());
            }
            explicit.push(node);
        }
        explicit
    };
    progress(CycleProgressEvent::CycleStarted {
        session_id: String::new(),
        cycle_id: cycle_id.clone(),
        parent_count: parents.len(),
    });

    let mut active_nodes: Vec<LineageNode> = Vec::new();
    let mut suspect_nodes: Vec<LineageNode> = Vec::new();
    let mut rejected_nodes: Vec<LineageNode> = Vec::new();
    let mut findings_by_node: HashMap<ContentHash, Vec<Finding>> = HashMap::new();
    let mut no_candidate_count: usize = 0;
    let mut errored_count: usize = 0;

    let is_cancelled = || {
        cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    };

    // Memoizes the random-baseline objective score per (training window,
    // direction) for the whole cycle, so the extra backtest runs at most once.
    let baseline_cache: BaselineCache = BaselineCache::default();
    let mut parent_pool_cache: HashMap<ContentHash, PoolEvaluation> = HashMap::new();

    for parent_node in &parents {
        if is_cancelled() {
            break;
        }
        while pause
            .as_ref()
            .is_some_and(|p| p.load(std::sync::atomic::Ordering::Relaxed))
        {
            if is_cancelled() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        if is_cancelled() {
            break;
        }
        let ph = parent_node.bundle_hash.to_hex();
        let parent_strategy =
            resolve_selected_parent_strategy(cycle_config, strategy_blob_store, parent_node).await?;
        progress(CycleProgressEvent::ParentSelected {
            session_id: String::new(),
            cycle_id: cycle_id.clone(),
            parent_hash: ph,
        });
        let parent_pool_evaluation =
            if cycle_config.regime_set.is_empty() && !cycle_config.scenario_pool.is_empty() {
                if !parent_pool_cache.contains_key(&parent_node.bundle_hash) {
                    let evaluation =
                        evaluate_pool(paper_tester, &parent_strategy, &cycle_config.scenario_pool)
                            .await?;
                    if is_map_elites_active(config, cycle_config) {
                        seed_parent_archive_if_empty(
                            pool,
                            parent_node.bundle_hash,
                            cycle_config.root_bundle_hash,
                            &evaluation,
                        )
                        .await;
                    }
                    parent_pool_cache.insert(parent_node.bundle_hash, evaluation);
                }
                parent_pool_cache.get(&parent_node.bundle_hash)
            } else {
                None
            };
        let (active, suspect, rejected, nc, ec) = process_parent_mutations(
            pool,
            strategy_blob_store,
            parent_node,
            &parent_strategy,
            &cycle_id,
            min_improvement,
            holdout_min_improvement,
            cycle_config,
            config,
            mutator,
            judge,
            paper_tester,
            &baseline_cache,
            parent_pool_evaluation,
            &progress,
            &mut findings_by_node,
            dsr_prefix.as_deref(),
            dspy_ctx,
            memory,
            cancel.as_ref(),
            pause.as_ref(),
        )
        .await?;
        active_nodes.extend(active);
        suspect_nodes.extend(suspect);
        rejected_nodes.extend(rejected);
        no_candidate_count += nc;
        errored_count += ec;
    }

    // run-7: when this cycle produced NO gated candidate (every parent yielded
    // no_candidate, so nothing was backtested), running the sabotage/canary evals
    // is pure waste — there is no candidate whose gating to sanity-check. Skip it
    // and record a skipped result, mirroring the existing "no canary parent"
    // skipped representation (sabotage_variant "none" + a skipped message).
    progress(CycleProgressEvent::PhaseStarted {
        session_id: String::new(),
        cycle_id: cycle_id.clone(),
        parent_hash: None,
        phase: Phase::HonestyCheck,
        detail: "Running honesty check (sabotage canary)".to_string(),
    });
    let honesty_t0 = Instant::now();
    let honesty_check = if honesty_check_warranted(&active_nodes, &suspect_nodes, &rejected_nodes) {
        run_cycle_canary(
            &parents,
            cycle_config,
            strategy_blob_store,
            config,
            mutator,
            paper_tester,
            min_improvement,
            holdout_min_improvement,
            &cycle_id,
            &progress,
        )
        .await?
    } else {
        let skipped = HonestyCheckResult {
            parent_hash: ContentHash::of_bytes(b""),
            gate_verdict: GateVerdict::Fail {
                reason: "no candidate produced".to_string(),
            },
            passed_check: true,
            sabotage_variant: "none".to_string(),
            message: "Honesty check skipped: no candidate was produced this cycle (nothing to verify)."
                .to_string(),
        };
        progress(CycleProgressEvent::HonestyCheckRun {
            session_id: String::new(),
            cycle_id: cycle_id.clone(),
            passed: skipped.passed_check,
            sabotage_variant: skipped.sabotage_variant.clone(),
            message: skipped.message.clone(),
        });
        skipped
    };
    progress(CycleProgressEvent::PhaseFinished {
        session_id: String::new(),
        cycle_id: cycle_id.clone(),
        parent_hash: None,
        phase: Phase::HonestyCheck,
        duration_ms: honesty_t0.elapsed().as_millis() as u64,
    });
    // F13: persist the honesty-check outcome so a historic cycle's detail can
    // report it (it was previously emitted only over SSE / the CLI summary).
    persist_honesty_check(pool, &cycle_id, &honesty_check).await;
    let diversity_score = diversity_decay_for_cycle(pool, &cycle_id).await.unwrap_or(0.0);
    Ok(CycleResult {
        cycle_id,
        active_nodes,
        suspect_nodes,
        rejected_nodes,
        honesty_check,
        diversity_score,
        findings_by_node,
        no_candidate_count,
        errored_count,
    })
}

/// The honesty check (sabotage canary) only adds value when the cycle actually
/// gated a candidate. When every parent yielded `no_candidate` — so nothing was
/// backtested — there is no gating to sanity-check, and running the canary evals
/// is pure waste (run-7 finding). Returns `true` iff at least one candidate was
/// gated (kept or rejected) this cycle.
fn honesty_check_warranted(
    active: &[LineageNode],
    suspect: &[LineageNode],
    rejected: &[LineageNode],
) -> bool {
    !active.is_empty() || !suspect.is_empty() || !rejected.is_empty()
}

async fn run_cycle_canary<F>(
    parents: &[LineageNode],
    cycle_config: &CycleConfig,
    strategy_blob_store: &BlobStore,
    config: &AutoOptimizerConfig,
    mutator: &Mutator,
    paper_tester: &dyn PaperTestRunner,
    min_improvement: f64,
    holdout_min_improvement: f64,
    cycle_id: &str,
    progress: &F,
) -> Result<HonestyCheckResult>
where
    F: Fn(CycleProgressEvent),
{
    let mut resolved_canary: Option<Strategy> = None;
    for node in parents {
        if let Ok(strategy) =
            resolve_selected_parent_strategy(cycle_config, strategy_blob_store, node).await
        {
            resolved_canary = Some(strategy);
            break;
        }
    }
    let Some(s) = resolved_canary else {
        return Ok(HonestyCheckResult {
            parent_hash: ContentHash::of_bytes(b""),
            gate_verdict: GateVerdict::Fail {
                reason: "no canary parent available".to_string(),
            },
            passed_check: true,
            sabotage_variant: "none".to_string(),
            message: "Honesty check skipped: no canary parent available this cycle.".to_string(),
        });
    };
    let mi = min_improvement;
    let hmi = holdout_min_improvement;
    let obj = cycle_config.objective;
    // R2: `run_honesty_check` itself degrades a canary eval/trader error to a
    // neutral failed-canary result (it never errors on canary eval), so this
    // `?` only ever propagates a genuine internal bug (e.g. strategy
    // serialization) — which cycle-level isolation (R3) then seals.
    let check = run_honesty_check(
        &s,
        mutator,
        paper_tester,
        move |pd, cd, pu, cu| GateInput {
            parent_day_metrics: pd.clone(),
            child_day_metrics: cd.clone(),
            parent_untouched_metrics: pu.clone(),
            child_untouched_metrics: cu.clone(),
            min_improvement: mi,
            holdout_min_improvement: hmi,
            objective: obj,
            parent_n_trades: pd.n_trades,
            child_n_trades: cd.n_trades,
            min_trade_retention_ratio: config.min_trade_retention_ratio,
            min_realized_return_ratio: config.min_realized_return_ratio,
            low_trade_rescue: false,
        },
        &cycle_config.day_scenario,
        &cycle_config.baseline_scenario,
        config,
        cycle_config.sabotage_seed,
    )
    .await?;
    progress(CycleProgressEvent::HonestyCheckRun {
        session_id: String::new(),
        cycle_id: cycle_id.to_string(),
        passed: check.passed_check,
        sabotage_variant: check.sabotage_variant.clone(),
        message: check.message.clone(),
    });
    Ok(check)
}

/// F32: derive a deterministic exploration seed for the experiment writer from
/// the (unique-per-cycle) `cycle_id` mixed with the mutation index. FNV-1a — no
/// external deps, stable within a build, and varies every cycle so successive
/// cycles on the same parent propose diverse candidates instead of one fixed
/// tweak. A test asserts distinct seeds yield distinct candidates.
pub fn exploration_seed_for(cycle_id: &str, mutation_idx: usize) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in cycle_id.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= mutation_idx as u64;
    h.wrapping_mul(0x0000_0100_0000_01b3)
}

/// Compute the expected experiment kind for `mutation_idx` based on the
/// exploration focus directive rotation. Returns `None` when there are no
/// applicable kinds (the focus check should be skipped).
fn compute_focus_kind(
    mutation_idx: usize,
    strategy: &Strategy,
    config: &AutoOptimizerConfig,
) -> Option<String> {
    let allowed =
        crate::autooptimizer::mutator::applicable_mutation_kinds(strategy, &config.allowed_mutation_kinds);
    if allowed.is_empty() {
        return None;
    }
    // The first entry in the allowed kinds list, rotated by mutation_idx.
    // This mirrors the kind_focus_directive logic (slot = mutation_idx,
    // attempt = 0 for the first attempt).
    let idx = mutation_idx % allowed.len();
    Some(allowed[idx].clone())
}

/// B19: round-robin selection of the `(day_scenario, baseline_scenario)` pair a
/// given candidate is evaluated on.
///
/// - When `pool` is empty, returns the `fallback` pair (the single
///   `day_window`/`baseline_untouched_window` pair) for EVERY candidate — i.e.
///   the legacy behavior, unchanged.
/// - When `pool` is non-empty, returns `pool[mutation_idx % pool.len()]`, so the
///   pairs cycle deterministically across candidates.
///
/// Pure and deterministic so the round-robin can be unit-tested without running
/// any backtests. Returned references borrow from `pool`/`fallback`; both the
/// child evaluation AND the parent baseline it is compared against MUST use the
/// returned pair to keep the gate comparison valid (B19 comparability rule).
pub fn select_scenario_pair<'a>(
    pool: &'a [(Scenario, Scenario)],
    fallback: (&'a Scenario, &'a Scenario),
    mutation_idx: usize,
) -> (&'a Scenario, &'a Scenario) {
    if pool.is_empty() {
        return fallback;
    }
    let (day, baseline) = &pool[mutation_idx % pool.len()];
    (day, baseline)
}
fn simplicity_stats(diff: &MutationDiff) -> SimplicityStats {
    let added = diff.prose.len()
        + diff.params.len()
        + diff.tools.added.len()
        + diff.tools.removed.len()
        + diff.filter.len()
        + if diff.create_filter.is_some() { 1 } else { 0 };
    let removed = diff.prose.iter().filter(|edit| !edit.before.is_empty()).count()
        + diff.params.iter().filter(|edit| !edit.before.is_null()).count()
        + diff.filter.iter().filter(|edit| !edit.before.is_null()).count()
        + diff.tools.removed.len();
    SimplicityStats { added, removed }
}

fn is_map_elites_active(config: &AutoOptimizerConfig, cycle_config: &CycleConfig) -> bool {
    config.map_elites.enabled || cycle_config.objective == Objective::MapElites
}

async fn seed_parent_archive_if_empty(
    pool: &SqlitePool,
    parent_hash: ContentHash,
    root_bundle_hash: Option<ContentHash>,
    evaluation: &PoolEvaluation,
) {
    match load_archive(pool, root_bundle_hash.as_ref()).await {
        Ok(archive) if archive.elites().is_empty() => {
            let elite = elite_from_pool_evaluation(parent_hash, root_bundle_hash, evaluation);
            if let Err(e) = upsert_archive_elite(pool, &elite).await {
                tracing::warn!(
                    parent_hash = %parent_hash.to_hex(),
                    "failed to seed parent into MAP-Elites archive (best-effort, ignoring): {e}"
                );
            }
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(
                parent_hash = %parent_hash.to_hex(),
                "failed to check MAP-Elites archive before seeding parent: {e}"
            );
        }
    }
}

fn objective_metric(
    objective: Objective,
    child_day: &MetricsSummary,
    child_pool: Option<&PoolEvaluation>,
    added: usize,
    simplicity_penalty: f64,
) -> f64 {
    let base = match objective {
        Objective::Consistency => child_pool
            .map(|pool| pool.mean_net_return_pct + pool.profitable_fraction)
            .unwrap_or_else(|| objective.oriented_value(child_day)),
        Objective::MapElites => child_pool
            .map(|pool| pool.composite_fitness)
            .unwrap_or_else(|| objective.oriented_value(child_day)),
        _ => objective.oriented_value(child_day),
    };
    base - simplicity_penalty * added as f64
}

const LOW_TRADE_PARENT_FILL_LEG_FLOOR: u32 = 5;

#[derive(Debug, Clone)]
struct AttemptScorecard {
    source: String,
    change: String,
    verdict: String,
    delta_day: Option<f64>,
    delta_holdout: Option<f64>,
    child_trades: Option<u32>,
    parent_trades: Option<u32>,
    reason: String,
}

fn format_attempt_scorecards(scorecards: &[AttemptScorecard]) -> Option<String> {
    if scorecards.is_empty() {
        return None;
    }
    let mut lines = vec![
        "Recent candidate feedback (Prior Attempt Scorecards — learn from what passed and failed):"
            .to_string(),
        "| Source | Change | Verdict | Day Δ | Holdout Δ | Trades (child/parent) | Reason |"
            .to_string(),
        "|---|---|---|---|---|---|---|".to_string(),
    ];
    for sc in scorecards.iter().take(12) {
        let d_day = sc
            .delta_day
            .map(|v| format!("{v:+.4}"))
            .unwrap_or_else(|| "-".to_string());
        let d_hold = sc
            .delta_holdout
            .map(|v| format!("{v:+.4}"))
            .unwrap_or_else(|| "-".to_string());
        let trades = match (sc.child_trades, sc.parent_trades) {
            (Some(c), Some(p)) => format!("{c}/{p}"),
            _ => "-".to_string(),
        };
        let change = sc.change.replace('|', "/").chars().take(60).collect::<String>();
        let reason = sc.reason.replace('|', "/").chars().take(100).collect::<String>();
        lines.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} |",
            sc.source, change, sc.verdict, d_day, d_hold, trades, reason
        ));
    }
    Some(lines.join("\n"))
}

fn summarize_diff_compact(diff: &MutationDiff) -> String {
    if !diff.params.is_empty() {
        diff.params
            .iter()
            .map(|p| format!("{}={}", p.key, p.after))
            .collect::<Vec<_>>()
            .join(", ")
    } else if !diff.filter.is_empty() {
        diff.filter
            .iter()
            .map(|f| format!("{}={}", f.path, f.after))
            .collect::<Vec<_>>()
            .join(", ")
    } else if diff.create_filter.is_some() {
        "create_filter".to_string()
    } else if !diff.tools.added.is_empty() || !diff.tools.removed.is_empty() {
        format!("tools +{} -{}", diff.tools.added.len(), diff.tools.removed.len())
    } else if !diff.prose.is_empty() {
        format!("prose({})", diff.prose.len())
    } else {
        "empty".to_string()
    }
}

fn low_trade_parent_context(
    parent_day: &MetricsSummary,
    parent_untouched: &MetricsSummary,
    parent: &Strategy,
    config: &AutoOptimizerConfig,
    objective: Objective,
) -> Option<String> {
    let floor = config.min_window_trades.max(LOW_TRADE_PARENT_FILL_LEG_FLOOR);
    if parent_day.n_trades >= floor && parent_untouched.n_trades >= config.min_window_trades {
        return None;
    }

    let filter_allowed = config.allowed_mutation_kinds.iter().any(|k| k == "filter");
    let filter_guidance = match (filter_allowed, parent.filter.is_some()) {
        (true, true) => {
            "Priority 1 (Filter-Loosening Rescue): propose ONE filter-loosening variant for this \
             writer slot. Use ONLY listed tunable filter paths and move thresholds in the \
             pass-more-bars direction (lower lower-bound thresholds like ADX/RVOL, raise upper-bound \
             thresholds, reduce cooldown_bars, raise or clear max_wakeups_per_day). Do not guess unlisted paths."
        }
        (true, false) => {
            "Priority 1: because no filter exists, use the offered filter creation path only if it can \
             admit more qualified bars without removing risk controls."
        }
        (false, _) => {
            "Filter edits are not allowed for this run; do not pretend to widen the gate. \
             Prefer allowed parameter/prose changes that can improve fills, exits, or sizing."
        }
    };

    Some(format!(
        "Current parent sample-size warning:\n\
         - Parent day-window fill legs: {day_trades}, holdout fill legs: {holdout_trades} (below the {floor}-leg floor).\n\
         - Parent day-window {objective}: {day_score:.4}.\n\
         - Parent holdout-window {objective}: {holdout_score:.4}.\n\
         At this sample size, a 0.0 objective delta can mean 'not enough fills to measure', not \
         'no behavioral change'. Low-trade rescue mode is active: increasing trade volume with \
         bounded drawdown passes.\n\
         {filter_guidance}\n\
         Priority 2: if this writer slot is focused on params/prose instead of filter, tune conviction, \
         sizing, or exit management only in ways that can create measurable fill-leg differences. \
         Return exactly ONE experiment; sibling writer calls handle other variants.",
        day_trades = parent_day.n_trades,
        holdout_trades = parent_untouched.n_trades,
        floor = floor,
        objective = objective.label(),
        day_score = objective.oriented_value(parent_day),
        holdout_score = objective.oriented_value(parent_untouched),
    ))
}

fn gate_target_context(
    parent_day: &MetricsSummary,
    parent_untouched: &MetricsSummary,
    config: &AutoOptimizerConfig,
    objective: Objective,
) -> String {
    let parent_day_score = objective.oriented_value(parent_day);
    let parent_holdout_score = objective.oriented_value(parent_untouched);
    let required_day_score = parent_day_score + config.min_improvement;
    let required_holdout_score = parent_holdout_score + config.holdout_min_improvement;
    let parent_worst_drawdown = parent_day
        .max_drawdown_pct
        .abs()
        .max(parent_untouched.max_drawdown_pct.abs());
    let drawdown_ceiling = parent_worst_drawdown * 1.5;
    let min_child_trades = if parent_day.n_trades == 0 {
        None
    } else {
        Some(((parent_day.n_trades as f64) * config.min_trade_retention_ratio).floor() as u32)
    }
    .map(|n| n.max(1));

    let trade_line = match min_child_trades {
        Some(n) => format!(
            "- Trade-retention guard: child must execute at least {n} fill legs ({:.0}% of parent's {}).",
            config.min_trade_retention_ratio * 100.0,
            parent_day.n_trades
        ),
        None => "- Trade-retention guard: parent has 0 fill legs on this window; do not optimize toward a no-trade child.".to_string(),
    };
    let realized_line = if config.min_realized_return_ratio > 0.0 {
        format!(
            "- Realized-return guard: if total return is positive, child must book at least {:.0}% of that return.",
            config.min_realized_return_ratio * 100.0
        )
    } else {
        "- Realized-return guard: disabled for this run.".to_string()
    };

    format!(
        "Gate target contract for this writer slot (advisory; the deterministic gate remains authoritative):\n\
         - Objective: {objective}; parent day {parent_day_score:.4}, required child day ≥ {required_day_score:.4} (Δ ≥ {day_eps:.4}).\n\
         - Parent holdout {parent_holdout_score:.4}, required child holdout ≥ {required_holdout_score:.4} (Δ ≥ {holdout_eps:.4}).\n\
         - Drawdown guard: child worst drawdown must stay ≤ {drawdown_ceiling:.4}% (1.5× parent worst {parent_worst_drawdown:.4}%) unless objective is max_drawdown.\n\
         {trade_line}\n\
         {realized_line}\n\
         Prefer experiments with a plausible reason to improve BOTH day and holdout objective without expanding drawdown.",
        objective = objective.label(),
        day_eps = config.min_improvement,
        holdout_eps = config.holdout_min_improvement,
    )
}

fn combine_writer_advisory_context(
    memory_context: Option<&str>,
    gate_context: Option<&str>,
    low_trade_context: Option<&str>,
) -> Option<String> {
    let mut sections = Vec::new();
    if let Some(ctx) = memory_context.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("Prior optimizer outcomes on similar strategies:\n{ctx}"));
    }
    if let Some(ctx) = gate_context.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(ctx.to_string());
    }
    if let Some(ctx) = low_trade_context.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(ctx.to_string());
    }
    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

async fn process_parent_mutations<F>(
    pool: &SqlitePool,
    strategy_blob_store: &BlobStore,
    parent_node: &LineageNode,
    parent_strategy: &Strategy,
    cycle_id: &str,
    min_improvement: f64,
    holdout_min_improvement: f64,
    cycle_config: &CycleConfig,
    config: &AutoOptimizerConfig,
    mutator: &Mutator,
    judge: &Judge,
    paper_tester: &dyn PaperTestRunner,
    baseline_cache: &BaselineCache,
    parent_pool_evaluation: Option<&PoolEvaluation>,
    progress: &F,
    _findings_by_node: &mut HashMap<ContentHash, Vec<Finding>>,
    dsr_prefix: Option<&str>,
    dspy_ctx: Option<&DspyContext>,
    memory: Option<&crate::agent::memory_recorder::MemoryRecorder>,
    cancel: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pause: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<(Vec<LineageNode>, Vec<LineageNode>, Vec<LineageNode>, usize, usize)>
where
    F: Fn(CycleProgressEvent),
{
    assert!(
        cycle_config.mutations_per_parent <= 64,
        "mutations_per_parent exceeds bound"
    );
    let mut active: Vec<LineageNode> = Vec::new();
    let mut suspect: Vec<LineageNode> = Vec::new();
    let mut rejected: Vec<LineageNode> = Vec::new();
    let mut no_candidate_count: usize = 0;
    let mut errored_count: usize = 0;
    let mut breaker = ConsecutiveErrors::new(cycle_config.max_consecutive_errors);
    let scenario_pool_active = cycle_config.regime_set.is_empty() && !cycle_config.scenario_pool.is_empty();
    let mut map_elites_archive: Option<MapElitesArchive> = if is_map_elites_active(config, cycle_config) {
        load_archive(pool, cycle_config.root_bundle_hash.as_ref()).await.ok()
    } else {
        None
    };
    // Per-parent cache of the sampled scenario pair's parent metrics, keyed by
    // (day id, baseline id). Filled lazily on first use per pair so repeated
    // mutations on the same round-robin pair don't re-run the parent backtest.
    let mut parent_pool_metrics: HashMap<(String, String), (MetricsSummary, MetricsSummary)> = HashMap::new();

    let (parent_day, parent_untouched) = if cycle_config.regime_set.is_empty() && !scenario_pool_active {
        progress(CycleProgressEvent::PhaseStarted {
            session_id: String::new(),
            cycle_id: cycle_id.to_string(),
            parent_hash: Some(parent_node.bundle_hash.to_hex()),
            phase: Phase::EvalDayWindow,
            detail: "Evaluating parent baseline on the day window".to_string(),
        });
        let day_t0 = Instant::now();
        let pd = paper_tester
            .run(parent_strategy, &cycle_config.day_scenario)
            .await?;
        progress(CycleProgressEvent::PhaseFinished {
            session_id: String::new(),
            cycle_id: cycle_id.to_string(),
            parent_hash: Some(parent_node.bundle_hash.to_hex()),
            phase: Phase::EvalDayWindow,
            duration_ms: day_t0.elapsed().as_millis() as u64,
        });
        progress(CycleProgressEvent::PhaseStarted {
            session_id: String::new(),
            cycle_id: cycle_id.to_string(),
            parent_hash: Some(parent_node.bundle_hash.to_hex()),
            phase: Phase::EvalUntouchedWindow,
            detail: "Evaluating parent baseline on the untouched window".to_string(),
        });
        let unt_t0 = Instant::now();
        let pu = paper_tester
            .run(parent_strategy, &cycle_config.baseline_scenario)
            .await?;
        progress(CycleProgressEvent::PhaseFinished {
            session_id: String::new(),
            cycle_id: cycle_id.to_string(),
            parent_hash: Some(parent_node.bundle_hash.to_hex()),
            phase: Phase::EvalUntouchedWindow,
            duration_ms: unt_t0.elapsed().as_millis() as u64,
        });
        if config.min_window_trades > 0
            && (pd.n_trades < config.min_window_trades || pu.n_trades < config.min_window_trades)
        {
            tracing::info!(
                cycle_id,
                day_trades = pd.n_trades,
                untouched_trades = pu.n_trades,
                min_window_trades = config.min_window_trades,
                "parent below min_window_trades; entering low-trade filter-loosening rescue mode"
            );
        }
        (pd, pu)
    } else {
        (MetricsSummary::default(), MetricsSummary::default())
    };

    // Fix 2 + 3: validate regime set (duplicate labels, day/baseline overlap)
    // before entering the mutation loop. Returns immediately on the first
    // violation so invalid configs are caught before any backtest cost is paid.
    if !cycle_config.regime_set.is_empty() {
        validate_regime_set(&cycle_config.regime_set)?;
    }

    // Phase 2: pre-compute parent metrics once per regime window so every child
    // mutation in this loop can reuse them. Empty when regime_set is empty.
    let mut parent_regime_metrics: HashMap<String, (MetricsSummary, MetricsSummary)> = HashMap::new();
    for rw in &cycle_config.regime_set {
        let (regime_day_scen, regime_baseline_scen) = build_regime_scenario_pair(cycle_config, rw)?;
        let pd = paper_tester.run(parent_strategy, &regime_day_scen).await?;
        let pu = paper_tester
            .run(parent_strategy, &regime_baseline_scen)
            .await?;
        parent_regime_metrics.insert(rw.label.clone(), (pd, pu));
    }

    // P3: recall prior optimizer outcomes on similar strategies (once per
    // parent) to advise the experiment writer. Best-effort and eval-temporal-
    // safe — forward the scenario start so Patterns trained inside the window
    // can't leak; any recall error / missing embedder degrades to `None`
    // (plain prompt) and never fails the cycle. This is advisory only; the F32
    // exploration seed + hard avoid-set still govern exact repeats.
    let mutation_memory_context: Option<String> = match memory {
        None => None,
        Some(mem) => {
            let query = crate::autooptimizer::program_view::to_markdown(parent_strategy);
            match mem
                .recall_in_namespace(
                    crate::autooptimizer::mutator::MUTATIONS_NS,
                    &query,
                    5,
                    Some(cycle_config.day_scenario.time_window.start),
                )
                .await
            {
                Ok(crate::agent::memory_recorder::RecallResult::Hits { matches, .. })
                    if !matches.is_empty() =>
                {
                    Some(crate::agent::memory_recorder::render_recalled_patterns(&matches))
                }
                Ok(_) => None,
                Err(e) => {
                    tracing::warn!("mutator memory recall failed (best-effort, ignoring): {e}");
                    None
                }
            }
        }
    };

    // F32: every candidate this parent has ALREADY produced (across all prior
    // cycles), so the mutator can be steered away from re-deriving them and any
    // duplicate is dropped before it spends a backtest. Best-effort: a lineage
    // read failure just yields an empty set (the in-mutator guard still holds for
    // candidates produced within this cycle). Accumulates within the cycle too.
    let lineage = LineageStore::new(pool.clone());
    let mut avoid: HashSet<ContentHash> = lineage
        .children_of(&parent_node.bundle_hash)
        .await
        .map(|kids| kids.into_iter().map(|n| n.bundle_hash).collect())
        .unwrap_or_default();

    // Load cross-cycle gate records for this parent/children + per-strategy
    // advisory anti-patterns directly from SQLite so mutator feedback never
    // relies solely on Tier::Pattern distillation.
    let mut prior_hashes: Vec<ContentHash> = Vec::with_capacity(avoid.len() + 1);
    prior_hashes.push(parent_node.bundle_hash);
    prior_hashes.extend(avoid.iter().copied());
    let cross_cycle_scorecards: Vec<AttemptScorecard> =
        match load_recent_gate_records_for_hashes(pool, &prior_hashes, 6).await {
            Ok(rows) => rows
                .into_iter()
                .map(|r| AttemptScorecard {
                    source: "prior-cycle".to_string(),
                    change: r
                        .rationale
                        .unwrap_or_else(|| r.bundle_hash.chars().take(8).collect()),
                    verdict: if r.verdict == "passed" {
                        "passed".to_string()
                    } else {
                        "rejected".to_string()
                    },
                    delta_day: r.delta_day,
                    delta_holdout: r.delta_holdout,
                    child_trades: r.child_n_trades,
                    parent_trades: r.parent_n_trades,
                    reason: r.reason.unwrap_or_default(),
                })
                .collect(),
            Err(_) => Vec::new(),
        };
    let advisory_anti_pattern_text: Option<String> =
        match crate::autooptimizer::anti_pattern::load_advisory_anti_patterns(
            pool,
            &parent_strategy.manifest.id,
            5,
        )
        .await
        {
            Ok(patterns) if !patterns.is_empty() => {
                let items = patterns
                    .into_iter()
                    .map(|p| format!("- [{}] ({}x) {}", p.code, p.occurrence_count, p.description))
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(format!("Recurring strategy failure modes to avoid:\n{items}"))
            }
            _ => None,
        };
    let mut within_cycle_scorecards: Vec<AttemptScorecard> = Vec::new();

    // Resolve each agent's real system_prompt from the agent library and
    // build a `parent_for_mutator` clone that has prompt_override injected on
    // every agent. This puts the full prompt text INSIDE the AgentRef JSON block
    // that `to_markdown_with_resolved_prompts` renders — the LLM sees it as a
    // structured field it can copy into `after`, not as free text outside the
    // JSON fences.
    //
    // Slot resolution: match by the agent ref's role/capability first, then
    // fall back to slots named "main", then fall back to slots.first().
    //
    // The ORIGINAL `parent_strategy` stays untouched (no prompt_override) so
    // apply_to and lineage hashing use the same byte-identical parent the cycle
    // loaded. Only the mutator sees the enriched clone.
    let parent_for_mutator = {
        let agent_store = crate::agents::AgentStore::new(pool.clone());
        let mut clone = parent_strategy.clone();
        for agent_ref in &mut clone.agents {
            let role = agent_ref.canonical_role();
            if agent_ref.prompt.is_empty() {
                match agent_store.get(&agent_ref.agent_id).await {
                    Ok(Some(agent)) => {
                        let slot = resolve_slot_for_role(&agent.slots, agent_ref);
                        match slot {
                            Some(slot) if !slot.system_prompt.is_empty() => {
                                let prompt_len = slot.system_prompt.len();
                                agent_ref.prompt = slot.system_prompt.clone();
                                tracing::info!(
                                    target: "xvision::autooptimizer::prompt",
                                    agent_id = %agent_ref.agent_id,
                                    role = %role,
                                    slot_name = %slot.name,
                                    prompt_len,
                                    "injected library prompt as prompt_override on mutator's parent clone"
                                );
                            }
                            Some(slot) => {
                                tracing::warn!(
                                    target: "xvision::autooptimizer::prompt",
                                    agent_id = %agent_ref.agent_id,
                                    role = %role,
                                    slot_name = %slot.name,
                                    "agent slot has empty system_prompt"
                                );
                            }
                            None => {
                                tracing::warn!(
                                    target: "xvision::autooptimizer::prompt",
                                    agent_id = %agent_ref.agent_id,
                                    role = %role,
                                    n_slots = agent.slots.len(),
                                    "resolve_slot_for_role returned None for agent"
                                );
                            }
                        }
                    }
                    Ok(None) => {
                        tracing::error!(
                            target: "xvision::autooptimizer::prompt",
                            agent_id = %agent_ref.agent_id,
                            role = %role,
                            "agent not found in agent_library"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            target: "xvision::autooptimizer::prompt",
                            agent_id = %agent_ref.agent_id,
                            role = %role,
                            error = %e,
                            "DB error resolving agent prompt for mutator context (skipping)"
                        );
                    }
                }
            } else {
                tracing::info!(
                    target: "xvision::autooptimizer::prompt",
                    agent_id = %agent_ref.agent_id,
                    role = %role,
                    prompt_len = agent_ref.prompt.len(),
                    "agent already has prompt_override — using existing override"
                );
            }
        }
        clone
    };

    // Clone parent_strategy as a mutable enriched copy with resolved library
    // prompts injected. This enriched parent is used for apply_to() so child
    // strategies carry the full prompt forward. Without this, children clone
    // an empty `prompt` field and produce results identical to baseline.
    let enriched_parent = {
        let mut clone = parent_strategy.clone();
        for (i, src) in parent_for_mutator.agents.iter().enumerate() {
            if !src.prompt.is_empty() {
                if let Some(dst) = clone.agents.get_mut(i) {
                    if dst.prompt.is_empty() {
                        dst.prompt = src.prompt.clone();
                    }
                }
            }
        }
        clone
    };

    // Extract the first resolved prompt from the enriched clone as the base
    // instruction for DSPy warm-start. This ensures the optimizer improves FROM
    // the real agent prompt rather than generating from scratch.
    let base_instruction: Option<String> = parent_for_mutator.agents.iter().find_map(|a| {
        let p = a.prompt.as_str();
        if p.is_empty() {
            None
        } else {
            Some(p.to_string())
        }
    });

    for mutation_idx in 0..cycle_config.mutations_per_parent {
        // F28: stop launching further candidates once the operator cancels.
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            break;
        }
        // P4: pause checkpoint — suspend here between mutations if pause flag is
        // set; poll every 1s until cleared (resume) or cancelled.
        while pause.is_some_and(|p| p.load(std::sync::atomic::Ordering::Relaxed)) {
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            break;
        }
        // F32: a per-cycle, per-mutation exploration seed so the experiment writer
        // proposes DIVERSE candidates across cycles (it was deterministic — same
        // parent always yielded the identical candidate, so the optimizer never
        // explored). The cycle_id is unique per cycle (ULID), so hashing it varies
        // the seed every run; mixing the mutation index varies it within a cycle.
        let exploration_seed = exploration_seed_for(cycle_id, mutation_idx);
        // B19 + low-trade guidance: choose this candidate's scoring pair before
        // writer proposal so the mutator sees the parent sample size for the SAME
        // window the numeric gate will later compare against. Legacy/regime-empty
        // runs reuse the eager parent metrics; scenario-pool runs compute/cache
        // the sampled pair's parent metrics here instead of after proposal.
        let (sampled_day, sampled_baseline) = select_scenario_pair(
            &cycle_config.scenario_pool,
            (&cycle_config.day_scenario, &cycle_config.baseline_scenario),
            mutation_idx,
        );
        let (gate_parent_day, gate_parent_untouched) = if scenario_pool_active {
            let pair_key = (sampled_day.id.clone(), sampled_baseline.id.clone());
            if !parent_pool_metrics.contains_key(&pair_key) {
                let pd = paper_tester.run(parent_strategy, sampled_day).await?;
                let pu = paper_tester.run(parent_strategy, sampled_baseline).await?;
                parent_pool_metrics.insert(pair_key.clone(), (pd, pu));
            }
            let (pd, pu) = parent_pool_metrics
                .get(&pair_key)
                .expect("parent pool metrics just inserted");
            (pd.clone(), pu.clone())
        } else {
            (parent_day.clone(), parent_untouched.clone())
        };
        let low_trade_rescue = config.min_window_trades > 0
            && if let Some(parent_pool) = parent_pool_evaluation {
                let total: usize = parent_pool.outcomes.iter().map(|o| o.n_trades).sum();
                let mean = total as f64 / parent_pool.outcomes.len().max(1) as f64;
                mean < config.min_window_trades as f64
            } else {
                gate_parent_day.n_trades < config.min_window_trades
                    || gate_parent_untouched.n_trades < config.min_window_trades
            };
        let low_trade_context = if cycle_config.regime_set.is_empty() {
            low_trade_parent_context(
                &gate_parent_day,
                &gate_parent_untouched,
                parent_strategy,
                config,
                cycle_config.objective,
            )
        } else {
            None
        };
        let gate_context = if cycle_config.regime_set.is_empty() {
            Some(gate_target_context(
                &gate_parent_day,
                &gate_parent_untouched,
                config,
                cycle_config.objective,
            ))
        } else {
            None
        };
        let mut combined_scorecards = within_cycle_scorecards.clone();
        combined_scorecards.extend(cross_cycle_scorecards.iter().cloned());
        let scorecard_text = format_attempt_scorecards(&combined_scorecards);
        let mut advisory_parts: Vec<String> = Vec::new();
        if let Some(sc) = scorecard_text {
            advisory_parts.push(sc);
        }
        if let Some(ap) = advisory_anti_pattern_text.as_deref() {
            advisory_parts.push(ap.to_string());
        }
        if let Some(mem_ctx) = mutation_memory_context.as_deref() {
            advisory_parts.push(mem_ctx.to_string());
        }
        let merged_memory_context = if advisory_parts.is_empty() {
            None
        } else {
            Some(advisory_parts.join("\n\n"))
        };
        let writer_advisory_context = combine_writer_advisory_context(
            merged_memory_context.as_deref(),
            gate_context.as_deref(),
            low_trade_context.as_deref(),
        );
        // When tournament_enabled, run the 3-candidate Borda-count tournament
        // instead of a direct propose call. Incumbent win means no candidate
        // beat the parent this iteration.
        //
        // F14/F15 (2026-06-04): every "no usable candidate" branch now emits a
        // `NoCandidate` event instead of a silent `continue`, so a cycle that
        // produced nothing is distinguishable in the CLI summary and panel from
        // one that gated a real experiment.
        let ph_str = parent_node.bundle_hash.to_hex();
        progress(CycleProgressEvent::PhaseStarted {
            session_id: String::new(),
            cycle_id: cycle_id.to_string(),
            parent_hash: Some(ph_str.clone()),
            phase: Phase::WriterProposing,
            detail: "Experiment writer proposing candidate".to_string(),
        });
        let writer_t0 = Instant::now();
        let mut tournament_votes: Option<
            Vec<(
                crate::autooptimizer::tournament::JudgePersona,
                crate::autooptimizer::tournament::BordaVote,
            )>,
        > = None;
        let mut tournament_winner_index: Option<usize> = None;
        let mut tournament_candidates: Option<
            Vec<crate::autooptimizer::tournament::TournamentCandidate>,
        > = None;
        let mut tournament_borda_scores: Option<[u32; crate::autooptimizer::tournament::CANDIDATE_COUNT]> =
            None;
        let diff_result: Option<crate::autooptimizer::mutator::MutationDiff> = if config.tournament_enabled {
            use crate::autooptimizer::tournament::TournamentRunner;
            let runner = TournamentRunner::from_mutator(mutator);
            match runner
                .run_tournament(
                    &parent_for_mutator,
                    config,
                    None,
                    writer_advisory_context.as_deref(),
                ) // prompts injected into clone
                .await
            {
                Ok(r) if r.incumbent_wins => {
                    no_candidate_count += 1;
                    progress(CycleProgressEvent::PhaseFinished {
                        session_id: String::new(),
                        cycle_id: cycle_id.to_string(),
                        parent_hash: Some(ph_str.clone()),
                        phase: Phase::WriterProposing,
                        duration_ms: writer_t0.elapsed().as_millis() as u64,
                    });
                    progress(CycleProgressEvent::NoCandidate {
                        session_id: String::new(),
                        cycle_id: cycle_id.to_string(),
                        parent_hash: parent_node.bundle_hash.to_hex(),
                        reason: "tournament incumbent retained (no challenger improved on the parent)"
                            .to_string(),
                    });
                    continue;
                }
                Ok(r) => {
                    tournament_votes = Some(r.per_persona_votes);
                    tournament_winner_index = Some(r.winner_index);
                    tournament_candidates = Some(r.candidates);
                    tournament_borda_scores = Some(r.borda_scores);
                    Some(r.winner_diff)
                }
                Err(e) => {
                    no_candidate_count += 1;
                    progress(CycleProgressEvent::PhaseFinished {
                        session_id: String::new(),
                        cycle_id: cycle_id.to_string(),
                        parent_hash: Some(ph_str.clone()),
                        phase: Phase::WriterProposing,
                        duration_ms: writer_t0.elapsed().as_millis() as u64,
                    });
                    progress(CycleProgressEvent::NoCandidate {
                        session_id: String::new(),
                        cycle_id: cycle_id.to_string(),
                        parent_hash: parent_node.bundle_hash.to_hex(),
                        reason: format!("tournament failed: {e}"),
                    });
                    continue;
                }
            }
        } else {
            match mutator
                .propose(
                    &parent_for_mutator,
                    config,
                    dsr_prefix,
                    exploration_seed,
                    mutation_idx,
                    writer_advisory_context.as_deref(),
                    &avoid,
                    None, // prompts are injected directly into parent_for_mutator
                )
                .await
            {
                Ok(d) => Some(d),
                Err(e) => {
                    // The mutator exhausted its retries without a distinct,
                    // valid diff (e.g. every attempt was an identity/no-op —
                    // F14). Surface it rather than exiting the iteration silently.
                    no_candidate_count += 1;
                    progress(CycleProgressEvent::PhaseFinished {
                        session_id: String::new(),
                        cycle_id: cycle_id.to_string(),
                        parent_hash: Some(ph_str.clone()),
                        phase: Phase::WriterProposing,
                        duration_ms: writer_t0.elapsed().as_millis() as u64,
                    });
                    progress(CycleProgressEvent::NoCandidate {
                        session_id: String::new(),
                        cycle_id: cycle_id.to_string(),
                        parent_hash: parent_node.bundle_hash.to_hex(),
                        reason: format!("experiment writer produced no usable candidate: {e}"),
                    });
                    continue;
                }
            }
        };
        let mut diff = diff_result.expect("diff_result is None only on continue paths above");
        // Phase 2 dimension gate: simplicity — reject parameter explosions before
        // spending backtest tokens. The numeric gate still runs afterward for
        // candidates that pass this dimension.
        {
            let simplicity_verdict = crate::autooptimizer::gate::check_dimension_simplicity(&diff);
            if let GateVerdict::Fail { reason } = &simplicity_verdict {
                progress(CycleProgressEvent::NoCandidate {
                    session_id: String::new(),
                    cycle_id: cycle_id.to_string(),
                    parent_hash: parent_node.bundle_hash.to_hex(),
                    reason: format!("simplicity check failed: {reason}"),
                });
                no_candidate_count += 1;
                continue;
            }
        }
        progress(CycleProgressEvent::PhaseFinished {
            session_id: String::new(),
            cycle_id: cycle_id.to_string(),
            parent_hash: Some(ph_str.clone()),
            phase: Phase::WriterProposing,
            duration_ms: writer_t0.elapsed().as_millis() as u64,
        });
        // F12 defensive guard: never gate or persist a child byte-identical to
        // its parent. The mutator already rejects identity diffs, but the
        // tournament path does not, and a no-op child's content hash equals the
        // parent's — inserting it would overwrite (corrupt) the parent node and
        // create a self-parent cycle in the lineage graph.
        let mut candidate = diff.apply_to(&enriched_parent);
        let mut candidate_hash = serde_json::to_value(&candidate)
            .map(|v| ContentHash::of_json(&v))
            .ok();
        let is_identity = candidate_hash.as_ref() == Some(&parent_node.bundle_hash);
        if is_identity {
            tracing::debug!(
                cycle_id,
                parent_hash = %parent_node.bundle_hash.to_hex(),
                "skipping identity (no-op) mutation diff — guaranteed 0.0 delta, no backtest spent",
            );
            no_candidate_count += 1;
            progress(CycleProgressEvent::NoCandidate {
                session_id: String::new(),
                cycle_id: cycle_id.to_string(),
                parent_hash: parent_node.bundle_hash.to_hex(),
                reason: "experiment writer produced a no-op (identity) diff".to_string(),
            });
            continue;
        }

        if let Err(error) =
            crate::autooptimizer::validator::validate_optimizer_candidate_route(&enriched_parent, &candidate)
        {
            let reason = format!("{}: {}", error.code(), error.message);
            tracing::debug!(cycle_id, %reason, "rejecting Route Builder topology mutation");
            no_candidate_count += 1;
            progress(CycleProgressEvent::NoCandidate {
                session_id: String::new(),
                cycle_id: cycle_id.to_string(),
                parent_hash: parent_node.bundle_hash.to_hex(),
                reason,
            });
            continue;
        }

        // Honesty-gate reinforcement: check prose prompt semantic integrity ONLY
        // when the mutation actually targets prose (don't block filter/param
        // mutations on unrelated existing agent prompts).
        if diff.kind == MutationKind::Prose || !diff.prose.is_empty() {
            if let Some(override_prompt) = candidate.agents.iter().find_map(|a| {
                let p = a.prompt.as_str();
                if p.is_empty() {
                    None
                } else {
                    Some(p)
                }
            }) {
                if let Err(failures) = crate::autooptimizer::canary::validate_prompt_semantics(override_prompt) {
                    let reason = format!("semantic prompt check failed: {}", failures.join("; "));
                    tracing::debug!(cycle_id, %reason, "rejecting semantically broken prose mutation");
                    no_candidate_count += 1;
                    within_cycle_scorecards.push(AttemptScorecard {
                        source: format!("attempt-{mutation_idx}"),
                        change: summarize_diff_compact(&diff),
                        verdict: "no_candidate".to_string(),
                        delta_day: None,
                        delta_holdout: None,
                        child_trades: None,
                        parent_trades: None,
                        reason: reason.clone(),
                    });
                    progress(CycleProgressEvent::NoCandidate {
                        session_id: String::new(),
                        cycle_id: cycle_id.to_string(),
                        parent_hash: parent_node.bundle_hash.to_hex(),
                        reason,
                    });
                    continue;
                }
            }
        }
        // Strategy-level semantic integrity check: validates the candidate's risk
        // params and config are sane (non-zero position sizing, sensible cadence,
        // etc.). Catches broken mutations at the param/config level that the
        // prose-only check above doesn't catch (e.g. zero `risk_pct_per_trade`
        // set in risk config — the prompt text might still look fine).
        if let Err(failures) = crate::autooptimizer::canary::validate_strategy_semantics(&candidate) {
            let reason = format!("strategy semantic check failed: {}", failures.join("; "));
            tracing::debug!(cycle_id, %reason, "rejecting semantically broken candidate strategy");
            no_candidate_count += 1;
            progress(CycleProgressEvent::NoCandidate {
                session_id: String::new(),
                cycle_id: cycle_id.to_string(),
                parent_hash: parent_node.bundle_hash.to_hex(),
                reason,
            });
            continue;
        }
        if candidate.is_mechanistic() && cycle_config.regime_set.is_empty() {
            if let Ok((polished_diff, polished_candidate)) =
                crate::autooptimizer::grid::local_coordinate_polish(
                    paper_tester,
                    &enriched_parent,
                    diff.clone(),
                    candidate.clone(),
                    sampled_day,
                    cycle_config.objective,
                )
                .await
            {
                diff = polished_diff;
                candidate = polished_candidate;
                candidate_hash = serde_json::to_value(&candidate)
                    .map(|v| ContentHash::of_json(&v))
                    .ok();
            }
        }
        // F32 backstop: drop a candidate this parent has already produced (in a
        // prior cycle OR earlier this cycle) before it spends four backtests on a
        // known result. The mutator's `already_tried` retry normally prevents this,
        // but this also covers the tournament path and any model that ignores the
        // retry hint — the hard guarantee that repeat cycles can't re-evaluate the
        // same candidate forever.
        if let Some(h) = candidate_hash.as_ref() {
            if avoid.contains(h) {
                tracing::debug!(
                    cycle_id,
                    parent_hash = %parent_node.bundle_hash.to_hex(),
                    child_hash = %h.to_hex(),
                    "skipping duplicate candidate already evaluated on this parent — no backtest spent",
                );
                no_candidate_count += 1;
                progress(CycleProgressEvent::NoCandidate {
                    session_id: String::new(),
                    cycle_id: cycle_id.to_string(),
                    parent_hash: parent_node.bundle_hash.to_hex(),
                    reason: "experiment writer re-derived a candidate already evaluated on this parent"
                        .to_string(),
                });
                continue;
            }
        }
        progress(CycleProgressEvent::MutationProposed {
            session_id: String::new(),
            cycle_id: cycle_id.to_string(),
            parent_hash: parent_node.bundle_hash.to_hex(),
            child_hash: candidate_hash.as_ref().map(|h| h.to_hex()).unwrap_or_default(),
            mutator_model: mutator.model.clone(),
        });
        progress(CycleProgressEvent::PhaseStarted {
            session_id: String::new(),
            cycle_id: cycle_id.to_string(),
            parent_hash: Some(ph_str.clone()),
            phase: Phase::GateEvaluating,
            detail: "Running backtests and numeric gate".to_string(),
        });
        // The pool path evaluates every candidate on every pair. The selected
        // pair remains the primary window used for the existing detail fields.
        let (sampled_day, sampled_baseline) = select_scenario_pair(
            &cycle_config.scenario_pool,
            (&cycle_config.day_scenario, &cycle_config.baseline_scenario),
            mutation_idx,
        );
        let simplicity = simplicity_stats(&diff);
        let pool_comparison = if scenario_pool_active {
            let parent_pool = parent_pool_evaluation.expect("scenario pool parent evaluation is present");
            Some(compare_pool_evaluations(
                evaluate_pool(paper_tester, &candidate, &cycle_config.scenario_pool).await?,
                parent_pool,
            ))
        } else {
            None
        };
        let improves_archive_cell = match (map_elites_archive.as_ref(), pool_comparison.as_ref()) {
            (Some(archive), Some(comparison)) => {
                let probe_hash = candidate_hash.unwrap_or(parent_node.bundle_hash);
                let probe = elite_from_pool_evaluation(
                    probe_hash,
                    cycle_config.root_bundle_hash,
                    &comparison.child,
                );
                Some(archive.would_improve_cell(&probe.cell, probe.fitness))
            }
            _ => None,
        };
        if scenario_pool_active {
            // B19 observability: the proposal currently gives operators no way to
            // tell which regime a candidate was scored on. Emit the sampled pair's
            // label (display_name carries the window) so the round-robin is visible
            // in cycle logs / SSE-adjacent tracing.
            tracing::info!(
                cycle_id,
                parent_hash = %ph_str,
                mutation_idx,
                scenario_label = %sampled_day.display_name,
                scenario_day = %sampled_day.description,
                "B19 round-robin: candidate evaluated on sampled scenario pair"
            );
        }

        let change_summary = summarize_diff_compact(&diff);
        let gate_t0 = Instant::now();
        let gate_result = gate_and_classify(
            &enriched_parent,
            diff,
            cycle_config,
            paper_tester,
            config.baseline_direction,
            baseline_cache,
            &parent_day,
            &parent_untouched,
            min_improvement,
            holdout_min_improvement,
            config.min_trade_retention_ratio,
            config.min_realized_return_ratio,
            &parent_regime_metrics,
            sampled_day,
            sampled_baseline,
            pool_comparison.as_ref(),
            improves_archive_cell,
            Some(simplicity),
            low_trade_rescue,
            progress,
            cycle_id,
            &ph_str,
        )
        .await;
        let outcome = match gate_result {
            Ok(o) => {
                breaker.record_success();
                progress(CycleProgressEvent::PhaseFinished {
                    session_id: String::new(),
                    cycle_id: cycle_id.to_string(),
                    parent_hash: Some(ph_str.clone()),
                    phase: Phase::GateEvaluating,
                    duration_ms: gate_t0.elapsed().as_millis() as u64,
                });
                o
            }
            Err(e) => {
                errored_count += 1;
                let tripped = breaker.record_failure();
                progress(CycleProgressEvent::PhaseFinished {
                    session_id: String::new(),
                    cycle_id: cycle_id.to_string(),
                    parent_hash: Some(ph_str.clone()),
                    phase: Phase::GateEvaluating,
                    duration_ms: gate_t0.elapsed().as_millis() as u64,
                });
                progress(CycleProgressEvent::CandidateError {
                    session_id: String::new(),
                    cycle_id: cycle_id.to_string(),
                    parent_hash: ph_str.clone(),
                    reason: format!("candidate eval failed: {e}"),
                });
                if tripped {
                    return Err(anyhow::anyhow!(
                        "optimizer halted: {} consecutive candidate eval failures \
                         (--max-consecutive-errors={}); last: {e}",
                        cycle_config.max_consecutive_errors,
                        cycle_config.max_consecutive_errors,
                    ));
                }
                continue;
            }
        };
        // Fix 1+2: build_and_insert_node now atomically writes node + regime rows
        // and returns the *resolved* status (which may be Active when the
        // collision-guard preserves an existing active node).  Emit the SSE event
        // and route the result bucket from the resolved status, not outcome.status.
        let (node, resolved_status) = build_and_insert_node(
            pool,
            strategy_blob_store,
            &outcome,
            parent_node,
            cycle_id,
            config.objective,
            cycle_config.sabotage_seed,
        )
        .await?;
        let outcome_str = match &resolved_status {
            LineageStatus::Active => "kept",
            LineageStatus::Quarantined => "suspect",
            LineageStatus::Rejected => "dropped",
        };
        let gate_reason = match &outcome.verdict {
            GateVerdict::Fail { reason } => Some(reason.clone()),
            GateVerdict::Pass => None,
        };
        within_cycle_scorecards.push(AttemptScorecard {
            source: format!("attempt-{mutation_idx}"),
            change: change_summary,
            verdict: outcome_str.to_string(),
            delta_day: outcome.gate_scores.as_ref().map(|gs| gs.delta_day),
            delta_holdout: outcome.gate_scores.as_ref().map(|gs| gs.delta_holdout),
            child_trades: outcome.gate_scores.as_ref().and_then(|gs| gs.child_n_trades),
            parent_trades: outcome.gate_scores.as_ref().and_then(|gs| gs.parent_n_trades),
            reason: gate_reason.clone().unwrap_or_else(|| "passed".to_string()),
        });
        progress(CycleProgressEvent::MutationGated {
            session_id: String::new(),
            cycle_id: cycle_id.to_string(),
            child_hash: outcome.child_hash.to_hex(),
            passed: matches!(outcome.verdict, GateVerdict::Pass),
            outcome: outcome_str.to_string(),
            delta_day: outcome.gate_scores.as_ref().map(|gs| gs.delta_day),
            eval_run_id: outcome.eval_run_id.clone(),
            gate_reason,
        });
        // P2-W2: persist gate record to autooptimizer_gate_records. Best-effort —
        // a DB error must never abort the cycle.
        if let Some(gs) = &outcome.gate_scores {
            let verdict_str = outcome.verdict.as_str();
            let reason_str = match &outcome.verdict {
                GateVerdict::Fail { reason } => Some(reason.as_str()),
                GateVerdict::Pass => None,
            };
            if let Err(e) = persist_gate_record(
                pool,
                GateRecord {
                    bundle_hash: &outcome.child_hash.to_hex(),
                    parent_day_score: Some(gs.parent_day_score),
                    child_day_score: Some(gs.child_day_score),
                    parent_holdout_score: Some(gs.parent_holdout_score),
                    child_holdout_score: Some(gs.child_holdout_score),
                    gate_epsilon: Some(gs.gate_epsilon),
                    holdout_epsilon: Some(gs.holdout_epsilon),
                    delta_day: Some(gs.delta_day),
                    delta_holdout: Some(gs.delta_holdout),
                    drawdown_ratio: gs.drawdown_ratio,
                    verdict: &verdict_str,
                    reason: reason_str,
                    rationale: Some(outcome.diff.rationale.as_str()),
                    edge_over_random: gs.edge_over_random,
                    parent_edge: gs.parent_edge,
                    edge_delta: gs.edge_delta,
                    parent_n_trades: gs.parent_n_trades,
                    child_n_trades: gs.child_n_trades,
                    min_trade_retention_ratio: gs.min_trade_retention_ratio,
                    parent_realized_return_ratio: gs.parent_realized_return_ratio,
                    child_realized_return_ratio: gs.child_realized_return_ratio,
                    gate_min_realized_return_ratio: gs.gate_min_realized_return_ratio,
                },
            )
            .await
            {
                tracing::warn!(
                    cycle_id,
                    child_hash = %outcome.child_hash.to_hex(),
                    "failed to persist gate record (best-effort, ignoring): {e}"
                );
            }
        }
        // P3 write-back: record EVERY gated candidate's outcome (both Active and
        // Rejected) as an Observation in the mutations namespace, so a later
        // distillation pass can promote recurring lessons (e.g. "raising leverage
        // past Nx degraded holdout") into Patterns the experiment writer recalls
        // across runs. Best-effort and eval-temporal-safe; never fail the cycle.
        if let Some(mem) = memory {
            let status_label = match resolved_status {
                LineageStatus::Active => "active",
                LineageStatus::Quarantined => "suspect",
                LineageStatus::Rejected => "rejected",
            };
            let reason_str = match &outcome.verdict {
                GateVerdict::Fail { reason } => Some(reason.as_str()),
                GateVerdict::Pass => None,
            };
            let gate_context =
                outcome
                    .gate_scores
                    .as_ref()
                    .map(|gs| crate::autooptimizer::mutator::MutationGateContext {
                        objective_label: cycle_config.objective.label(),
                        delta_day: Some(gs.delta_day),
                        delta_holdout: Some(gs.delta_holdout),
                        drawdown_ratio: gs.drawdown_ratio,
                        parent_n_trades: gs.parent_n_trades,
                        child_n_trades: gs.child_n_trades,
                        min_trade_retention_ratio: gs.min_trade_retention_ratio,
                        parent_realized_return_ratio: gs.parent_realized_return_ratio,
                        child_realized_return_ratio: gs.child_realized_return_ratio,
                        min_realized_return_ratio: gs.gate_min_realized_return_ratio,
                        reason: reason_str,
                    });
            let obs = crate::autooptimizer::mutator::describe_mutation_outcome(
                &outcome.diff,
                outcome.delta_sharpe,
                status_label,
                gate_context,
            );
            if let Err(e) = mem
                .record_observation_in_namespace(
                    crate::autooptimizer::mutator::MUTATIONS_NS,
                    &obs,
                    cycle_id.to_string(),
                    "autooptimizer".to_string(),
                    0,
                    cycle_config.day_scenario.time_window.start,
                    cycle_config.day_scenario.time_window.end,
                )
                .await
            {
                tracing::warn!("mutator outcome write-back failed (best-effort, ignoring): {e}");
            }
        }
        // F32: remember this candidate so later mutations this cycle (and the
        // mutator's own retries) won't re-derive it.
        avoid.insert(outcome.child_hash);
        record_proposal(
            pool,
            &outcome.child_hash,
            &mutator.provider,
            &mutator.model,
            &cycle_config.prompt_version,
        )
        .await?;
        if let (Some(cands), Some(scores), Some(votes), Some(winner_idx)) = (
            tournament_candidates.take(),
            tournament_borda_scores.take(),
            tournament_votes.as_ref(),
            tournament_winner_index,
        ) {
            let cell_label = outcome.child_pool.as_ref().map(|pe| {
                let elite = elite_from_pool_evaluation(
                    outcome.child_hash,
                    cycle_config.root_bundle_hash,
                    pe,
                );
                format!(
                    "{}x{}",
                    elite.cell.trade_frequency.as_str(),
                    elite.cell.regime_profile.as_str()
                )
            });
            let gate_passed = matches!(outcome.verdict, GateVerdict::Pass);
            let gate_reason_opt = match &outcome.verdict {
                GateVerdict::Fail { reason } => Some(reason.clone()),
                GateVerdict::Pass => None,
            };
            let snap = crate::autooptimizer::dpo_factory::build_tournament_contrast_snapshot(
                cycle_id,
                &parent_node.bundle_hash,
                &outcome.child_hash,
                winner_idx,
                &cands,
                &scores,
                votes,
                cell_label,
                gate_passed,
                gate_reason_opt,
                outcome.gate_scores.as_ref().map(|gs| gs.delta_day),
                outcome.gate_scores.as_ref().map(|gs| gs.delta_holdout),
            );
            if let Err(e) =
                crate::autooptimizer::dpo_factory::persist_tournament_contrast(pool, &snap).await
            {
                tracing::warn!(
                    cycle_id,
                    child_hash = %outcome.child_hash.to_hex(),
                    "failed to persist tournament contrast snapshot (best-effort, ignoring): {e}"
                );
            }
        }
        match resolved_status {
            LineageStatus::Active => {
                if let (Some(ref mut archive), Some(ref pool_eval)) =
                    (map_elites_archive.as_mut(), outcome.child_pool.as_ref())
                {
                    let elite = elite_from_pool_evaluation(
                        outcome.child_hash,
                        cycle_config.root_bundle_hash,
                        pool_eval,
                    );
                    archive.try_insert(elite.clone());
                    if let Err(e) = upsert_archive_elite(pool, &elite).await {
                        tracing::warn!(
                            cycle_id,
                            child_hash = %outcome.child_hash.to_hex(),
                            "failed to upsert MAP-Elites archive elite (best-effort, ignoring): {e}"
                        );
                    }
                }
                record_outcome(pool, &outcome.child_hash, outcome.delta_sharpe).await?;
                // P2: pass the recorder + eval scenario start so judge recall is
                // temporally safe (Patterns trained inside the scenario can't leak).
                progress(CycleProgressEvent::PhaseStarted {
                    session_id: String::new(),
                    cycle_id: cycle_id.to_string(),
                    parent_hash: Some(ph_str.clone()),
                    phase: Phase::ReviewerRunning,
                    detail: "Reviewer evaluating active candidate".to_string(),
                });
                let reviewer_t0 = Instant::now();
                let mut findings = run_judge(
                    judge,
                    parent_strategy,
                    &outcome.child,
                    &outcome.diff,
                    "",
                    memory,
                    Some(cycle_config.day_scenario.time_window.start),
                )
                .await?;
                progress(CycleProgressEvent::PhaseFinished {
                    session_id: String::new(),
                    cycle_id: cycle_id.to_string(),
                    parent_hash: Some(ph_str.clone()),
                    phase: Phase::ReviewerRunning,
                    duration_ms: reviewer_t0.elapsed().as_millis() as u64,
                });
                // Phase 5a: emit JUDGE_MISMATCH findings when persona rankings
                // disagree with the numeric gate verdict.
                if let (Some(votes), Some(winner_index)) =
                    (tournament_votes.take(), tournament_winner_index.take())
                {
                    let _gate_active = true; // LineageStatus::Active block — only active candidates get here
                    for (persona, vote) in &votes {
                        let label = persona.label();
                        let judge_top = vote.ranking[0];
                        let persona_preferred_winner = judge_top == winner_index;
                        if !persona_preferred_winner {
                            findings.push(crate::autooptimizer::judge::Finding {
                                code: "JUDGE_MISMATCH".to_string(),
                                severity: crate::autooptimizer::judge::FindingSeverity::Warn,
                                summary: format!(
                                    "{label} persona ranked candidate index {judge_top} as #1 \
                                     but the numeric gate kept the winner \
                                     (Δsharpe={:.4})",
                                    outcome.delta_sharpe,
                                ),
                                detail: Some(format!(
                                    "persona={label} judge_top={judge_top} winner={winner_index} \
                                     delta_sharpe={:.4} min_improvement={:.4}",
                                    outcome.delta_sharpe, min_improvement,
                                )),
                            });
                        }
                    }
                }
                for f in &findings {
                    progress(CycleProgressEvent::JudgeFinding {
                        session_id: String::new(),
                        cycle_id: cycle_id.to_string(),
                        child_hash: outcome.child_hash.to_hex(),
                        severity: format!("{:?}", f.severity),
                        code: f.code.clone(),
                    });
                    // P2-W2: persist each finding to autooptimizer_findings.
                    let judge_model = format!("{}/{}", judge.provider, judge.model);
                    if let Err(e) =
                        persist_finding(pool, &outcome.child_hash.to_hex(), f, Some(judge_model.as_str()))
                            .await
                    {
                        tracing::warn!(
                            cycle_id,
                            child_hash = %outcome.child_hash.to_hex(),
                            "failed to persist judge finding (best-effort, ignoring): {e}"
                        );
                    }
                }
                // P2 write-back: record each real finding as an Observation in the
                // judge namespace so a later distillation pass can promote recurring
                // ones to Patterns. Best-effort — never fail the cycle on a memory
                // error; skip the synthetic parse-error finding.
                if let Some(mem) = memory {
                    for f in &findings {
                        if f.code == "parse_error" {
                            continue;
                        }
                        if let Err(e) = mem
                            .record_observation_in_namespace(
                                crate::autooptimizer::judge::JUDGE_MEMORY_NS,
                                &format!("[{}] {}", f.code, f.summary),
                                cycle_id.to_string(),
                                "autooptimizer".to_string(),
                                0,
                                cycle_config.day_scenario.time_window.start,
                                cycle_config.day_scenario.time_window.end,
                            )
                            .await
                        {
                            tracing::warn!("judge finding write-back failed (best-effort, ignoring): {e}");
                        }
                    }
                }
                if let Some(pattern_id) =
                    handle_cycle_dspy(config, dspy_ctx, &findings, cycle_id, base_instruction.as_deref())
                        .await?
                {
                    // DSPy flywheel compiled findings into a prompt pattern this cycle.
                    progress(CycleProgressEvent::FlywheelCompiled {
                        session_id: String::new(),
                        cycle_id: cycle_id.to_string(),
                        optimization_run_id: cycle_id.to_string(),
                        pattern_id,
                    });
                }
                // Active (winning) candidates must NEVER be recorded into anti-patterns.
                active.push(node);
            }
            LineageStatus::Quarantined => {
                suspect.push(node);
            }
            LineageStatus::Rejected => {
                if let GateVerdict::Fail { ref reason } = outcome.verdict {
                    let _ = crate::autooptimizer::anti_pattern::record_finding_for_strategy(
                        pool,
                        &parent_strategy.manifest.id,
                        "GATE_REJECT",
                        reason,
                    )
                    .await;
                }
                rejected.push(node);
            }
        }
    }
    Ok((active, suspect, rejected, no_candidate_count, errored_count))
}

async fn gate_and_classify<F>(
    parent_strategy: &Strategy,
    diff: MutationDiff,
    cycle_config: &CycleConfig,
    paper_tester: &dyn PaperTestRunner,
    baseline_direction: TradeDirection,
    baseline_cache: &BaselineCache,
    parent_day: &MetricsSummary,
    parent_untouched: &MetricsSummary,
    min_improvement: f64,
    holdout_min_improvement: f64,
    min_trade_retention_ratio: f64,
    min_realized_return_ratio: f64,
    parent_regime_metrics: &HashMap<String, (MetricsSummary, MetricsSummary)>,
    sampled_day: &Scenario,
    sampled_baseline: &Scenario,
    pool_comparison: Option<&PoolComparison>,
    improves_archive_cell: Option<bool>,
    simplicity: Option<SimplicityStats>,
    low_trade_rescue: bool,
    progress: &F,
    cycle_id: &str,
    parent_hash_str: &str,
) -> Result<MutationOutcome>
where
    F: Fn(CycleProgressEvent),
{
    let mut diff = diff;
    crate::autooptimizer::inversion::normalize_prose_baseline(&mut diff, parent_strategy);
    crate::autooptimizer::inversion::normalize_filter_baseline(&mut diff, parent_strategy);
    crate::autooptimizer::inversion::normalize_param_baseline(&mut diff, parent_strategy);

    let child = diff.apply_to(parent_strategy);
    let child_hash = ContentHash::of_json(&serde_json::to_value(&child)?);

    if !cycle_config.regime_set.is_empty() {
        let mut regime_inputs: Vec<RegimeEvalInput> = Vec::with_capacity(cycle_config.regime_set.len());
        for rw in &cycle_config.regime_set {
            let (regime_day_scen, regime_baseline_scen) = build_regime_scenario_pair(cycle_config, rw)?;
            progress(CycleProgressEvent::PhaseStarted {
                session_id: String::new(),
                cycle_id: cycle_id.to_string(),
                parent_hash: Some(parent_hash_str.to_string()),
                phase: Phase::EvalDayWindow,
                detail: format!("Day-window backtest for regime '{}'", rw.label),
            });
            let t0 = Instant::now();
            let child_day_r = paper_tester.run(&child, &regime_day_scen).await?;
            progress(CycleProgressEvent::PhaseFinished {
                session_id: String::new(),
                cycle_id: cycle_id.to_string(),
                parent_hash: Some(parent_hash_str.to_string()),
                phase: Phase::EvalDayWindow,
                duration_ms: t0.elapsed().as_millis() as u64,
            });
            // EvalUntouchedWindow phase for each regime.
            progress(CycleProgressEvent::PhaseStarted {
                session_id: String::new(),
                cycle_id: cycle_id.to_string(),
                parent_hash: Some(parent_hash_str.to_string()),
                phase: Phase::EvalUntouchedWindow,
                detail: format!("Untouched-window backtest for regime '{}'", rw.label),
            });
            let t0 = Instant::now();
            let child_untouched_r = paper_tester.run(&child, &regime_baseline_scen).await?;
            progress(CycleProgressEvent::PhaseFinished {
                session_id: String::new(),
                cycle_id: cycle_id.to_string(),
                parent_hash: Some(parent_hash_str.to_string()),
                phase: Phase::EvalUntouchedWindow,
                duration_ms: t0.elapsed().as_millis() as u64,
            });
            let (parent_day_r, parent_untouched_r) = parent_regime_metrics
                .get(&rw.label)
                .map(|(d, u)| (d.clone(), u.clone()))
                .ok_or_else(|| anyhow::anyhow!("missing parent regime metrics for label '{}'", rw.label))?;
            regime_inputs.push(RegimeEvalInput {
                label: rw.label.clone(),
                side: rw.side.clone(),
                child_day: child_day_r,
                child_untouched: child_untouched_r,
                parent_day: parent_day_r,
                parent_untouched: parent_untouched_r,
            });
        }

        let (regime_status, regime_rows) = classify_from_regime_outcomes(
            &regime_inputs,
            min_improvement,
            holdout_min_improvement,
            cycle_config.objective,
            min_trade_retention_ratio,
            min_realized_return_ratio,
        );

        // For regime path: use the first regime's day metrics as the primary
        // child_day/child_untouched for the node-metrics side table (so the
        // existing `lineage_node_metrics` row is populated consistently).
        // Fall back to running the main day/baseline scenarios if the regime set
        // happens to be configured without any entries (shouldn't happen here).
        let (child_day, child_untouched) = if let Some(first) = regime_inputs.first() {
            (first.child_day.clone(), first.child_untouched.clone())
        } else {
            (
                paper_tester.run(&child, &cycle_config.day_scenario).await?,
                paper_tester.run(&child, &cycle_config.baseline_scenario).await?,
            )
        };

        // Aggregate delta_sharpe as mean of per-regime deltas.
        // (When regime_set is non-empty, regime_rows is always non-empty;
        // the fallback branch is unreachable but retained for completeness.)
        let delta_sharpe = if !regime_rows.is_empty() {
            regime_rows.iter().map(|r| r.delta_sharpe).sum::<f64>() / regime_rows.len() as f64
        } else {
            // Fallback: unreachable when regime_set is non-empty and validation passes.
            child_day.sharpe - parent_day.sharpe
        };

        let (regime_status, verdict) = match regime_status {
            LineageStatus::Active => (LineageStatus::Active, GateVerdict::Pass),
            LineageStatus::Quarantined => (
                LineageStatus::Quarantined,
                GateVerdict::Fail {
                    reason: "regime-matrix: passes some but not bull+bear".to_string(),
                },
            ),
            LineageStatus::Rejected => (
                LineageStatus::Rejected,
                GateVerdict::Fail {
                    reason: "regime-matrix: fails all regimes".to_string(),
                },
            ),
        };

        return Ok(MutationOutcome {
            child,
            diff,
            child_hash,
            verdict,
            status: regime_status,
            delta_sharpe,
            child_day,
            child_pool: None,
            child_untouched,
            regime_rows,
            gate_scores: None,
            // Regime-matrix path runs several evals across windows — no single
            // definitive eval run to nest under the experiment (WS-11b).
            eval_run_id: None,
            data_window_json: serde_json::to_string(&cycle_config.regime_set).ok(),
        });
    }

    // ── Legacy / single-pair / scenario_pool path ────────────────────────────
    // B19: evaluate the child on the caller-selected `sampled_day` /
    // `sampled_baseline` pair (the single cycle pair on the legacy path; the
    // round-robin-sampled pair on the scenario_pool path). The `parent_day` /
    // `parent_untouched` metrics passed in were computed on this SAME pair, so
    // parent and child remain directly comparable in the gate.
    progress(CycleProgressEvent::PhaseStarted {
        session_id: String::new(),
        cycle_id: cycle_id.to_string(),
        parent_hash: Some(parent_hash_str.to_string()),
        phase: Phase::EvalDayWindow,
        detail: "Day-window backtest".to_string(),
    });
    let t0 = Instant::now();
    // WS-11b: the candidate's PRIMARY day-window eval. Use `run_with_run_id` so
    // the persisted eval `Run.id` flows onto `MutationGated` for the frontend
    // experiment → eval-run nesting. `None` when the runner doesn't surface a
    // run id (test stubs) — the experiment row then renders without the node.
    let (child_day, eval_run_id) = paper_tester.run_with_run_id(&child, sampled_day).await?;
    progress(CycleProgressEvent::PhaseFinished {
        session_id: String::new(),
        cycle_id: cycle_id.to_string(),
        parent_hash: Some(parent_hash_str.to_string()),
        phase: Phase::EvalDayWindow,
        duration_ms: t0.elapsed().as_millis() as u64,
    });

    progress(CycleProgressEvent::PhaseStarted {
        session_id: String::new(),
        cycle_id: cycle_id.to_string(),
        parent_hash: Some(parent_hash_str.to_string()),
        phase: Phase::EvalUntouchedWindow,
        detail: "Untouched-window backtest".to_string(),
    });
    let t0 = Instant::now();
    let child_untouched = paper_tester.run(&child, sampled_baseline).await?;
    progress(CycleProgressEvent::PhaseFinished {
        session_id: String::new(),
        cycle_id: cycle_id.to_string(),
        parent_hash: Some(parent_hash_str.to_string()),
        phase: Phase::EvalUntouchedWindow,
        duration_ms: t0.elapsed().as_millis() as u64,
    });
    // Pool path: the parent day/holdout metrics are intentionally zeroed (the
    // full scenario pool replaces the single pair), so the legacy parent-relative
    // gate_check would compare against a fictitious zero-drawdown parent and
    // reject everything. Pool acceptance = net-return guard + pool consistency
    // (+ simplicity rescue + inversion check below); legacy gate otherwise.
    let legacy_gate_input = if pool_comparison.is_none() {
        Some(GateInput {
            parent_day_metrics: parent_day.clone(),
            child_day_metrics: child_day.clone(),
            parent_untouched_metrics: parent_untouched.clone(),
            child_untouched_metrics: child_untouched.clone(),
            min_improvement,
            holdout_min_improvement,
            objective: cycle_config.objective,
            parent_n_trades: parent_day.n_trades,
            child_n_trades: child_day.n_trades,
            min_trade_retention_ratio,
            min_realized_return_ratio,
            low_trade_rescue,
        })
    } else {
        None
    };
    let mut raw_verdict = match &legacy_gate_input {
        None => GateVerdict::Pass,
        Some(input) => evaluate(input),
    };
    let mut honesty_failed = false;
    let mut safety_failed = legacy_gate_input
        .as_ref()
        .is_some_and(has_safety_failure)
        || low_trade_rescue;
    if let Some(comparison) = pool_comparison {
        if low_trade_rescue {
            let parent_total_trades: usize = comparison.parent.outcomes.iter().map(|o| o.n_trades).sum();
            let child_total_trades: usize = comparison.child.outcomes.iter().map(|o| o.n_trades).sum();
            let dd_worst = child_day
                .max_drawdown_pct
                .abs()
                .max(child_untouched.max_drawdown_pct.abs());
            if child_total_trades <= parent_total_trades || child_total_trades < 2 {
                honesty_failed = true;
                raw_verdict = GateVerdict::Fail {
                    reason: format!(
                        "low-trade rescue (pool): child executed {child_total_trades} trades vs parent {parent_total_trades}"
                    ),
                };
            } else if !dd_worst.is_finite() || dd_worst > 15.0 {
                safety_failed = true;
                raw_verdict = GateVerdict::Fail {
                    reason: format!(
                        "low-trade rescue (pool): drawdown {dd_worst:.2}% exceeds 15% safety ceiling"
                    ),
                };
            }
        } else if let Some(improves_cell) = improves_archive_cell {
            if let Some(reason) = check_map_elites_pool_gate(
                comparison,
                improves_cell,
                cycle_config.noise_floor_min_delta,
            ) {
                honesty_failed = true;
                raw_verdict = GateVerdict::Fail { reason };
            }
        } else if let Some(reason) = check_net_return(&child_day, sampled_day.capital.initial) {
            honesty_failed = true;
            raw_verdict = GateVerdict::Fail {
                reason: reason.to_string(),
            };
        } else if let Some(reason) = check_pool_consistency(
            comparison,
            cycle_config.min_pool_win_fraction,
            cycle_config.noise_floor_min_delta,
        ) {
            honesty_failed = true;
            raw_verdict = GateVerdict::Fail { reason };
        }
    }
    if let Some(stats) = simplicity.as_ref() {
        if stats.removed > stats.added {
            let (day_delta, holdout_delta) = if let Some(comparison) = pool_comparison {
                let mean_delta = if comparison.child.outcomes.is_empty() {
                    0.0
                } else {
                    comparison
                        .child
                        .outcomes
                        .iter()
                        .filter_map(|child| {
                            comparison
                                .parent
                                .outcomes
                                .iter()
                                .find(|parent| parent.scenario_id == child.scenario_id)
                                .map(|parent| child.net_return_pct - parent.net_return_pct)
                        })
                        .sum::<f64>()
                        / comparison.child.outcomes.len() as f64
                };
                (mean_delta, 0.0)
            } else {
                (
                    cycle_config.objective.oriented_value(&child_day)
                        - cycle_config.objective.oriented_value(parent_day),
                    cycle_config.objective.oriented_value(&child_untouched)
                        - cycle_config.objective.oriented_value(parent_untouched),
                )
            };
            // Simplicity rescue (Karpathy criterion): a strict deletion that is
            // not worse within tolerance rescues an objective miss ONLY — never
            // overriding safety guards (trade floor, drawdown, non-finite) or
            // pool/net-return honesty guards.
            if !honesty_failed
                && !safety_failed
                && !matches!(raw_verdict, GateVerdict::Pass)
                && check_simplicity_equal_or_simpler(
                    stats,
                    day_delta,
                    holdout_delta,
                    cycle_config.simplicity_equal_tolerance,
                )
            {
                raw_verdict = GateVerdict::Pass;
            }
        }
    }
    let delta_sharpe = child_day.sharpe - parent_day.sharpe;

    let (verdict, status) = if matches!(raw_verdict, GateVerdict::Pass) {
        (GateVerdict::Pass, LineageStatus::Active)
    } else {
        (raw_verdict, LineageStatus::Rejected)
    };

    // Capture numeric gate scores for persistence to autooptimizer_gate_records.
    let obj = cycle_config.objective;
    let parent_day_score = obj.oriented_value(parent_day);
    let child_day_score = obj.oriented_value(&child_day);
    let parent_holdout_score = obj.oriented_value(parent_untouched);
    let child_holdout_score = obj.oriented_value(&child_untouched);
    let drawdown_ratio = {
        let parent_worst = parent_day
            .max_drawdown_pct
            .abs()
            .max(parent_untouched.max_drawdown_pct.abs());
        let child_worst = child_day
            .max_drawdown_pct
            .abs()
            .max(child_untouched.max_drawdown_pct.abs());
        if parent_worst > 0.0 {
            Some(child_worst / parent_worst)
        } else {
            None
        }
    };
    // Random-baseline edge metrics (informational; never gating). Memoized per
    // (training window, direction) so the extra backtest runs at most once per
    // distinct training window. Uses the parent's structure (risk sizing, filters)
    // with random, direction-restricted decisions. B19: keyed on the SAMPLED day
    // scenario so the child's edge is measured against a baseline on the same
    // window it was scored on (the cache key already keys on scenario id, so
    // distinct pool pairs get distinct baselines).
    let baseline_score = random_baseline_score(
        paper_tester,
        parent_strategy,
        sampled_day,
        baseline_direction,
        obj,
        baseline_cache,
    )
    .await;
    let (edge_over_random, parent_edge, edge_delta) = if baseline_score.is_finite() {
        let eor = child_day_score - baseline_score;
        let pe = parent_day_score - baseline_score;
        (Some(eor), Some(pe), Some(eor - pe))
    } else {
        (None, None, None)
    };
    let parent_realized_return_ratio = if parent_day.total_return_pct > 0.0 {
        Some(parent_day.realized_pnl_pct / parent_day.total_return_pct)
    } else {
        None
    };
    let child_realized_return_ratio = if child_day.total_return_pct > 0.0 {
        Some(child_day.realized_pnl_pct / child_day.total_return_pct)
    } else {
        None
    };
    let gate_scores = Some(GateScores {
        parent_day_score,
        child_day_score,
        parent_holdout_score,
        child_holdout_score,
        gate_epsilon: min_improvement,
        holdout_epsilon: holdout_min_improvement,
        delta_day: child_day_score - parent_day_score,
        delta_holdout: child_holdout_score - parent_holdout_score,
        drawdown_ratio,
        edge_over_random,
        parent_edge,
        edge_delta,
        parent_n_trades: Some(parent_day.n_trades),
        child_n_trades: Some(child_day.n_trades),
        min_trade_retention_ratio: Some(min_trade_retention_ratio),
        parent_realized_return_ratio,
        child_realized_return_ratio,
        gate_min_realized_return_ratio: Some(min_realized_return_ratio),
    });

    Ok(MutationOutcome {
        child,
        diff,
        child_hash,
        verdict,
        status,
        delta_sharpe,
        child_day,
        child_untouched,
        child_pool: pool_comparison.map(|comparison| comparison.child.clone()),
        regime_rows: vec![],
        gate_scores,
        eval_run_id,
        data_window_json: scenario_window_json(sampled_day, sampled_baseline),
    })
}
/// Serialize the exact day and holdout scenarios used for a candidate.
fn scenario_window_json(day: &Scenario, baseline: &Scenario) -> Option<String> {
    serde_json::to_string(&serde_json::json!({
        "day": {
            "id": &day.id,
            "start": day.time_window.start.to_rfc3339(),
            "end": day.time_window.end.to_rfc3339(),
        },
        "baseline": {
            "id": &baseline.id,
            "start": baseline.time_window.start.to_rfc3339(),
            "end": baseline.time_window.end.to_rfc3339(),
        },
    }))
    .ok()
}

fn build_regime_scenario_pair(cycle_config: &CycleConfig, rw: &RegimeWindow) -> Result<(Scenario, Scenario)> {
    use crate::eval::scenario::{BarCachePolicy, RefreshPolicy, TimeWindow};
    use chrono::{NaiveDate, TimeZone, Utc};

    let parse_date = |s: &str| -> Result<chrono::DateTime<Utc>> {
        let nd: NaiveDate = s
            .parse()
            .map_err(|e| anyhow::anyhow!("parse date '{}': {}", s, e))?;
        let midnight = nd
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| anyhow::anyhow!("could not construct midnight for date '{}'", s))?;
        Ok(Utc.from_utc_datetime(&midnight))
    };

    let day_start = parse_date(&rw.day.start)?;
    let day_end = parse_date(&rw.day.end)?;
    if day_start >= day_end {
        anyhow::bail!("regime '{}' day window is empty or inverted", rw.label);
    }

    let base_start = parse_date(&rw.baseline.start)?;
    let base_end = parse_date(&rw.baseline.end)?;
    if base_start >= base_end {
        anyhow::bail!("regime '{}' baseline window is empty or inverted", rw.label);
    }

    // Day scenario: clone the cycle's base day_scenario, patch window + cache key.
    let mut day_scen = cycle_config.day_scenario.clone();
    day_scen.id = Ulid::new().to_string();
    day_scen.time_window = TimeWindow {
        start: day_start,
        end: day_end,
    };
    day_scen.bar_cache_policy = BarCachePolicy {
        cache_key: format!(
            "regime-{}-day-{}-{}",
            rw.label,
            rw.day.start.replace('-', ""),
            rw.day.end.replace('-', ""),
        ),
        refresh_policy: RefreshPolicy::NeverRefresh,
        data_fetched_at: None,
    };

    // Baseline scenario: clone the day scenario above, patch window + cache key.
    let mut base_scen = day_scen.clone();
    base_scen.id = Ulid::new().to_string();
    base_scen.time_window = TimeWindow {
        start: base_start,
        end: base_end,
    };
    base_scen.bar_cache_policy = BarCachePolicy {
        cache_key: format!(
            "regime-{}-base-{}-{}",
            rw.label,
            rw.baseline.start.replace('-', ""),
            rw.baseline.end.replace('-', ""),
        ),
        refresh_policy: RefreshPolicy::NeverRefresh,
        data_fetched_at: None,
    };

    Ok((day_scen, base_scen))
}

/// Returns `true` when the new outcome status is Rejected or Quarantined —
/// i.e. a worse outcome that must not overwrite an existing Active node in the
/// `INSERT OR REPLACE`-keyed `lineage_nodes` table.
fn should_preserve_active_collision(new_status: &LineageStatus) -> bool {
    matches!(new_status, LineageStatus::Rejected | LineageStatus::Quarantined)
}

/// Build and atomically persist a lineage node together with its per-regime
/// audit rows (if any). Returns the node actually written and its resolved
/// status.
async fn build_and_insert_node(
    pool: &SqlitePool,
    strategy_blob_store: &BlobStore,
    outcome: &MutationOutcome,
    parent_node: &LineageNode,
    cycle_id: &str,
    objective: Objective,
    seed: u64,
) -> Result<(LineageNode, LineageStatus)> {
    let store = LineageStore::new(pool.clone());
    // F33: record this cycle's evaluation edge to the candidate up-front (before
    // the F12 active-node guard below can early-return), so a cycle that
    // re-derives an existing candidate still attributes it to itself in the
    // run-detail surface — even though the content-addressed `lineage_nodes` row
    // belongs to whichever cycle wrote it first.
    if let Err(e) = crate::autooptimizer::lineage::record_cycle_node_eval(
        pool,
        cycle_id,
        &outcome.child_hash.to_hex(),
        &Utc::now().to_rfc3339(),
    )
    .await
    {
        tracing::warn!(cycle_id, error = %e, "failed to record cycle_node_evaluations edge");
    }
    // F12: `lineage_nodes` uses `INSERT OR REPLACE` keyed on `bundle_hash`. If a
    // non-active candidate (Rejected *or* Quarantined) hashes to an already-*active*
    // node (a re-derivation of a known-good strategy), replacing it would downgrade
    // the active node and poison future re-runs/parent selection. Keep the active
    // node and return it untouched rather than overwriting it with a worse outcome.
    // Return the *Active* status so downstream SSE/buckets reflect what the DB holds.
    if should_preserve_active_collision(&outcome.status) {
        if let Some(existing) = store.get(&outcome.child_hash).await? {
            if existing.status == LineageStatus::Active {
                tracing::debug!(
                    cycle_id,
                    child_hash = %outcome.child_hash.to_hex(),
                    new_status = ?outcome.status,
                    "candidate collides with an existing active node — keeping the active node",
                );
                let resolved_status = existing.status.clone();
                return Ok((existing, resolved_status));
            }
        }
    }
    let node = LineageNode {
        bundle_hash: outcome.child_hash,
        parent_hash: Some(parent_node.bundle_hash),
        gate_verdict: outcome.verdict.clone(),
        status: outcome.status.clone(),
        cycle_id: Some(cycle_id.to_string()),
        created_at: Utc::now(),
        diversity_score: None,
        mutation_diff_json: serde_json::to_string(&outcome.diff).ok(),
        seed: i64::try_from(seed).ok(),
        data_window_json: outcome.data_window_json.clone(),
        objective: Some(objective.label().to_string()),
    };

    // Fix 1: wrap node insert + regime rows in a single transaction so a
    // failure in regime-results insert cannot leave a node without its audit rows.
    if !outcome.regime_rows.is_empty() {
        let created_at = Utc::now().to_rfc3339();
        let mut tx = pool.begin().await.context("begin node+regime tx")?;
        sqlx::query(
            "INSERT OR REPLACE INTO lineage_nodes \
             (bundle_hash, parent_hash, gate_verdict, status, cycle_id, created_at, \
              mutation_diff_json, seed, data_window_json, objective) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(node.bundle_hash.to_hex())
        .bind(node.parent_hash.as_ref().map(|h| h.to_hex()))
        .bind(node.gate_verdict.as_str())
        .bind(node.status.as_str())
        .bind(&node.cycle_id)
        .bind(node.created_at.to_rfc3339())
        .bind(&node.mutation_diff_json)
        .bind(node.seed)
        .bind(&node.data_window_json)
        .bind(&node.objective)
        .execute(&mut *tx)
        .await
        .context("insert lineage_node (tx)")?;
        insert_regime_results(
            &mut tx,
            &outcome.child_hash.to_hex(),
            &outcome.regime_rows,
            &created_at,
        )
        .await
        .with_context(|| {
            format!(
                "failed to persist regime results for {}",
                outcome.child_hash.to_hex()
            )
        })?;
        tx.commit().await.context("commit node+regime tx")?;
    } else {
        store.insert(&node).await?;
    }

    // F13: persist the candidate strategy blob so `GET /api/autooptimizer/blob/
    // :hash` resolves the child (the cycle previously wrote only the parent
    // root), enabling "candidate diff via blob" — parent vs child — in the
    // run-detail surface.
    if let Ok(child_json) = serde_json::to_value(&outcome.child) {
        if let Err(e) = strategy_blob_store.put_json(&child_json).await {
            tracing::warn!(child_hash = %outcome.child_hash.to_hex(), "failed to persist candidate blob: {e}");
        }
    }

    // F13: persist per-candidate backtest metrics for the run-detail surface.
    persist_node_metrics(
        pool,
        &outcome.child_hash,
        &outcome.child_day,
        &outcome.child_untouched,
    )
    .await;

    let resolved_status = node.status.clone();
    Ok((node, resolved_status))
}

/// F13: store the candidate's day + held-out `MetricsSummary` in the
/// `lineage_node_metrics` side table. Best-effort — auxiliary detail must never
/// abort the cycle (e.g. a pre-F13 DB that hasn't run `ensure_lineage_schema`);
/// production provisions the table on `ApiContext::open` / CLI db-open.
async fn persist_node_metrics(
    pool: &SqlitePool,
    child_hash: &ContentHash,
    day: &MetricsSummary,
    untouched: &MetricsSummary,
) {
    let day_json = serde_json::to_string(day).unwrap_or_else(|_| "null".to_string());
    let untouched_json = serde_json::to_string(untouched).unwrap_or_else(|_| "null".to_string());
    if let Err(e) = sqlx::query(
        "INSERT OR REPLACE INTO lineage_node_metrics \
         (bundle_hash, metrics_day_json, metrics_untouched_json) VALUES (?, ?, ?)",
    )
    .bind(child_hash.to_hex())
    .bind(day_json)
    .bind(untouched_json)
    .execute(pool)
    .await
    {
        tracing::warn!(child_hash = %child_hash.to_hex(), "failed to persist candidate metrics: {e}");
    }
}

/// F13: persist the per-cycle honesty-check (canary) outcome. Best-effort for
/// the same reason as [`persist_node_metrics`].
async fn persist_honesty_check(pool: &SqlitePool, cycle_id: &str, check: &HonestyCheckResult) {
    if let Err(e) = sqlx::query(
        "INSERT OR REPLACE INTO cycle_honesty_checks \
         (cycle_id, passed, sabotage_variant, message, gate_verdict, parent_hash, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(cycle_id)
    .bind(check.passed_check as i64)
    .bind(&check.sabotage_variant)
    .bind(&check.message)
    .bind(check.gate_verdict.as_str())
    .bind(check.parent_hash.to_hex())
    .bind(Utc::now().to_rfc3339())
    .execute(pool)
    .await
    {
        tracing::warn!(cycle_id, "failed to persist honesty check: {e}");
    }
}
/// F35: a gate window where the parent executes fewer than
/// `min_window_trades` fill legs cannot produce a meaningful objective
/// delta: Sharpe is scale-invariant, so param/prose/filter mutations
/// mathematically cannot move a 1-trade outcome — every candidate deltas
/// exactly 0.0. Aborting up front (right after the parent baseline
/// backtest, before any mutation spend) turns a silently wasted cycle
/// into a clear operator error. `min_window_trades == 0` disables.
pub fn ensure_window_trade_floor(
    label: &str,
    n_trades: u32,
    min_window_trades: u32,
) -> Result<()> {
    if min_window_trades == 0 || n_trades >= min_window_trades {
        return Ok(());
    }
    bail!(
        "gate window '{label}' produced only {n_trades} trade(s) for the parent strategy \
         (required minimum {min_window_trades}). The gate objective cannot move on a window \
         this thin. Widen the window or relax entry filters."
    );
}

// ── Phase 2: regime-matrix pure helper ───────────────────────────────────────

/// Inputs to the per-regime evaluation aggregation.
///
/// All fields are the already-computed metric snapshots for one regime window;
/// the helper never performs I/O.
pub struct RegimeEvalInput {
    pub label: String,
    pub side: RegimeSide,
    pub child_day: MetricsSummary,
    pub child_untouched: MetricsSummary,
    pub parent_day: MetricsSummary,
    pub parent_untouched: MetricsSummary,
}

/// Pure, side-effect-free aggregation of per-regime gate results.
///
/// For each input it calls `gate::evaluate` with `min_improvement`, computes
/// `delta_sharpe`, builds a [`RegimeResultRow`], then hands the
/// `(RegimeSide, GateVerdict)` pairs to [`aggregate_regime_verdicts`] to
/// derive the overall [`LineageStatus`].
///
/// Returns `(status, rows)`.  The caller runs the backtests to supply the
/// `RegimeEvalInput`s; this function is deterministic given those inputs.
pub fn classify_from_regime_outcomes(
    regimes: &[RegimeEvalInput],
    min_improvement: f64,
    holdout_min_improvement: f64,
    objective: Objective,
    min_trade_retention_ratio: f64,
    min_realized_return_ratio: f64,
) -> (LineageStatus, Vec<RegimeResultRow>) {
    let mut side_verdict_pairs: Vec<(RegimeSide, GateVerdict)> = Vec::with_capacity(regimes.len());
    let mut rows: Vec<RegimeResultRow> = Vec::with_capacity(regimes.len());

    for r in regimes {
        let verdict = evaluate(&GateInput {
            parent_day_metrics: r.parent_day.clone(),
            child_day_metrics: r.child_day.clone(),
            parent_untouched_metrics: r.parent_untouched.clone(),
            child_untouched_metrics: r.child_untouched.clone(),
            min_improvement,
            holdout_min_improvement,
            objective,
            parent_n_trades: r.parent_day.n_trades,
            child_n_trades: r.child_day.n_trades,
            min_trade_retention_ratio,
            min_realized_return_ratio,
            low_trade_rescue: false,
        });
        let delta_sharpe = r.child_day.sharpe - r.parent_day.sharpe;
        rows.push(RegimeResultRow {
            regime_label: r.label.clone(),
            side: r.side.clone(),
            metrics_day: r.child_day.clone(),
            metrics_untouched: r.child_untouched.clone(),
            delta_sharpe,
            verdict: verdict.as_str(),
        });
        side_verdict_pairs.push((r.side.clone(), verdict));
    }

    let status = aggregate_regime_verdicts(&side_verdict_pairs);
    (status, rows)
}

/// Resolve which agent slot to use for a given agent ref's role.
///
/// Priority: 1) slot name matching `agent_ref.canonical_role()`,
/// 2) slot name matching `"main"` (modern convention),
/// 3) first slot available.
///
/// Returns `None` when the agent has no slots at all.
fn resolve_slot_for_role<'a>(
    slots: &'a [crate::agents::AgentSlot],
    agent_ref: &crate::strategies::AgentRef,
) -> Option<&'a crate::agents::AgentSlot> {
    if slots.is_empty() {
        return None;
    }
    let role = agent_ref.canonical_role();
    // Prefer a slot whose name matches the canonical role (e.g. "trader").
    if let Some(slot) = slots.iter().find(|s| s.name.to_ascii_lowercase() == role) {
        return Some(slot);
    }
    // Fall back to a slot literally named "main" (modern convention).
    if let Some(slot) = slots.iter().find(|s| s.name == "main") {
        return Some(slot);
    }
    // Last resort: the first slot.
    slots.first()
}
#[cfg(test)]
mod trade_floor_tests {
    use super::ensure_window_trade_floor;

    #[test]
    fn floor_bails_on_thin_window() {
        let err = ensure_window_trade_floor("day", 1, 10).unwrap_err();
        assert!(
            err.to_string().contains("only 1 trade(s)"),
            "error must name the trade count: {err}"
        );
        assert!(err.to_string().contains("'day'"), "error must name the window: {err}");
    }

    #[test]
    fn floor_passes_sufficient_and_equal_counts() {
        ensure_window_trade_floor("day", 25, 10).unwrap();
        ensure_window_trade_floor("day", 10, 10).unwrap();
    }

    #[test]
    fn floor_zero_disables_check() {
        ensure_window_trade_floor("day", 0, 0).unwrap();
        ensure_window_trade_floor("day", 1, 0).unwrap();
    }
}

 #[cfg(test)]
mod tests {
    use super::*;
    use crate::autooptimizer::gate::GateVerdict;

    fn active_node() -> LineageNode {
        LineageNode {
            bundle_hash: ContentHash::of_bytes(b"candidate"),
            parent_hash: None,
            gate_verdict: GateVerdict::Pass,
            status: LineageStatus::Active,
            cycle_id: Some("c".into()),
            created_at: Utc::now(),
            diversity_score: None,
            mutation_diff_json: None,
            seed: None,
            data_window_json: None,
            objective: None,
        }
    }

    fn filter_strategy() -> Strategy {
        let v = serde_json::json!({
            "manifest": {
                "id": "01HZTEST00000000000000000F",
                "display_name": "Filter Test Strategy",
                "plain_summary": "Strategy with a filter for mutation tests.",
                "creator": "@test",
                "template": "custom",
                "regime_fit": [],
                "asset_universe": ["BTC/USD"],
                "decision_cadence_minutes": 60,
                "required_tools": ["rsi"],
                "risk_preset_or_config": "balanced"
            },
            "agents": [{"agent_id": "01HZAGENT0000000000000000F", "role": "trader"}],
            "risk": {
                "risk_pct_per_trade": 0.01,
                "max_concurrent_positions": 1,
                "max_leverage": 1.0,
                "stop_loss_atr_multiple": 2.0,
                "daily_loss_kill_pct": 0.05
            },
            "activation_mode": "filter_gated",
            "filter": {
                "id": "01HZFILTER000000000000000A",
                "strategy_id": "01HZTEST00000000000000000F",
                "display_name": "ADX Filter",
                "asset_scope": ["BTC/USD"],
                "timeframe": "1h",
                "conditions": {
                    "all": [
                        { "lhs": "adx_14", "op": ">", "rhs": 25.0 }
                    ]
                },
                "cooldown_bars": 3
            }
        });
        serde_json::from_value(v).expect("filter strategy fixture must deserialize")
    }

    fn metrics_with_trades(n_trades: u32, sharpe: f64) -> MetricsSummary {
        MetricsSummary {
            sharpe,
            total_return_pct: 0.0,
            max_drawdown_pct: 0.0,
            win_rate: 0.0,
            n_trades,
            n_decisions: 0,
            inference_cost_quote_total: None,
            net_return_pct: None,
            baselines: None,
            ..Default::default()
        }
    }

    #[test]
    fn low_trade_parent_context_warns_and_preserves_one_experiment_contract() {
        let strategy = filter_strategy();
        let config = AutoOptimizerConfig::default();
        let context = low_trade_parent_context(
            &metrics_with_trades(2, -1.136),
            &metrics_with_trades(3, -3.926),
            &strategy,
            &config,
            Objective::Sharpe,
        )
        .expect("two fill legs should trigger context");

        assert!(context.contains("Parent day-window fill legs: 2"), "{context}");
        assert!(context.contains("below the 10-leg floor"), "{context}");
        assert!(context.contains("filter-loosening variant"), "{context}");
        assert!(context.contains("Return exactly ONE experiment"), "{context}");
        assert!(
            !context.contains("propose 3-4"),
            "context must not ask the one-experiment writer for multiple variants: {context}"
        );
    }

    #[test]
    fn low_trade_parent_context_is_absent_when_parent_has_enough_fills() {
        let strategy = filter_strategy();
        let config = AutoOptimizerConfig::default();
        let context = low_trade_parent_context(
            &metrics_with_trades(10, 0.25),
            &metrics_with_trades(10, 0.20),
            &strategy,
            &config,
            Objective::Sharpe,
        );
        assert!(context.is_none());
    }

    #[test]
    fn combine_writer_advisory_context_keeps_memory_gate_and_low_trade_sections() {
        let combined = combine_writer_advisory_context(
            Some("param risk.max_leverage 1.0→3.0 ⇒ ΔSharpe -0.30 (rejected)"),
            Some("Gate target contract for this writer slot\n- Objective: sharpe"),
            Some("Current parent sample-size warning:\n- Parent day-window fill legs: 2"),
        )
        .expect("non-empty sections combine");

        assert!(
            combined.contains("Prior optimizer outcomes on similar strategies"),
            "{combined}"
        );
        assert!(combined.contains("Gate target contract"), "{combined}");
        assert!(
            combined.contains("Current parent sample-size warning"),
            "{combined}"
        );
    }

    #[test]
    fn gate_target_context_surfaces_holdout_drawdown_trade_and_realized_requirements() {
        let config = AutoOptimizerConfig::default();
        let context = gate_target_context(
            &metrics_with_trades(26, 0.25),
            &metrics_with_trades(18, 0.20),
            &config,
            Objective::Sharpe,
        );

        assert!(context.contains("Gate target contract"), "{context}");
        assert!(context.contains("required child day"), "{context}");
        assert!(context.contains("required child holdout"), "{context}");
        assert!(context.contains("Drawdown guard"), "{context}");
        assert!(context.contains("Trade-retention guard"), "{context}");
        assert!(context.contains("Realized-return guard"), "{context}");
    }

    #[test]
    fn honesty_check_skipped_when_no_candidate_gated() {
        // run-7: no gated candidate (both empty) => not warranted (skip the canary).
        assert!(!honesty_check_warranted(&[], &[], &[]));
    }

    #[test]
    fn honesty_check_runs_when_a_candidate_was_gated() {
        let kept = vec![active_node()];
        assert!(
            honesty_check_warranted(&kept, &[], &[]),
            "a kept candidate warrants the check"
        );
        assert!(
            honesty_check_warranted(&[], &kept, &[]),
            "a suspect candidate warrants the check"
        );
        assert!(
            honesty_check_warranted(&[], &[], &kept),
            "a rejected candidate warrants the check"
        );
    }

    #[tokio::test]
    async fn selected_parent_without_strategy_errors_instead_of_skipping_cycle() {
        let tmp = tempfile::TempDir::new().unwrap();
        let blob_store = BlobStore::new(tmp.path().join("blobs"));
        let cfg = CycleConfig {
            num_parents: 1,
            mutations_per_parent: 1,
            sabotage_seed: 0,
            judge_provider: "test".into(),
            judge_model: "test".into(),
            prompt_version: "test".into(),
            sustained_no_pass_cycles: 0,
            day_scenario: pool_scenario("day", 2025),
            baseline_scenario: pool_scenario("baseline", 2026),
            parent_strategies: HashMap::new(),
            explicit_parent_hashes: Vec::new(),
            root_bundle_hash: None,
            objective: Objective::Sharpe,
            regime_set: Vec::new(),
            scenario_pool: Vec::new(),
            min_pool_win_fraction: 0.5,
            noise_floor_min_delta: 0.0,
            simplicity_penalty: 0.0,
            simplicity_equal_tolerance: 1e-9,
            max_output_tokens: None,
            max_consecutive_errors: 3,
        };
        let selected = active_node();

        let err = resolve_selected_parent_strategy(&cfg, &blob_store, &selected)
            .await
            .expect_err("missing selected parent strategy must not be silently skipped")
            .to_string();

        assert!(err.contains(&selected.bundle_hash.to_hex()));
        assert!(err.contains("missing from parent_strategies"));
    }

    /// Fix 1: the collision-guard predicate must return true for both Rejected
    /// and Quarantined (not just Rejected), and false for Active.
    #[test]
    fn should_preserve_active_collision_covers_rejected_and_quarantined() {
        assert!(
            should_preserve_active_collision(&LineageStatus::Rejected),
            "Rejected must trigger the guard"
        );
        assert!(
            should_preserve_active_collision(&LineageStatus::Quarantined),
            "Quarantined must trigger the guard — a Quarantined insert must not overwrite an Active node"
        );
        assert!(
            !should_preserve_active_collision(&LineageStatus::Active),
            "Active should NOT trigger the guard — a new Active outcome may overwrite an older Active"
        );
    }

    /// Bull passes, BearOrShock fails → aggregate is Quarantined (Suspect).
    /// Two rows come back with the expected labels and sides.
    #[test]
    fn classify_bull_pass_bear_fail_yields_quarantined() {
        let make_metrics = |sharpe: f64| MetricsSummary {
            sharpe,
            total_return_pct: 0.0,
            max_drawdown_pct: 5.0,
            win_rate: 0.5,
            n_trades: 10,
            n_decisions: 20,
            inference_cost_quote_total: None,
            net_return_pct: None,
            baselines: None,
            ..Default::default()
        };

        // Bull: child sharpe 1.2 vs parent 1.0 → Δ = 0.2 > 0.1 → Pass
        // BearOrShock: child sharpe 0.3 vs parent 0.5 → Δ = -0.2 < 0.1 → Fail
        let regimes = vec![
            RegimeEvalInput {
                label: "bull_2024".to_string(),
                side: RegimeSide::Bull,
                parent_day: make_metrics(1.0),
                parent_untouched: make_metrics(1.0),
                child_day: make_metrics(1.2),
                child_untouched: make_metrics(1.2),
            },
            RegimeEvalInput {
                label: "bear_2022".to_string(),
                side: RegimeSide::BearOrShock,
                parent_day: make_metrics(0.5),
                parent_untouched: make_metrics(0.5),
                child_day: make_metrics(0.3),
                child_untouched: make_metrics(0.3),
            },
        ];

        let (status, rows) = classify_from_regime_outcomes(&regimes, 0.1, 0.1, Objective::Sharpe, 0.5, 0.25);

        assert_eq!(
            status,
            LineageStatus::Quarantined,
            "expected Quarantined (Suspect)"
        );
        assert_eq!(rows.len(), 2, "expected exactly 2 regime rows");

        // Rows come back in input order.
        let bull_row = rows
            .iter()
            .find(|r| r.regime_label == "bull_2024")
            .expect("bull row missing");
        let bear_row = rows
            .iter()
            .find(|r| r.regime_label == "bear_2022")
            .expect("bear row missing");

        assert!(matches!(bull_row.side, RegimeSide::Bull));
        assert_eq!(bull_row.verdict, "passed");
        assert!((bull_row.delta_sharpe - 0.2).abs() < 1e-9, "bull Δsharpe");

        assert!(matches!(bear_row.side, RegimeSide::BearOrShock));
        // GateVerdict::Fail.as_str() → "rejected:<reason>"
        assert!(
            bear_row.verdict.starts_with("rejected:"),
            "bear verdict should be rejected, got: {}",
            bear_row.verdict
        );
        assert!((bear_row.delta_sharpe - (-0.2)).abs() < 1e-9, "bear Δsharpe");
    }

    #[test]
    fn classify_regime_outcomes_uses_independent_holdout_threshold() {
        let make_metrics = |sharpe: f64| MetricsSummary {
            sharpe,
            total_return_pct: 0.0,
            max_drawdown_pct: 5.0,
            win_rate: 0.5,
            n_trades: 10,
            n_decisions: 20,
            inference_cost_quote_total: None,
            net_return_pct: None,
            baselines: None,
            ..Default::default()
        };
        let regimes = vec![
            RegimeEvalInput {
                label: "bull_2024".to_string(),
                side: RegimeSide::Bull,
                parent_day: make_metrics(1.0),
                parent_untouched: make_metrics(1.0),
                child_day: make_metrics(1.12),
                child_untouched: make_metrics(1.006),
            },
            RegimeEvalInput {
                label: "bear_2022".to_string(),
                side: RegimeSide::BearOrShock,
                parent_day: make_metrics(0.5),
                parent_untouched: make_metrics(0.5),
                child_day: make_metrics(0.62),
                child_untouched: make_metrics(0.506),
            },
        ];

        let (status, rows) =
            classify_from_regime_outcomes(&regimes, 0.10, 0.005, Objective::Sharpe, 0.5, 0.25);

        assert_eq!(status, LineageStatus::Active);
        assert_eq!(rows.iter().filter(|row| row.verdict == "passed").count(), 2);
    }

    // ── B19: round-robin scenario_pair selection ──────────────────────────────

    use crate::autooptimizer::config::DayWindow;
    use crate::autooptimizer::scenario_synthesis::synthesize_optimizer_day_scenario;

    fn pool_scenario(label: &str, year: i32) -> Scenario {
        let mut s = synthesize_optimizer_day_scenario(
            &DayWindow {
                start: chrono::NaiveDate::from_ymd_opt(year, 1, 1).unwrap(),
                end: chrono::NaiveDate::from_ymd_opt(year, 3, 1).unwrap(),
            },
            60,
            "test",
        );
        // Make the id deterministic per label so assertions don't depend on ULID.
        s.id = format!("day-{label}");
        s.display_name = label.to_string();
        s
    }

    #[test]
    fn select_scenario_pair_empty_pool_always_returns_fallback() {
        // Back-compat: an empty pool must return the single fallback pair for
        // EVERY candidate index — identical to the legacy single-pair behavior.
        let fb_day = pool_scenario("fallback-day", 2025);
        let fb_base = pool_scenario("fallback-base", 2026);
        let pool: Vec<(Scenario, Scenario)> = vec![];
        for i in 0..10 {
            let (d, b) = select_scenario_pair(&pool, (&fb_day, &fb_base), i);
            assert_eq!(d.id, "day-fallback-day", "idx {i} must use fallback day");
            assert_eq!(b.id, "day-fallback-base", "idx {i} must use fallback baseline");
        }
    }

    #[test]
    fn select_scenario_pair_round_robins_pool_by_index_modulo_len() {
        // K = 3 pairs, N = 7 candidates → candidate i uses pair i % 3.
        let fb_day = pool_scenario("fallback-day", 2025);
        let fb_base = pool_scenario("fallback-base", 2026);
        let pool: Vec<(Scenario, Scenario)> = vec![
            (pool_scenario("p0-day", 2020), pool_scenario("p0-base", 2021)),
            (pool_scenario("p1-day", 2022), pool_scenario("p1-base", 2023)),
            (pool_scenario("p2-day", 2024), pool_scenario("p2-base", 2025)),
        ];
        let expected_day = ["day-p0-day", "day-p1-day", "day-p2-day"];
        let expected_base = ["day-p0-base", "day-p1-base", "day-p2-base"];
        for i in 0..7usize {
            let (d, b) = select_scenario_pair(&pool, (&fb_day, &fb_base), i);
            assert_eq!(
                d.id,
                expected_day[i % 3],
                "candidate {i} must select pool day pair {}",
                i % 3
            );
            assert_eq!(
                b.id,
                expected_base[i % 3],
                "candidate {i} must select pool baseline pair {}",
                i % 3
            );
            // The fallback must NOT leak in when the pool is non-empty.
            assert_ne!(d.id, "day-fallback-day", "candidate {i} must not use fallback");
        }
    }

    #[test]
    fn select_scenario_pair_pair_is_self_consistent_for_a_candidate() {
        // Comparability invariant (pure level): the day and baseline returned for a
        // given candidate come from the SAME pool entry — so the parent baseline
        // computed on this same pair is directly comparable to the child. We assert
        // the returned day/baseline always belong to the same entry index.
        let fb_day = pool_scenario("fallback-day", 2025);
        let fb_base = pool_scenario("fallback-base", 2026);
        let pool: Vec<(Scenario, Scenario)> = vec![
            (pool_scenario("p0-day", 2020), pool_scenario("p0-base", 2021)),
            (pool_scenario("p1-day", 2022), pool_scenario("p1-base", 2023)),
        ];
        for i in 0..6usize {
            let (d, b) = select_scenario_pair(&pool, (&fb_day, &fb_base), i);
            let idx = i % 2;
            // day suffix and baseline suffix must share the same pair index.
            assert!(d.id.starts_with(&format!("day-p{idx}-")));
            assert!(b.id.starts_with(&format!("day-p{idx}-")));
        }
    }
}
