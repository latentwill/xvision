//! Deterministic Cartesian search over strategy-declared tunable bounds.
//!
//! The enumeration is intentionally separate from evaluation. Callers build a
//! `MutationDiff` for each combination and send the resulting child through the
//! normal cycle gate and lineage persistence path.

use serde::Serialize;
use serde_json::Value;

use crate::autooptimizer::eval_adapter::PaperTestRunner;
use crate::autooptimizer::gate::Objective;
use crate::autooptimizer::mutator::{
    get_filter_value, get_param_value, FilterEdit, MutationDiff, MutationKind, ParamChange, ToolDiff,
};
use crate::autooptimizer::validator::validate_mutation_diff;
use crate::eval::scenario::Scenario;
use crate::strategies::pine_import::inputs::InputKind;
use crate::strategies::{Strategy, TunableBound};

pub const DEFAULT_MAX_COMBINATIONS: usize = 512;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GridCombination {
    pub values: Vec<(String, Value)>,
}

fn bound_values(bound: &TunableBound) -> anyhow::Result<Vec<Value>> {
    if bound.kind == InputKind::Bool {
        return Ok(vec![Value::Bool(false), Value::Bool(true)]);
    }
    let min = bound
        .min
        .ok_or_else(|| anyhow::anyhow!("tunable bound '{}' is missing min", bound.path))?;
    let max = bound
        .max
        .ok_or_else(|| anyhow::anyhow!("tunable bound '{}' is missing max", bound.path))?;
    if !min.is_finite() || !max.is_finite() || min > max {
        anyhow::bail!("tunable bound '{}' has invalid range [{min}, {max}]", bound.path);
    }
    let step = bound
        .step
        .ok_or_else(|| anyhow::anyhow!("tunable bound '{}' is missing step", bound.path))?;
    if !step.is_finite() || step <= 0.0 {
        anyhow::bail!("tunable bound '{}' must have a positive step", bound.path);
    }

    let mut values = Vec::new();
    let mut current = min;
    while current <= max + f64::EPSILON * max.abs().max(1.0) {
        values.push(match bound.kind {
            InputKind::Int => Value::from(current.round() as i64),
            InputKind::Float => serde_json::Number::from_f64(current)
                .map(Value::Number)
                .ok_or_else(|| anyhow::anyhow!("tunable bound '{}' produced a non-finite value", bound.path))?,
            InputKind::Bool => unreachable!(),
        });
        current += step;
    }
    if values.is_empty() {
        anyhow::bail!("tunable bound '{}' produced no values", bound.path);
    }
    Ok(values)
}

/// Enumerate every bounded combination. Never truncates: an over-cap product
/// returns an error before any combinations are allocated.
pub fn enumerate_combinations(
    bounds: &[TunableBound],
    max_combinations: Option<usize>,
) -> anyhow::Result<Vec<GridCombination>> {
    let cap = max_combinations.unwrap_or(DEFAULT_MAX_COMBINATIONS);
    if cap == 0 {
        anyhow::bail!("grid max_combinations must be greater than zero");
    }
    let domains: Vec<Vec<Value>> = bounds
        .iter()
        .map(bound_values)
        .collect::<anyhow::Result<_>>()?;
    let mut count = 1usize;
    for domain in &domains {
        count = count
            .checked_mul(domain.len())
            .ok_or_else(|| anyhow::anyhow!("grid combination count overflowed usize"))?;
        if count > cap {
            anyhow::bail!("grid search has {count} combinations, exceeding max_combinations={cap}");
        }
    }
    if bounds.is_empty() {
        return Ok(vec![GridCombination { values: Vec::new() }]);
    }

    let mut out = Vec::with_capacity(count);
    fn visit(
        idx: usize,
        bounds: &[TunableBound],
        domains: &[Vec<Value>],
        current: &mut Vec<(String, Value)>,
        out: &mut Vec<GridCombination>,
    ) {
        if idx == bounds.len() {
            out.push(GridCombination { values: current.clone() });
            return;
        }
        for value in &domains[idx] {
            current.push((bounds[idx].path.clone(), value.clone()));
            visit(idx + 1, bounds, domains, current, out);
            current.pop();
        }
    }
    visit(0, bounds, &domains, &mut Vec::new(), &mut out);
    Ok(out)
}

fn json_at_path(root: &Value, path: &str) -> Value {
    let mut current = root;
    for part in path.split('.') {
        current = match current {
            Value::Object(map) => map.get(part).unwrap_or(&Value::Null),
            Value::Array(items) => part.parse::<usize>().ok().and_then(|i| items.get(i)).unwrap_or(&Value::Null),
            _ => return Value::Null,
        };
    }
    current.clone()
}

/// Build the same `MutationDiff` representation consumed by `MutationDiff::apply_to`.
pub fn mutation_diff_for_combination(
    strategy: &Strategy,
    combination: &GridCombination,
) -> anyhow::Result<MutationDiff> {
    let strategy_json = serde_json::to_value(strategy)?;
    let mut params = Vec::new();
    let mut filters = Vec::new();
    for (path, after) in &combination.values {
        let is_filter_path = path.starts_with("conditions.")
            || path == "cooldown_bars"
            || path == "max_wakeups_per_day"
            || path.starts_with("filter.");
        if is_filter_path {
            let filter_path = path.strip_prefix("filter.").unwrap_or(path.as_str());
            let before = strategy
                .filter
                .as_ref()
                .and_then(|f| get_filter_value(f, filter_path))
                .unwrap_or_else(|| json_at_path(&strategy_json, path));
            filters.push(FilterEdit {
                path: filter_path.to_string(),
                before,
                after: after.clone(),
            });
        } else {
            let before = get_param_value(strategy, path)
                .unwrap_or_else(|| json_at_path(&strategy_json, path));
            params.push(ParamChange {
                key: path.clone(),
                before,
                after: after.clone(),
            });
        }
    }
    let kind = if !filters.is_empty() {
        MutationKind::Filter
    } else {
        MutationKind::Param
    };
    Ok(MutationDiff {
        kind,
        prose: Vec::new(),
        params,
        tools: ToolDiff {
            added: Vec::new(),
            removed: Vec::new(),
        },
        filter: filters,
        create_filter: None,
        rationale: "systematic tunable-bound grid search".to_string(),
    })
}

#[derive(Clone, Debug)]
struct PolishTarget {
    is_filter: bool,
    idx: usize,
    base_val: f64,
    is_int: bool,
}

fn format_polished_value(raw: f64, is_int: bool, originally_positive: bool) -> Option<Value> {
    if !raw.is_finite() {
        return None;
    }
    if is_int {
        let mut rounded = raw.round();
        if originally_positive && rounded < 1.0 {
            rounded = 1.0;
        }
        if rounded < 0.0 {
            return None;
        }
        Some(serde_json::json!(rounded as u64))
    } else {
        let rounded = (raw * 10_000.0).round() / 10_000.0;
        serde_json::Number::from_f64(rounded).map(Value::Number)
    }
}

/// Refine up to 2 numeric filter/param knobs touched by `diff` via local
/// coordinate descent (+-15%, +-30%) on the **train window ONLY** (never holdout).
///
/// Only strictly improving, valid neighbors are kept. If the candidate fails to
/// produce any polishable numeric targets or no neighbor improves train score,
/// returns `(initial_diff, initial_candidate)` unchanged.
pub async fn local_coordinate_polish(
    paper_tester: &dyn PaperTestRunner,
    parent: &Strategy,
    initial_diff: MutationDiff,
    initial_candidate: Strategy,
    train_scenario: &Scenario,
    objective: Objective,
) -> anyhow::Result<(MutationDiff, Strategy)> {
    let mut targets: Vec<PolishTarget> = Vec::new();
    for (idx, edit) in initial_diff.filter.iter().enumerate() {
        if targets.len() >= 2 {
            break;
        }
        if let Some(v) = edit.after.as_f64() {
            if v.is_finite() && v != 0.0 {
                targets.push(PolishTarget {
                    is_filter: true,
                    idx,
                    base_val: v,
                    is_int: edit.after.is_u64() || edit.after.is_i64(),
                });
            }
        }
    }
    for (idx, change) in initial_diff.params.iter().enumerate() {
        if targets.len() >= 2 {
            break;
        }
        if let Some(v) = change.after.as_f64() {
            if v.is_finite() && v != 0.0 {
                targets.push(PolishTarget {
                    is_filter: false,
                    idx,
                    base_val: v,
                    is_int: change.after.is_u64() || change.after.is_i64(),
                });
            }
        }
    }
    if targets.is_empty() {
        return Ok((initial_diff, initial_candidate));
    }

    let mut best_diff = initial_diff;
    let mut best_candidate = initial_candidate;
    let initial_metrics = paper_tester.run(&best_candidate, train_scenario).await?;
    let mut best_score = objective.oriented_value(&initial_metrics);
    if !best_score.is_finite() {
        return Ok((best_diff, best_candidate));
    }
    let min_trades_floor = initial_metrics.n_trades.min(1);

    for target in targets {
        let mut axis_best: Option<(f64, MutationDiff, Strategy)> = None;
        for factor in [0.85_f64, 1.15, 0.70, 1.30] {
            let Some(new_val) = format_polished_value(
                target.base_val * factor,
                target.is_int,
                target.base_val >= 1.0,
            ) else {
                continue;
            };
            let mut trial_diff = best_diff.clone();
            if target.is_filter {
                if trial_diff.filter[target.idx].after == new_val {
                    continue;
                }
                trial_diff.filter[target.idx].after = new_val;
            } else {
                if trial_diff.params[target.idx].after == new_val {
                    continue;
                }
                trial_diff.params[target.idx].after = new_val;
            }
            if validate_mutation_diff(&trial_diff, parent).is_err() {
                continue;
            }
            let trial_candidate = trial_diff.apply_to(parent);
            if trial_candidate == *parent || trial_candidate == best_candidate {
                continue;
            }
            if crate::autooptimizer::canary::validate_strategy_semantics(&trial_candidate).is_err() {
                continue;
            }
            let trial_metrics = match paper_tester.run(&trial_candidate, train_scenario).await {
                Ok(m) => m,
                Err(_) => continue,
            };
            if trial_metrics.n_trades < min_trades_floor {
                continue;
            }
            let trial_score = objective.oriented_value(&trial_metrics);
            if !trial_score.is_finite() {
                continue;
            }
            let current_best = axis_best.as_ref().map(|(s, _, _)| *s).unwrap_or(best_score);
            if trial_score > current_best + 1e-9 {
                axis_best = Some((trial_score, trial_diff, trial_candidate));
            }
        }
        if let Some((score, diff, candidate)) = axis_best {
            best_score = score;
            best_diff = diff;
            best_candidate = candidate;
        }
    }

    Ok((best_diff, best_candidate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use crate::eval::run::MetricsSummary;
    use crate::eval::scenario::{
        AdjustmentMode, AssetClass, BarCachePolicy, CalendarRef, DataSource, Fees, FillModel,
        LatencyModel, LimitOrderFill, MarketOrderFill, QuoteCurrency, RefreshPolicy, ReplayMode,
        ScenarioSource, SlippageModel, TimeWindow, Venue, VenueSettings,
    };
    use crate::safety::VenueLabel;
    use xvision_filters::{ConditionItem, Operand};

    fn sample_strategy() -> Strategy {
        let v = serde_json::json!({
            "manifest": {
                "id": "01HZGRID00000000000000000A",
                "display_name": "Grid Polish Test Strategy",
                "plain_summary": "A test strategy for grid and local coordinate polish.",
                "creator": "@test",
                "template": "custom",
                "regime_fit": [],
                "asset_universe": ["BTC/USD"],
                "decision_cadence_minutes": 15,
                "required_tools": [],
                "risk_preset_or_config": "balanced"
            },
            "agents": [{"agent_id": "01HZAGENT0000000000000000A", "role": "trader"}],
            "risk": {
                "risk_pct_per_trade": 0.01,
                "max_concurrent_positions": 1,
                "max_leverage": 1.0,
                "stop_loss_atr_multiple": 2.0,
                "daily_loss_kill_pct": 0.05
            },
            "filter": {
                "id": "01HZFILTER000000000000000A",
                "strategy_id": "01HZGRID00000000000000000A",
                "display_name": "RSI gate",
                "asset_scope": ["BTC/USD"],
                "timeframe": "15m",
                "conditions": { "all": [ { "lhs": "rsi_14", "op": "<", "rhs": 35.0 } ] },
                "cooldown_bars": 4,
                "max_wakeups_per_day": 6
            }
        });
        serde_json::from_value(v).expect("grid test strategy must deserialize")
    }

    fn sample_scenario(id: &str) -> Scenario {
        Scenario {
            id: id.into(),
            parent_scenario_id: None,
            source: ScenarioSource::User,
            display_name: "Grid test train".into(),
            description: String::new(),
            tags: vec![],
            notes: None,
            asset_class: AssetClass::Crypto,
            quote_currency: QuoteCurrency::Usd,
            time_window: TimeWindow {
                start: Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap(),
                end: Utc.with_ymd_and_hms(2025, 1, 15, 0, 0, 0).unwrap(),
            },
            timezone: "UTC".into(),
            calendar: CalendarRef::Continuous24x7,
            data_source: DataSource::AlpacaHistorical {
                feed: None,
                adjustment: AdjustmentMode::Raw,
            },
            venue: VenueSettings {
                venue: Venue::Alpaca,
                fees: Fees {
                    maker_bps: 10,
                    taker_bps: 25,
                },
                slippage: SlippageModel::None,
                latency: LatencyModel {
                    decision_to_fill_ms: 0,
                },
                fill_model: FillModel {
                    market_order_fill: MarketOrderFill::FullAtClose,
                    limit_order_fill: LimitOrderFill::NeverFills,
                    partial_fills: false,
                    volume_constraints: None,

                    stop_fill_mode: Default::default(),
                },
                overrides: vec![],
                borrow_bps_per_day: 5.0,
            },
            replay_mode: ReplayMode::Continuous,
            capital: xvision_core::Capital::default(),
            bar_cache_policy: BarCachePolicy {
                cache_key: id.into(),
                refresh_policy: RefreshPolicy::NeverRefresh,
                data_fetched_at: None,
            },
            warmup_bars: 0,
            regime_label: None,
            volatility_label: None,
            trend_direction: None,
            regime_derived: false,
            created_at: Utc::now(),
            created_by: "test".into(),
            archived_at: None,
            venue_label: VenueLabel::Paper,
            safety_limits: None,
        }
    }

    #[test]
    fn mutation_diff_for_combination_routes_filter_and_param_paths_cleanly() {
        let s = sample_strategy();
        let combo = GridCombination {
            values: vec![
                ("filter.conditions.0.rhs.numeric".to_string(), serde_json::json!(40.0)),
                ("cooldown_bars".to_string(), serde_json::json!(6)),
                ("risk.stop_loss_atr_multiple".to_string(), serde_json::json!(3.0)),
            ],
        };
        let diff = mutation_diff_for_combination(&s, &combo).unwrap();
        assert_eq!(diff.kind, MutationKind::Filter);
        assert_eq!(diff.filter.len(), 2);
        assert_eq!(diff.filter[0].path, "conditions.0.rhs.numeric");
        assert_eq!(diff.filter[0].before, serde_json::json!(35.0));
        assert_eq!(diff.filter[1].path, "cooldown_bars");
        assert_eq!(diff.filter[1].before, serde_json::json!(4));
        assert_eq!(diff.params.len(), 1);
        assert_eq!(diff.params[0].key, "risk.stop_loss_atr_multiple");
        assert_eq!(diff.params[0].before, serde_json::json!(2.0));
    }

    struct StubTrainRunner;

    #[async_trait::async_trait]
    impl PaperTestRunner for StubTrainRunner {
        async fn run(&self, strategy: &Strategy, _scenario: &Scenario) -> anyhow::Result<MetricsSummary> {
            let threshold = match &strategy.filter.as_ref().unwrap().conditions.items()[0] {
                ConditionItem::Leaf(c) => match c.rhs {
                    Operand::Numeric(v) => v,
                    _ => 0.0,
                },
                _ => 0.0,
            };
            // Peak Sharpe at threshold == 34.5 (0.85 * 30 = 25.5, 1.15 * 30 = 34.5, 1.30 * 30 = 39.0)
            let sharpe = 2.0 - (threshold - 34.5).abs() * 0.2;
            Ok(MetricsSummary {
                n_trades: 12,
                sharpe,
                total_return_pct: sharpe * 5.0,
                max_drawdown_pct: 4.0,
                win_rate: 0.6,
                ..MetricsSummary::default()
            })
        }
    }

    #[tokio::test]
    async fn local_coordinate_polish_improves_numeric_threshold_on_train_window() {
        let parent = sample_strategy();
        let diff = MutationDiff {
            kind: MutationKind::Filter,
            prose: Vec::new(),
            params: Vec::new(),
            tools: ToolDiff { added: Vec::new(), removed: Vec::new() },
            filter: vec![FilterEdit {
                path: "conditions.0.rhs.numeric".into(),
                before: serde_json::json!(35.0),
                after: serde_json::json!(30.0),
            }],
            create_filter: None,
            rationale: "test".into(),
        };
        let initial = diff.apply_to(&parent);
        let scenario = sample_scenario("train");
        let (polished_diff, polished) = local_coordinate_polish(
            &StubTrainRunner,
            &parent,
            diff,
            initial,
            &scenario,
            Objective::Sharpe,
        )
        .await
        .unwrap();
        assert_eq!(polished_diff.filter[0].after, serde_json::json!(34.5));
        assert_ne!(polished, parent);
    }

    fn float_bound(path: &str, min: f64, max: f64, step: f64) -> TunableBound {
        TunableBound { path: path.into(), min: Some(min), max: Some(max), step: Some(step), kind: InputKind::Float }
    }

    #[test]
    fn enumerates_cartesian_product() {
        let values = enumerate_combinations(&[
            float_bound("a", 1.0, 2.0, 1.0),
            float_bound("b", 10.0, 30.0, 10.0),
        ], None).unwrap();
        assert_eq!(values.len(), 6);
    }

    #[test]
    fn rejects_product_over_cap_instead_of_truncating() {
        let err = enumerate_combinations(&[
            float_bound("a", 0.0, 9.0, 1.0),
            float_bound("b", 0.0, 9.0, 1.0),
        ], Some(32)).unwrap_err();
        assert!(err.to_string().contains("exceeding max_combinations=32"));
    }
}
