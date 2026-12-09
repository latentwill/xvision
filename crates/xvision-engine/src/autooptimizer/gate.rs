use crate::autooptimizer::mutator::MutationDiff;
use crate::eval::MetricsSummary;
use anyhow::{bail, Result};
use serde::{Deserialize, Deserializer, Serialize};

/// Factor by which the child's worst drawdown may exceed the parent's before rejection.
const DRAWDOWN_DETERIORATION_FACTOR: f64 = 1.5;

/// Minimum parent drawdown baseline (in %) used when computing the drawdown
/// ceiling so a 0%-drawdown (e.g. 0-trade or cash) parent never creates an
/// impossible 0.0% drawdown ceiling.
pub const MIN_DRAWDOWN_BASELINE_PCT: f64 = 5.0;

/// Tolerance applied to boundary comparisons.
/// Prevents identical inputs from flipping at the threshold due to FP rounding.
const CMP_EPS: f64 = 1e-9;

use crate::autooptimizer::pool_eval::PoolComparison;

/// Counts the structural changes made by a candidate for the simplicity gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimplicityStats {
    pub added: usize,
    pub removed: usize,
}

/// Reject a candidate whose cost-adjusted day return is non-positive. Net is
/// computed directly (gross minus inference cost over initial capital) because
/// the paper-tester path leaves `net_return_pct` unset — that field is only
/// populated post-finalize on persisted eval runs. Skipped when inference
/// pricing is unavailable or capital is non-positive.
pub fn check_net_return(child_day: &MetricsSummary, initial_capital: f64) -> Option<&'static str> {
    let net = match child_day.inference_cost_quote_total {
        Some(cost) if initial_capital > 0.0 => {
            Some(child_day.total_return_pct - (cost / initial_capital * 100.0))
        }
        _ => child_day.net_return_pct,
    };
    net.filter(|net_return| *net_return <= 0.0)
        .map(|_| "net return non-positive after inference costs")
}

/// Check pool-level consistency against the configured win fraction and noise
/// floor. An empty pool is never consistent because no wins can be established.
pub fn check_pool_consistency(
    comparison: &PoolComparison,
    min_pool_win_fraction: f64,
    noise_floor_min_delta: f64,
) -> Option<String> {
    let n_outcomes = comparison.child.outcomes.len();
    if n_outcomes == 0 {
        return Some("consistency: pool has no outcomes".to_string());
    }
    let win_fraction = comparison.child.wins_vs_parent as f64 / n_outcomes as f64;
    if win_fraction < min_pool_win_fraction {
        return Some(format!(
            "consistency: child wins {:.4} of pool windows, below minimum {:.4}",
            win_fraction, min_pool_win_fraction
        ));
    }
    let mean_delta =
        comparison.child.mean_net_return_pct - comparison.parent.mean_net_return_pct;
    let required_delta = comparison
        .child
        .noise_floor
        .max(noise_floor_min_delta);
    if mean_delta <= required_delta {
        return Some(format!(
            "consistency: mean net-return delta {:.6} does not exceed noise floor {:.6}",
            mean_delta, required_delta
        ));
    }
    None
}

/// MAP-Elites multi-regime pool acceptance check:
/// 1. Requires a non-empty pool with finite `composite_fitness`.
/// 2. Rejects 0-trade degenerate strategies (`total_trades == 0`).
/// 3. Passes if the candidate fills or beats its archive cell (`improves_archive_cell`),
///    OR beats the parent's `composite_fitness` by more than `noise_floor_min_delta`.
pub fn check_map_elites_pool_gate(
    comparison: &PoolComparison,
    improves_archive_cell: bool,
    noise_floor_min_delta: f64,
) -> Option<String> {
    if comparison.child.outcomes.is_empty() {
        return Some("map_elites: pool has no outcomes".to_string());
    }
    if !comparison.child.composite_fitness.is_finite() {
        return Some("map_elites: non-finite composite fitness".to_string());
    }
    let total_trades: usize = comparison.child.outcomes.iter().map(|o| o.n_trades).sum();
    if total_trades == 0 {
        return Some("map_elites: candidate executed zero trades across pool".to_string());
    }
    if improves_archive_cell {
        return None;
    }
    let fitness_delta = comparison.child.composite_fitness - comparison.parent.composite_fitness;
    if fitness_delta > noise_floor_min_delta + CMP_EPS {
        return None;
    }
    Some(format!(
        "map_elites: composite fitness {:.4} neither improves archive cell nor beats parent {:.4} + {:.4}",
        comparison.child.composite_fitness,
        comparison.parent.composite_fitness,
        noise_floor_min_delta,
    ))
}

/// Deletion wins when the objective is not worse within the configured
/// tolerance. Safety guards are evaluated separately by the cycle gate.
pub fn check_simplicity_equal_or_simpler(
    stats: &SimplicityStats,
    day_delta: f64,
    holdout_delta: f64,
    tolerance: f64,
) -> bool {
    stats.removed > stats.added
        && day_delta >= -tolerance
        && holdout_delta >= -tolerance
}

/// F24: the metric a mutation cycle optimizes. Higher-is-better for all but
/// `MaxDrawdown`, which the gate minimizes. `Consistency` uses pool-level
/// evidence when available and falls back to the single-window net-return
/// summary otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Objective {
    #[default]
    Sharpe,
    TotalReturn,
    NetReturn,
    Consistency,
    MapElites,
    MaxDrawdown,
    WinRate,
}

impl Objective {
    /// The objective's value for a window's metrics, oriented so that a LARGER
    /// number is always better (drawdown is negated so "reduce drawdown" reads as
    /// an increase, unifying the gate's delta comparison).
    ///
    /// `Consistency` and `MapElites` are only single-summary ranking fallbacks.
    /// True multi-regime scoring requires a `PoolComparison`.
    pub fn oriented_value(&self, m: &MetricsSummary) -> f64 {
        match self {
            Self::Sharpe => m.sharpe,
            Self::TotalReturn => m.total_return_pct,
            Self::NetReturn | Self::Consistency | Self::MapElites => {
                m.net_return_pct.unwrap_or(m.total_return_pct)
            }
            Self::WinRate => m.win_rate,
            // Lower drawdown is better → negate the magnitude so a reduction is a
            // positive delta.
            Self::MaxDrawdown => -m.max_drawdown_pct.abs(),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Sharpe => "sharpe",
            Self::TotalReturn => "total_return",
            Self::NetReturn => "net_return",
            Self::Consistency => "consistency",
            Self::MapElites => "map_elites",
            Self::MaxDrawdown => "max_drawdown",
            Self::WinRate => "win_rate",
        }
    }

    /// Parse an operator-supplied objective name (CLI flag / config). Accepts the
    /// canonical snake_case labels plus a couple of common aliases.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sharpe" => Some(Self::Sharpe),
            "total_return" | "return" | "total-return" => Some(Self::TotalReturn),
            "net_return" | "net" | "net-return" => Some(Self::NetReturn),
            "consistency" => Some(Self::Consistency),
            "map_elites" | "map-elites" | "multi_regime" | "multi-regime" => Some(Self::MapElites),
            "max_drawdown" | "drawdown" | "max-drawdown" => Some(Self::MaxDrawdown),
            "win_rate" | "winrate" | "win-rate" => Some(Self::WinRate),
            _ => None,
        }
    }

    /// All selectable objective labels, for CLI help / error messages.
    pub fn all_labels() -> &'static [&'static str] {
        &[
            "sharpe",
            "total_return",
            "net_return",
            "consistency",
            "map_elites",
            "max_drawdown",
            "win_rate",
        ]
    }
}

/// Inputs to the deterministic numeric gate.
///
/// `min_improvement` applies to the day (in-sample) window;
/// `holdout_min_improvement` applies to the baseline-untouched (out-of-sample) window.

fn default_min_trade_retention_ratio_gate() -> f64 {
    0.5
}
#[derive(Debug, Clone, Serialize)]
pub struct GateInput {
    pub parent_day_metrics: MetricsSummary,
    pub child_day_metrics: MetricsSummary,
    pub parent_untouched_metrics: MetricsSummary,
    pub child_untouched_metrics: MetricsSummary,
    pub min_improvement: f64,
    /// Minimum improvement threshold for the holdout (baseline-untouched) window.
    /// Separate from `min_improvement` so the out-of-sample bar can differ from
    /// the in-sample bar.
    pub holdout_min_improvement: f64,
    /// F24: which metric to optimize. Defaults to `Sharpe` (serde default) so
    /// existing call sites/fixtures that omit it keep the prior behavior.
    #[serde(default)]
    pub objective: Objective,
    /// Parent fill-leg count — used by the min-trades gate. When both this
    /// and `child_n_trades` are 0, the trade-count check is skipped (sentinel
    /// for backward compatibility and parent-baseline evaluations).
    #[serde(default)]
    pub parent_n_trades: u32,
    /// Child fill-leg count — used by the min-trades gate.
    #[serde(default)]
    pub child_n_trades: u32,
    /// Minimum fraction of parent trades the child must retain. Defaults to
    /// 0.5. Used by evaluate() to compute the required trade count.
    #[serde(default = "default_min_trade_retention_ratio_gate")]
    pub min_trade_retention_ratio: f64,
    /// Minimum ratio of realized (booked) PnL to total (mark-to-market) return
    /// the child must achieve on the day window. Prevents strategies with strong
    /// paper gains but negligible actual fills. 0.0 = disabled (default).
    #[serde(default)]
    pub min_realized_return_ratio: f64,
    /// When true (parent executed fewer than `min_window_trades`), evaluate the
    /// candidate in low-trade rescue mode: accept children that increase trade
    /// count into measurable territory with bounded drawdown instead of
    /// demanding delta over a 0-trade parent.
    #[serde(default)]
    pub low_trade_rescue: bool,
}

impl<'de> Deserialize<'de> for GateInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct GateInputWire {
            parent_day_metrics: MetricsSummary,
            child_day_metrics: MetricsSummary,
            parent_untouched_metrics: MetricsSummary,
            child_untouched_metrics: MetricsSummary,
            min_improvement: f64,
            #[serde(default)]
            holdout_min_improvement: Option<f64>,
            #[serde(default)]
            objective: Objective,
            #[serde(default)]
            parent_n_trades: u32,
            #[serde(default)]
            child_n_trades: u32,
            #[serde(default = "default_min_trade_retention_ratio_gate")]
            min_trade_retention_ratio: f64,
            #[serde(default)]
            min_realized_return_ratio: f64,
            #[serde(default)]
            low_trade_rescue: bool,
        }

        let wire = GateInputWire::deserialize(deserializer)?;
        Ok(Self {
            parent_day_metrics: wire.parent_day_metrics,
            child_day_metrics: wire.child_day_metrics,
            parent_untouched_metrics: wire.parent_untouched_metrics,
            child_untouched_metrics: wire.child_untouched_metrics,
            min_improvement: wire.min_improvement,
            holdout_min_improvement: wire.holdout_min_improvement.unwrap_or(wire.min_improvement),
            objective: wire.objective,
            parent_n_trades: wire.parent_n_trades,
            child_n_trades: wire.child_n_trades,
            min_trade_retention_ratio: wire.min_trade_retention_ratio,
            min_realized_return_ratio: wire.min_realized_return_ratio,
            low_trade_rescue: wire.low_trade_rescue,
        })
    }
}

/// Outcome of `evaluate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateVerdict {
    Pass,
    Fail { reason: String },
}

impl GateVerdict {
    pub fn as_str(&self) -> String {
        match self {
            Self::Pass => "passed".to_string(),
            Self::Fail { reason } => format!("rejected:{reason}"),
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "pass" | "passed" => Ok(Self::Pass),
            "fail" | "rejected" => Ok(Self::Fail {
                reason: "stored fail verdict".to_string(),
            }),
            _ if s.starts_with("fail:") => Ok(Self::Fail {
                reason: s.trim_start_matches("fail:").to_string(),
            }),
            _ if s.starts_with("rejected:") => Ok(Self::Fail {
                reason: s.trim_start_matches("rejected:").to_string(),
            }),
            _ => bail!("unknown GateVerdict: {s}"),
        }
    }
}

/// Check whether `input` fails any non-objective safety or integrity guard
/// (non-finite metrics, trade retention, drawdown deterioration, realized return).
/// Used by simplicity rescue so a simpler candidate can rescue an objective
/// miss without bypassing safety limits.
pub fn has_safety_failure(input: &GateInput) -> bool {
    let obj = input.objective;
    let delta_day =
        obj.oriented_value(&input.child_day_metrics) - obj.oriented_value(&input.parent_day_metrics);
    let delta_untouched = obj.oriented_value(&input.child_untouched_metrics)
        - obj.oriented_value(&input.parent_untouched_metrics);
    if !input.min_improvement.is_finite()
        || !input.holdout_min_improvement.is_finite()
        || !delta_day.is_finite()
        || !delta_untouched.is_finite()
        || !input.child_day_metrics.max_drawdown_pct.is_finite()
        || !input.child_untouched_metrics.max_drawdown_pct.is_finite()
        || !input.child_day_metrics.total_return_pct.is_finite()
        || !input.child_day_metrics.realized_pnl_pct.is_finite()
    {
        return true;
    }
    if input.parent_n_trades != 0 || input.child_n_trades != 0 {
        let required = (input.parent_n_trades as f64 * input.min_trade_retention_ratio)
            .floor() as u32;
        if input.child_n_trades < required.max(1) {
            return true;
        }
    }
    if obj != Objective::MaxDrawdown {
        let parent_worst = input
            .parent_day_metrics
            .max_drawdown_pct
            .abs()
            .max(input.parent_untouched_metrics.max_drawdown_pct.abs());
        let child_worst = input
            .child_day_metrics
            .max_drawdown_pct
            .abs()
            .max(input.child_untouched_metrics.max_drawdown_pct.abs());
        let dd_ceiling = parent_worst.max(MIN_DRAWDOWN_BASELINE_PCT) * DRAWDOWN_DETERIORATION_FACTOR;
        if child_worst > dd_ceiling + CMP_EPS {
            return true;
        }
    }
    if input.min_realized_return_ratio > 0.0 {
        let child_rr = input.child_day_metrics.realized_pnl_pct;
        let child_tr = input.child_day_metrics.total_return_pct;
        if child_tr > CMP_EPS {
            let ratio = child_rr / child_tr;
            if ratio < input.min_realized_return_ratio - CMP_EPS {
                return true;
            }
        }
    }
    false
}

/// Passes only when all five hold:
/// 1. Child retains enough trades (≥ max(1, floor(parent × ratio))) — sentinel-skipped when both counts are 0
/// 2. Δ score (day window)       ≥ `min_improvement`
/// 3. Δ score (untouched window) ≥ `holdout_min_improvement`
/// 4. Child worst drawdown       ≤ max(parent worst, 5%) × 1.5
/// 5. Realized return ratio      ≥ `min_realized_return_ratio` — skipped when total return ≤ 0 or ratio is 0.0 (disabled)
///
pub fn evaluate(input: &GateInput) -> GateVerdict {
    let obj = input.objective;
    let delta_day =
        obj.oriented_value(&input.child_day_metrics) - obj.oriented_value(&input.parent_day_metrics);
    let delta_untouched = obj.oriented_value(&input.child_untouched_metrics)
        - obj.oriented_value(&input.parent_untouched_metrics);

    if !input.min_improvement.is_finite()
        || !input.holdout_min_improvement.is_finite()
        || !delta_day.is_finite()
        || !delta_untouched.is_finite()
        || !input.child_day_metrics.max_drawdown_pct.is_finite()
        || !input.child_untouched_metrics.max_drawdown_pct.is_finite()
        || !input.child_day_metrics.total_return_pct.is_finite()
        || !input.child_day_metrics.realized_pnl_pct.is_finite()
    {
        return GateVerdict::Fail {
            reason: "non-finite metric or threshold encountered in gate evaluation".to_string(),
        };
    }

    if input.low_trade_rescue {
        let mut rescue_failures = Vec::new();
        let required_trades = (input.parent_n_trades.saturating_add(1)).max(2);
        if input.child_n_trades < required_trades {
            rescue_failures.push(format!(
                "low-trade rescue: child executed {} trade(s), need >= {} to recover from parent's {}",
                input.child_n_trades, required_trades, input.parent_n_trades
            ));
        }
        let parent_worst = input
            .parent_day_metrics
            .max_drawdown_pct
            .abs()
            .max(input.parent_untouched_metrics.max_drawdown_pct.abs());
        let child_worst = input
            .child_day_metrics
            .max_drawdown_pct
            .abs()
            .max(input.child_untouched_metrics.max_drawdown_pct.abs());
        let dd_ceiling = parent_worst.max(10.0) * DRAWDOWN_DETERIORATION_FACTOR;
        if child_worst > dd_ceiling + CMP_EPS {
            rescue_failures.push(format!(
                "low-trade rescue: max drawdown {child_worst:.4}% exceeds rescue ceiling {dd_ceiling:.4}%"
            ));
        }
        return if rescue_failures.is_empty() {
            GateVerdict::Pass
        } else {
            GateVerdict::Fail {
                reason: rescue_failures.join("; "),
            }
        };
    }

    let mut failures: Vec<String> = Vec::new();

    if input.parent_n_trades != 0 || input.child_n_trades != 0 {
        let required = (input.parent_n_trades as f64 * input.min_trade_retention_ratio).floor() as u32;
        let required = required.max(1);
        if input.child_n_trades < required {
            failures.push(format!(
                "insufficient trades: child executed {child} fill legs, \
                 required {required} ({:.0}% of parent's {parent})",
                input.min_trade_retention_ratio * 100.0,
                child = input.child_n_trades,
                parent = input.parent_n_trades,
            ));
        }
    }

    let day_failed = delta_day < input.min_improvement - CMP_EPS;
    if day_failed {
        failures.push(format!(
            "today's score ({}) improved by {delta_day:.6} \
             but minimum-improvement threshold is {:.6}",
            obj.label(),
            input.min_improvement
        ));
    }

    let untouched_failed = delta_untouched < input.holdout_min_improvement - CMP_EPS;
    if untouched_failed {
        failures.push(format!(
            "baseline-untouched-score ({}) improved by {delta_untouched:.6} \
             but holdout minimum-improvement threshold is {:.6}",
            obj.label(),
            input.holdout_min_improvement
        ));
    } else if day_failed {
        failures.push(format!(
            "baseline-untouched-score ({}) improved by {delta_untouched:.6} \
             (cleared the {:.6} holdout minimum)",
            obj.label(),
            input.holdout_min_improvement
        ));
    }

    if obj != Objective::MaxDrawdown {
        let parent_worst = input
            .parent_day_metrics
            .max_drawdown_pct
            .abs()
            .max(input.parent_untouched_metrics.max_drawdown_pct.abs());
        let child_worst = input
            .child_day_metrics
            .max_drawdown_pct
            .abs()
            .max(input.child_untouched_metrics.max_drawdown_pct.abs());
        let dd_ceiling = parent_worst.max(MIN_DRAWDOWN_BASELINE_PCT) * DRAWDOWN_DETERIORATION_FACTOR;

        if child_worst > dd_ceiling + CMP_EPS {
            failures.push(format!(
                "max drawdown deteriorated: candidate worst {child_worst:.4}% exceeds \
                 {DRAWDOWN_DETERIORATION_FACTOR}× baseline {baseline:.4}%",
                baseline = parent_worst.max(MIN_DRAWDOWN_BASELINE_PCT),
            ));
        }
    }

    if input.min_realized_return_ratio > 0.0 {
        let child_rr = input.child_day_metrics.realized_pnl_pct;
        let child_tr = input.child_day_metrics.total_return_pct;
        if child_tr > CMP_EPS {
            let ratio = child_rr / child_tr;
            if ratio < input.min_realized_return_ratio - CMP_EPS {
                failures.push(format!(
                    "insufficient realized profit: child booked {child_rr:.2}% of {child_tr:.2}% \
                     total return (ratio {ratio:.4} < required {:.4})",
                    input.min_realized_return_ratio,
                ));
            }
        }
    }

    if failures.is_empty() {
        GateVerdict::Pass
    } else {
        GateVerdict::Fail {
            reason: failures.join("; "),
        }
    }
}

/// Per-dimension candidate quality gates (Phase 2: binding-constraint pattern).
///
/// Each dimension must pass. Any failing dimension causes rejection with a
/// structured reason. This is the "theorist as binding constraint" pattern from
/// the AutoResearch self-play paper — the weakest dimension determines the outcome.

/// Maximum total changes (params + prose + tools + filter) a candidate may carry.
/// Beyond this, the mutation is flagged as parameter explosion — too many knobs
/// changed at once to attribute improvement to any single hypothesis.
const MAX_TOTAL_CHANGES: usize = 8;

/// Check simplicity: the candidate must not change too many things at once.
/// Parameter explosion without clear justification is an overfitting smell.
pub fn check_dimension_simplicity(diff: &MutationDiff) -> GateVerdict {
    let total = diff.params.len()
        + diff.prose.len()
        + diff.tools.added.len()
        + diff.tools.removed.len()
        + diff.filter.len()
        + usize::from(diff.create_filter.is_some());
    if total > MAX_TOTAL_CHANGES {
        GateVerdict::Fail {
            reason: format!(
                "simplicity: candidate changes {total} items (params={p}, prose={r}, \
                 tools={t}, filter={f}) exceeding the {MAX_TOTAL_CHANGES}-item limit. \
                 Split the experiment into smaller, focused changes with clear hypotheses.",
                p = diff.params.len(),
                r = diff.prose.len(),
                t = diff.tools.added.len() + diff.tools.removed.len(),
                f = diff.filter.len(),
            ),
        }
    } else {
        GateVerdict::Pass
    }
}

use crate::autooptimizer::config::RegimeSide;
use crate::autooptimizer::lineage::LineageStatus;

/// Aggregate per-regime gate verdicts into a lineage status per the anti-overfit
/// rule: Kept (Active) iff a Bull AND a BearOrShock regime both pass; Suspect
/// (Quarantined) if any regime passes but not the both-sides rule; Dropped
/// (Rejected) if no regime passes.
pub fn aggregate_regime_verdicts(results: &[(RegimeSide, GateVerdict)]) -> LineageStatus {
    let passed = |s: RegimeSide| {
        results
            .iter()
            .any(|(side, v)| *side == s && matches!(v, GateVerdict::Pass))
    };
    let any_pass = results.iter().any(|(_, v)| matches!(v, GateVerdict::Pass));
    if passed(RegimeSide::Bull) && passed(RegimeSide::BearOrShock) {
        LineageStatus::Active
    } else if any_pass {
        LineageStatus::Quarantined
    } else {
        LineageStatus::Rejected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregation_kept_needs_bull_and_bear() {
        use crate::autooptimizer::config::RegimeSide::*;
        let pass = GateVerdict::Pass;
        let fail = GateVerdict::Fail { reason: "neg".into() };
        assert_eq!(
            aggregate_regime_verdicts(&[(Bull, pass.clone()), (BearOrShock, pass.clone())]),
            LineageStatus::Active
        );
        assert_eq!(
            aggregate_regime_verdicts(&[(Bull, pass.clone()), (BearOrShock, fail.clone())]),
            LineageStatus::Quarantined
        );
        assert_eq!(
            aggregate_regime_verdicts(&[(Bull, fail.clone()), (BearOrShock, fail.clone())]),
            LineageStatus::Rejected
        );
        assert_eq!(
            aggregate_regime_verdicts(&[(Bull, pass.clone()), (Chop, pass.clone())]),
            LineageStatus::Quarantined
        );
    }

    #[test]
    fn net_and_consistency_objectives_use_net_return_fallback() {
        let gross_only = MetricsSummary {
            total_return_pct: 2.0,
            ..Default::default()
        };
        let net = MetricsSummary {
            total_return_pct: 2.0,
            net_return_pct: Some(-0.5),
            ..Default::default()
        };
        assert_eq!(Objective::parse("net"), Some(Objective::NetReturn));
        assert_eq!(Objective::parse("consistency"), Some(Objective::Consistency));
        assert_eq!(Objective::NetReturn.oriented_value(&gross_only), 2.0);
        assert_eq!(Objective::Consistency.oriented_value(&net), -0.5);
    }

    #[test]
    fn net_return_and_simplicity_helpers_enforce_boundaries() {
        let negative = MetricsSummary {
            net_return_pct: Some(0.0),
            ..Default::default()
        };
        let unknown = MetricsSummary {
            net_return_pct: None,
            ..Default::default()
        };
        assert_eq!(
            check_net_return(&negative, 1000.0),
            Some("net return non-positive after inference costs")
        );
        assert_eq!(check_net_return(&unknown, 1000.0), None);
        // Non-positive capital disables the direct computation; the guard then
        // falls back to the persisted net field (None here) and skips.
        let unpriced = MetricsSummary {
            net_return_pct: None,
            inference_cost_quote_total: Some(1.0),
            ..Default::default()
        };
        assert_eq!(check_net_return(&unpriced, 0.0), None);

        let simpler = SimplicityStats {
            added: 1,
            removed: 2,
        };
        assert!(check_simplicity_equal_or_simpler(
            &simpler, -0.01, 0.0, 0.01
        ));
        assert!(!check_simplicity_equal_or_simpler(
            &simpler, -0.02, 0.0, 0.01
        ));
        assert!(!check_simplicity_equal_or_simpler(
            &SimplicityStats {
                added: 2,
                removed: 2,
            },
            0.0,
            0.0,
            0.0
        ));
    }

    #[test]
    fn map_elites_objective_and_pool_gate() {
        use crate::autooptimizer::pool_eval::{PoolEvaluation, WindowOutcome};
        assert_eq!(Objective::parse("map_elites"), Some(Objective::MapElites));
        assert_eq!(Objective::parse("multi-regime"), Some(Objective::MapElites));
        assert_eq!(Objective::MapElites.label(), "map_elites");

        let make_eval = |fitness: f64, n_trades: usize| PoolEvaluation {
            outcomes: vec![WindowOutcome {
                scenario_id: "w1".into(),
                net_return_pct: 1.0,
                sharpe: 1.0,
                max_drawdown_pct: 2.0,
                n_trades,
                regime_label: None,
            }],
            profitable_fraction: 1.0,
            mean_net_return_pct: 1.0,
            trimmed_mean_net_return_pct: 1.0,
            sortino: 1.0,
            calmar: 0.5,
            worst_max_drawdown_pct: 2.0,
            mean_trades_per_window: n_trades as f64,
            composite_fitness: fitness,
            noise_floor: 0.0,
            wins_vs_parent: 1,
        };

        // Zero-trade candidate is always rejected even if improves_archive_cell=true.
        let zero_trade = PoolComparison {
            child: make_eval(5.0, 0),
            parent: make_eval(2.0, 5),
        };
        assert!(check_map_elites_pool_gate(&zero_trade, true, 0.0).is_some());

        // Lower composite fitness than parent still passes when filling/improving a niche cell.
        let niche_fill = PoolComparison {
            child: make_eval(3.0, 5),
            parent: make_eval(4.0, 5),
        };
        assert_eq!(check_map_elites_pool_gate(&niche_fill, true, 0.0), None);
        assert!(check_map_elites_pool_gate(&niche_fill, false, 0.0).is_some());

        // Higher composite fitness passes even without cell improvement.
        let better = PoolComparison {
            child: make_eval(4.5, 5),
            parent: make_eval(4.0, 5),
        };
        assert_eq!(check_map_elites_pool_gate(&better, false, 0.1), None);
    }
}
