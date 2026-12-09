//! Per-bar filter hook for the backtest executor.
//!
//! Stage 2 of the Filter v1 plan. Stitches the engine-independent
//! [`xvision_filters::RuntimeFilter`] into a backtest's per-bar loop.
//!
//! Two responsibilities:
//!
//! 1. Adapt `xvision_core::market::Ohlcv` into the runtime's local
//!    [`xvision_filters::Bar`] reduction.
//! 2. Persist each bar's evaluation to `eval_filter_evaluations` so
//!    the "plan-touch" ledger is reconstructable post-run, and emit a
//!    matching `ProgressEvent::FilterEvaluated`.
//!
//! Construction is gated on `Strategy.activation_mode == FilterGated`
//! via [`FilterHook::new`]; for `EveryBar` strategies (the default) the
//! hook is `None` and the executor's per-bar loop short-circuits.

use chrono::{DateTime, Utc};
use sqlx::SqlitePool;
use xvision_core::market::Ohlcv;
use xvision_filters::{
    runtime::{ActivationDecision, EvalContext, FilterEvalOutcome, RuntimeFilter},
    Bar, Filter, FilterEventV1, FilterState,
};

use crate::agent::observability::ObsEmitter;
use crate::eval::progress::{send_event, ProgressEvent, ProgressTx};
use crate::strategies::Strategy;

/// Per-run filter runtime + persistence glue.
///
/// Lifetime is the eval run: built at the top of the executor's
/// `run_inner`, evaluated on every bar of the per-bar loop, dropped at
/// run end. Holds no DB connection of its own; the executor passes the
/// pool by reference on each evaluation so the hook is `Send + Sync`
/// and safe to keep alive across awaits.
pub struct FilterHook {
    filter: Filter,
    state: FilterState,
    /// Cached display name copy so a per-bar insert doesn't need to
    /// read `filter.display_name` through the borrow.
    display_name: String,
    bar_index: u64,
    /// Optional higher-timeframe aggregation state. Filter expressions are
    /// evaluated on completed bars at the filter's declared timeframe, not
    /// on period-scaled lower-timeframe approximations.
    target_timeframe_secs: Option<i64>,
    input_interval_secs: Option<i64>,
    last_input_ts: Option<DateTime<Utc>>,
    pending_bucket: Option<i64>,
    pending_bar: Option<Ohlcv>,
    /// Observability emitter for the eval run, threaded in via
    /// [`FilterHook::with_obs`].
    obs: Option<ObsEmitter>,
}

/// One per-bar evaluation result plus the public event shape persisted
/// for export/API consumers.
#[derive(Debug, Clone)]
pub struct FilterEvaluationRecord {
    pub outcome: FilterEvalOutcome,
    pub event: FilterEventV1,
    pub trigger_context: Option<serde_json::Value>,
}

fn parse_timeframe_secs(value: &str) -> Option<i64> {
    let value = value.trim().to_ascii_lowercase();
    let (number, unit) = value.split_at(value.len().saturating_sub(1));
    let amount = number.parse::<i64>().ok()?;
    match unit {
        "m" => Some(amount * 60),
        "h" => Some(amount * 3_600),
        "d" => Some(amount * 86_400),
        _ => None,
    }
}

fn aggregate_bar(target: &mut Ohlcv, next: &Ohlcv) {
    target.high = target.high.max(next.high);
    target.low = target.low.min(next.low);
    target.close = next.close;
    target.volume += next.volume;
    if next.funding_rate_8h.is_some() {
        target.funding_rate_8h = next.funding_rate_8h;
    }
    if next.open_interest.is_some() {
        target.open_interest = next.open_interest;
    }
    if next.mark_price.is_some() {
        target.mark_price = next.mark_price;
    }
    if next.mark_index_basis.is_some() {
        target.mark_index_basis = next.mark_index_basis;
    }
    if next.long_short_ratio.is_some() {
        target.long_short_ratio = next.long_short_ratio;
    }
}

fn ohlcv_to_filter_bar(bar: &Ohlcv) -> Bar {
    let mut local = Bar::with_timestamp(bar.open, bar.high, bar.low, bar.close, bar.volume, bar.timestamp);
    local.funding_rate = bar.funding_rate_8h;
    local.open_interest = bar.open_interest;
    local.mark_price = bar.mark_price;
    local.mark_index_basis = bar.mark_index_basis;
    local.long_short_ratio = bar.long_short_ratio;
    local
}

struct BarResampler {
    target_timeframe_secs: Option<i64>,
    input_interval_secs: Option<i64>,
    last_input_ts: Option<DateTime<Utc>>,
    pending_bucket: Option<i64>,
    pending_bar: Option<Ohlcv>,
}

impl BarResampler {
    fn new(timeframe: &str) -> Self {
        Self {
            target_timeframe_secs: parse_timeframe_secs(timeframe),
            input_interval_secs: None,
            last_input_ts: None,
            pending_bucket: None,
            pending_bar: None,
        }
    }

    /// Push a base bar; returns `Some(bar_to_evaluate)` when a completed bar
    /// at the target timeframe is ready (`Cow::Borrowed` when no resampling
    /// is needed, `Cow::Owned` when a pending HTF bucket closed).
    fn push<'a>(&mut self, bar: &'a Ohlcv) -> Option<std::borrow::Cow<'a, Ohlcv>> {
        let Some(target_secs) = self.target_timeframe_secs else {
            return Some(std::borrow::Cow::Borrowed(bar));
        };
        if let Some(previous) = self.last_input_ts {
            let delta = bar.timestamp.timestamp() - previous.timestamp();
            if delta > 0 {
                self.input_interval_secs = Some(delta);
            }
        }
        self.last_input_ts = Some(bar.timestamp);
        let Some(input_secs) = self.input_interval_secs else {
            self.pending_bar = Some(bar.clone());
            return None;
        };
        if target_secs <= input_secs {
            return Some(std::borrow::Cow::Borrowed(bar));
        }
        let bucket = timeframe_bucket(bar.timestamp, target_secs);
        match (self.pending_bucket, self.pending_bar.as_mut()) {
            (Some(pending_bucket), Some(pending)) if pending_bucket == bucket => {
                aggregate_bar(pending, bar);
                None
            }
            (None, Some(pending)) => {
                self.pending_bucket = Some(bucket);
                aggregate_bar(pending, bar);
                None
            }
            (Some(_), Some(_)) => {
                let completed = self.pending_bar.take().expect("pending bar");
                self.pending_bucket = Some(bucket);
                self.pending_bar = Some(bar.clone());
                Some(std::borrow::Cow::Owned(completed))
            }
            _ => {
                self.pending_bucket = Some(bucket);
                self.pending_bar = Some(bar.clone());
                None
            }
        }
    }
}
fn timeframe_bucket(timestamp: DateTime<Utc>, target_secs: i64) -> i64 {
    timestamp.timestamp().div_euclid(target_secs)
}

impl FilterHook {
    /// Returns `Some` only when `strategy.activation_mode == FilterGated`
    /// AND `strategy.filter` is present. Returns `None` for `EveryBar`
    /// strategies (the default) — the executor's loop should treat
    /// `None` as "no gating, run pipeline on every bar as before".
    ///
    /// `CompiledRules` is rejected with an error — that mode is reserved
    /// for v1.5 and the runtime cannot honor it.
    pub fn new(strategy: &Strategy) -> anyhow::Result<Option<Self>> {
        use xvision_filters::ActivationMode;
        match strategy.activation_mode {
            ActivationMode::EveryBar => Ok(None),
            ActivationMode::CompiledRules => Err(anyhow::anyhow!(
                "E_FILTER_ACTIVATION_MODE_NOT_IMPL: `CompiledRules` activation mode is reserved for v1.5"
            )),
            ActivationMode::FilterGated => {
                let filter = strategy.filter.as_ref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "E_FILTER_GATED_WITHOUT_FILTER: strategy.activation_mode = FilterGated but strategy.filter is None"
                    )
                })?;
                // Validate once at run start; surfaces parse errors clearly.
                xvision_filters::validate(filter)?;
                let state = FilterState::new(filter);
                let display_name = filter.display_name.clone();
                Ok(Some(Self {
                    filter: filter.clone(),
                    state,
                    display_name,
                    bar_index: 0,
                    last_input_ts: None,
                    input_interval_secs: None,
                    target_timeframe_secs: parse_timeframe_secs(filter.timeframe.as_str()),
                    pending_bucket: None,
                    pending_bar: None,
                    obs: None,
                }))
            }
        }
    }

    /// Attach the eval run's [`ObsEmitter`] so a filter trip emits a
    /// `filter_fired` engine event onto the observability bus. The
    /// executor wires this from its own `obs_emitter` at hook-build
    /// time. Passing `None` (or never calling this) keeps the hook on
    /// the legacy table-only path. Builder style mirrors the rest of
    /// the obs surface (`with_observability`, `with_retention`).
    /// Evaluate a base-timeframe bar, aggregating into the filter timeframe
    /// when the filter declares a higher timeframe. Returns `None` until a
    /// complete target bar is available.
    pub fn evaluate_resampled(&mut self, bar: &Ohlcv, in_position: bool) -> Option<FilterEvaluationRecord> {
        let Some(target_secs) = self.target_timeframe_secs else {
            return Some(self.evaluate(bar, in_position));
        };
        if let Some(previous) = self.last_input_ts {
            let delta = bar.timestamp.timestamp() - previous.timestamp();
            if delta > 0 {
                self.input_interval_secs = Some(delta);
            }
        }
        self.last_input_ts = Some(bar.timestamp);
        let Some(input_secs) = self.input_interval_secs else {
            self.pending_bar = Some(bar.clone());
            return None;
        };
        if target_secs <= input_secs {
            return Some(self.evaluate(bar, in_position));
        }
        let bucket = timeframe_bucket(bar.timestamp, target_secs);
        match (self.pending_bucket, self.pending_bar.as_mut()) {
            (Some(pending_bucket), Some(pending)) if pending_bucket == bucket => {
                aggregate_bar(pending, bar);
                None
            }
            (None, Some(pending)) => {
                self.pending_bucket = Some(bucket);
                aggregate_bar(pending, bar);
                None
            }
            (Some(_), Some(_)) => {
                let completed = self.pending_bar.take().expect("pending bar");
                self.pending_bucket = Some(bucket);
                self.pending_bar = Some(bar.clone());
                Some(self.evaluate(&completed, in_position))
            }
            _ => {
                self.pending_bucket = Some(bucket);
                self.pending_bar = Some(bar.clone());
                None
            }
        }
    }
    /// Seed indicator and higher-timeframe aggregation state with bars that
    /// precede the tradable decision window. Warmup evaluations are not
    /// persisted or emitted; they only establish the causal filter state.
    pub fn seed_warmup(&mut self, bars: &[Ohlcv]) {
        for bar in bars {
            let _ = self.evaluate_resampled(bar, false);
        }
    }

    /// Mechanistic strategies use the offline optimizer's fixed 50-bucket
    /// warmup, independent of indicator-specific runtime warmup.
    pub fn mechanistic_ready(&self) -> bool {
        self.bar_index >= 50
    }
    pub fn with_obs(mut self, obs: Option<ObsEmitter>) -> Self {
        self.obs = obs;
        self
    }

    /// Evaluate one bar. Returns the outcome so the executor can decide
    /// whether to skip the agent pipeline.
    pub fn evaluate(&mut self, bar: &Ohlcv, in_position: bool) -> FilterEvaluationRecord {
        let runtime = RuntimeFilter::from_validated(&self.filter);
        let local_bar = ohlcv_to_filter_bar(bar);
        let ctx = EvalContext {
            ts: bar.timestamp,
            in_position,
        };
        let outcome = runtime.evaluate(&mut self.state, &local_bar, ctx);
        let event = FilterEventV1::from_outcome(
            self.filter.id.clone(),
            bar.timestamp,
            &outcome,
            self.state.indicator_snapshot(&self.filter),
        );
        let trigger_context = outcome
            .decision
            .is_active()
            .then(|| self.build_trigger_context(&event.indicator_snapshot))
            .flatten();
        self.bar_index += 1;
        FilterEvaluationRecord {
            outcome,
            event,
            trigger_context,
        }
    }

    fn build_trigger_context(
        &self,
        indicator_snapshot: &std::collections::BTreeMap<String, f64>,
    ) -> Option<serde_json::Value> {
        let context = self
            .filter
            .fire
            .as_ref()
            .map(|fire| {
                fire.context
                    .iter()
                    .filter_map(|indicator| {
                        let token = indicator.to_string();
                        indicator_snapshot
                            .get(&token)
                            .map(|value| (token, serde_json::json!(value)))
                    })
                    .collect::<serde_json::Map<_, _>>()
            })
            .filter(|values| !values.is_empty())
            .unwrap_or_else(|| {
                indicator_snapshot
                    .iter()
                    .map(|(key, value)| (key.clone(), serde_json::json!(value)))
                    .collect()
            });
        let fire = self.filter.fire.as_ref();
        Some(serde_json::json!({
            "reason": fire.map(|value| value.reason.clone()),
            "priority": fire.map(|value| value.priority),
            "tags": fire.map(|value| value.tags.clone()).unwrap_or_default(),
            "context": context,
        }))
    }

    /// Persist a row to `eval_filter_evaluations` and emit the matching
    /// `ProgressEvent::FilterEvaluated`. Called once per bar after
    /// [`Self::evaluate`].
    pub async fn record(
        &self,
        pool: &SqlitePool,
        progress_tx: Option<&ProgressTx>,
        run_id: &str,
        ts: DateTime<Utc>,
        evaluation: &FilterEvaluationRecord,
    ) -> anyhow::Result<()> {
        let outcome = &evaluation.outcome;
        let decision_json = serde_json::to_string(&outcome.decision)?;
        let event_json = serde_json::to_string(&evaluation.event)?;
        let conditions_json = serde_json::to_string(
            &outcome
                .conditions_passed
                .iter()
                .map(|c| c.passed)
                .collect::<Vec<_>>(),
        )?;
        let in_warmup = matches!(outcome.decision, ActivationDecision::Warming { .. }) as i64;
        let in_cooldown = matches!(outcome.decision, ActivationDecision::Cooldown { .. }) as i64;
        let wakeups_today: i64 = match outcome.decision {
            ActivationDecision::CappedForDay { wakeups_today } => wakeups_today as i64,
            _ => self.state.wakeups_on(ts) as i64,
        };
        let bar_index_i = (self.bar_index.saturating_sub(1)) as i64;

        sqlx::query(
            "INSERT INTO eval_filter_evaluations \
             (run_id, bar_index, ts, filter_id, filter_display_name, \
              decision_tag, decision_json, conditions_passed, tree_true, \
              in_warmup, in_cooldown, wakeups_today, filter_event_json) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(run_id)
        .bind(bar_index_i)
        .bind(ts.to_rfc3339())
        .bind(self.filter.id.as_str())
        .bind(&self.display_name)
        .bind(outcome.decision.tag())
        .bind(&decision_json)
        .bind(&conditions_json)
        .bind(outcome.tree_true as i64)
        .bind(in_warmup)
        .bind(in_cooldown)
        .bind(wakeups_today)
        .bind(&event_json)
        .execute(pool)
        .await?;

        if let Some(tx) = progress_tx {
            send_event(
                tx,
                ProgressEvent::FilterEvaluated {
                    run_id: run_id.to_string(),
                    bar_index: self.bar_index.saturating_sub(1),
                    ts,
                    decision_tag: outcome.decision.tag().to_string(),
                    conditions_passed: outcome.conditions_passed.iter().map(|c| c.passed).collect(),
                    tree_true: outcome.tree_true,
                    trip: outcome.decision.is_trip(),
                },
            );
        }

        // trace-obs WS-6: surface the deterministic FIRE/wake on the
        // observability bus IN ADDITION to the ledger row + ProgressEvent
        // above, so the trace dock renders a filter firing like any other
        // engine action. Emit ONLY on a trip — the `eval_filter_evaluations`
        // table already carries per-bar detail, so a bus event every bar
        // would be noise. Run-scoped (`span_id = None`) to match the other
        // bar-level engine events the executor emits (early_stop_triggered,
        // risk_veto, …). No-op when no emitter is wired.
        if outcome.decision.is_trip() {
            self.emit_bus_trip(bar_index_i, outcome.decision.tag()).await;
        }

        Ok(())
    }

    /// Emit `filter_fired` onto the observability bus for a tripped bar without
    /// writing a duplicate `eval_filter_evaluations` row (used for secondary
    /// assets in multi-asset runs).
    pub async fn emit_bus_trip(&self, bar_index_i: i64, outcome_tag: &str) {
        if let Some(obs) = self.obs.as_ref() {
            let reason = self
                .filter
                .fire
                .as_ref()
                .map(|f| serde_json::Value::String(f.reason.clone()))
                .unwrap_or(serde_json::Value::Null);
            let payload = serde_json::json!({
                "filter_id": self.filter.id.as_str(),
                "rule": self.display_name,
                "decision_index": bar_index_i,
                "outcome": outcome_tag,
                "reason": reason,
            });
            obs.emit_engine_event("filter_fired", None, Some(payload.to_string()))
                .await;
        }
    }
}

/// Per-bar evaluation result for decoupled `EntryRule` and `ClosePolicy::SignalExit`
/// condition trees on a mechanistic strategy.
#[derive(Debug, Clone, Default)]
pub struct MechanisticRuleSignals {
    /// Indices into `MechanisticConfig.entry_rules` whose `conditions` evaluated active.
    pub entry_triggered: Vec<usize>,
    /// Indices into `MechanisticConfig.close_policies` whose `SignalExit.conditions`
    /// evaluated active.
    pub exit_triggered: Vec<usize>,
    /// True if at least one `EntryRule` defines its own `ConditionTree`.
    pub has_entry_trees: bool,
    /// True if at least one `ClosePolicy::SignalExit` defines its own `ConditionTree`.
    pub has_exit_trees: bool,
}

struct CompiledRuleTree {
    index: usize,
    filter: Filter,
    state: FilterState,
}

/// Evaluates per-rule `Option<ConditionTree>` trees attached to
/// `EntryRule`s and `ClosePolicy::SignalExit`s alongside `FilterHook`.
pub struct MechanisticRuleEvaluator {
    entry_trees: Vec<CompiledRuleTree>,
    exit_trees: Vec<CompiledRuleTree>,
    resampler: BarResampler,
}

impl MechanisticRuleEvaluator {
    pub fn new(strategy: &Strategy) -> anyhow::Result<Option<Self>> {
        use crate::strategies::{ClosePolicy, DecisionMode};
        use xvision_filters::{
            AgentContextTemplateId, FilterId, FilterStatus, ScanCadence, StrategyId, Symbol,
            Timeframe, WakeInPosition, DEFAULT_AGENT_CONTEXT_TEMPLATE,
        };

        if strategy.decision_mode != DecisionMode::Mechanistic {
            return Ok(None);
        }
        let Some(cfg) = strategy.mechanistic_config.as_ref() else {
            return Ok(None);
        };
        if !cfg.has_rule_conditions() {
            return Ok(None);
        }

        let timeframe = strategy
            .filter
            .as_ref()
            .map(|f| f.timeframe.clone())
            .unwrap_or_else(|| Timeframe::new("1m"));
        let asset_scope = strategy
            .filter
            .as_ref()
            .map(|f| f.asset_scope.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| vec![Symbol::new("BTC/USD")]);

        let build_compiled = |index: usize, name: &str, tree: xvision_filters::ConditionTree| -> anyhow::Result<CompiledRuleTree> {
            let filter = Filter {
                id: FilterId::new(format!("mech_{name}_{index}")),
                strategy_id: StrategyId::new(strategy.manifest.id.clone()),
                display_name: name.to_string(),
                description: None,
                status: FilterStatus::Active,
                asset_scope: asset_scope.clone(),
                timeframe: timeframe.clone(),
                scan_cadence: ScanCadence::BarClose,
                conditions: tree,
                fire: None,
                cooldown_bars: 0,
                max_wakeups_per_day: None,
                wake_when_in_position: WakeInPosition::Always,
                agent_context_template: AgentContextTemplateId::new(DEFAULT_AGENT_CONTEXT_TEMPLATE),
            };
            xvision_filters::validate(&filter)?;
            let state = FilterState::new(&filter);
            Ok(CompiledRuleTree {
                index,
                filter,
                state,
            })
        };

        let mut entry_trees = Vec::new();
        for (idx, rule) in cfg.entry_rules.iter().enumerate() {
            if let Some(tree) = &rule.conditions {
                entry_trees.push(build_compiled(idx, &rule.signal_name, tree.clone())?);
            }
        }

        let mut exit_trees = Vec::new();
        for (idx, policy) in cfg.close_policies.iter().enumerate() {
            if let ClosePolicy::SignalExit {
                conditions: Some(tree),
                ..
            } = policy
            {
                exit_trees.push(build_compiled(idx, "signal_exit", tree.clone())?);
            }
        }

        let resampler = BarResampler::new(timeframe.as_str());
        Ok(Some(Self {
            entry_trees,
            exit_trees,
            resampler,
        }))
    }

    pub fn seed_warmup(&mut self, bars: &[Ohlcv]) {
        for bar in bars {
            let _ = self.evaluate_resampled(bar, false);
        }
    }

    pub fn evaluate_resampled(
        &mut self,
        bar: &Ohlcv,
        in_position: bool,
    ) -> Option<MechanisticRuleSignals> {
        let ready = self.resampler.push(bar)?;
        Some(self.evaluate(ready.as_ref(), in_position))
    }

    pub fn evaluate(&mut self, bar: &Ohlcv, in_position: bool) -> MechanisticRuleSignals {
        let local_bar = ohlcv_to_filter_bar(bar);
        let ctx = EvalContext {
            ts: bar.timestamp,
            in_position,
        };
        let mut entry_triggered = Vec::new();
        for item in &mut self.entry_trees {
            let rt = RuntimeFilter::from_validated(&item.filter);
            let outcome = rt.evaluate(&mut item.state, &local_bar, ctx);
            if outcome.decision.is_active() {
                entry_triggered.push(item.index);
            }
        }
        let mut exit_triggered = Vec::new();
        for item in &mut self.exit_trees {
            let rt = RuntimeFilter::from_validated(&item.filter);
            let outcome = rt.evaluate(&mut item.state, &local_bar, ctx);
            if outcome.decision.is_active() {
                exit_triggered.push(item.index);
            }
        }
        MechanisticRuleSignals {
            entry_triggered,
            exit_triggered,
            has_entry_trees: !self.entry_trees.is_empty(),
            has_exit_trees: !self.exit_trees.is_empty(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn bar(minute: i64, open: f64, high: f64, low: f64, close: f64, volume: f64) -> Ohlcv {
        Ohlcv {
            timestamp: Utc.timestamp_opt(minute * 60, 0).single().unwrap(),
            open,
            high,
            low,
            close,
            volume,
            ..Default::default()
        }
    }

    #[test]
    fn timeframe_parser_supports_target_units() {
        assert_eq!(parse_timeframe_secs("1h"), Some(3_600));
        assert_eq!(parse_timeframe_secs("5m"), Some(300));
        assert_eq!(parse_timeframe_secs("bad"), None);
    }

    #[test]
    fn aggregate_bar_preserves_ohlcv_semantics() {
        let mut aggregate = bar(0, 100.0, 105.0, 99.0, 103.0, 10.0);
        aggregate_bar(&mut aggregate, &bar(5, 103.0, 108.0, 101.0, 106.0, 12.0));
        assert_eq!(aggregate.open, 100.0);
        assert_eq!(aggregate.high, 108.0);
        assert_eq!(aggregate.low, 99.0);
        assert_eq!(aggregate.close, 106.0);
        assert_eq!(aggregate.volume, 22.0);
    }

    #[test]
    fn hourly_buckets_are_utc_clock_anchored() {
        let hour = 3_600;
        let at_midnight = Utc.timestamp_opt(0, 0).single().unwrap();
        let before_one = Utc.timestamp_opt(55 * 60, 0).single().unwrap();
        let at_one = Utc.timestamp_opt(3_600, 0).single().unwrap();
        assert_eq!(timeframe_bucket(at_midnight, hour), 0);
        assert_eq!(timeframe_bucket(before_one, hour), 0);
        assert_eq!(timeframe_bucket(at_one, hour), 1);
    }

    fn test_strategy() -> Strategy {
        use crate::strategies::manifest::PublicManifest;
        use crate::strategies::risk::RiskPreset;
        use xvision_filters::ActivationMode;
        Strategy {
            manifest: PublicManifest {
                id: "01MECHTEST0000000000000000".into(),
                display_name: "mech test".into(),
                plain_summary: "test".into(),
                creator: "@test".into(),
                template: "mean_reversion".into(),
                regime_fit: vec![],
                asset_universe: vec!["BTC/USD".into()],
                decision_cadence_minutes: 5,
                attested_with: vec![],
                required_tools: vec![],
                risk_preset_or_config: "balanced".into(),
                published_at: None,
                min_warmup_bars: None,
                color: None,
                execution_mode: Default::default(),
                capital_mode: Default::default(),
                timeframe_requirements: Default::default(),
            },
            hypothesis: None,
            agents: Vec::new(),
            pipeline: Default::default(),
            regime_slot: None,
            trader_slot: None,
            risk: RiskPreset::Balanced.expand(),
            activation_mode: ActivationMode::EveryBar,
            filter: None,
            acknowledge_no_filter: false,
            decision_mode: Default::default(),
            mechanistic_config: None,
            briefing_indicators: Vec::new(),
            tunable_bounds: Vec::new(),
            exit_policy: None,
            execution_policy: None,
        }
    }

    #[test]
    fn decoupled_entry_and_signal_exit_trees_drive_mechanistic_action() {
        use crate::eval::executor::backtest::mechanistic_action_with_signals;
        use crate::strategies::{
            ClosePolicy, DecisionMode, EntryDirection, EntryRule, MechanisticConfig, Strategy,
        };
        use xvision_filters::{Condition, ConditionItem, ConditionTree, IndicatorRef, Operand, Operator};

        let cond = |lhs: &str, op: Operator, rhs: f64| {
            ConditionTree::All(vec![ConditionItem::Leaf(Condition {
                lhs: Operand::Indicator(IndicatorRef::parse_dsl(lhs).unwrap()),
                op,
                rhs: Operand::Numeric(rhs),
            })])
        };

        let cfg = MechanisticConfig {
            entry_rules: vec![
                EntryRule {
                    signal_name: "long_breakout".into(),
                    direction: EntryDirection::Long,
                    conditions: Some(cond("close", Operator::Gt, 110.0)),
                },
                EntryRule {
                    signal_name: "short_flush".into(),
                    direction: EntryDirection::Short,
                    conditions: Some(cond("close", Operator::Lt, 90.0)),
                },
            ],
            close_policies: vec![
                ClosePolicy::SignalExit {
                    conditions: Some(cond("close", Operator::Lt, 105.0)),
                    direction: Some(EntryDirection::Long),
                },
                ClosePolicy::SignalExit {
                    conditions: Some(cond("close", Operator::Gt, 95.0)),
                    direction: Some(EntryDirection::Short),
                },
            ],
            entry_session_utc: None,
            veto_slot: None,
            ..Default::default()
        };

        let mut strategy = test_strategy();
        strategy.decision_mode = DecisionMode::Mechanistic;
        strategy.mechanistic_config = Some(cfg.clone());

        let mut eval = MechanisticRuleEvaluator::new(&strategy)
            .expect("valid strategy")
            .expect("rule evaluator must be constructed");

        // Neutral bar (close=100): neither Long (>110) nor Short (<90) fires -> hold.
        let b_mid = bar(0, 100.0, 101.0, 99.0, 100.0, 10.0);
        let sig = eval.evaluate(&b_mid, false);
        let out = mechanistic_action_with_signals(
            &cfg, 0.0, 0.0, 100.0, 0, 0.0, None, &[], b_mid.timestamp, Some(&sig),
        );
        assert_eq!(out.action, "hold");
        assert_eq!(out.justification, "mechanistic: no entry condition matched");

        // Long entry bar (close=115 > 110) -> long_open.
        let b_long = bar(1, 110.0, 116.0, 109.0, 115.0, 10.0);
        let sig = eval.evaluate(&b_long, false);
        let out = mechanistic_action_with_signals(
            &cfg, 0.0, 0.0, 115.0, 0, 0.0, None, &[], b_long.timestamp, Some(&sig),
        );
        assert_eq!(out.action, "long_open");

        // In Long position, close=106 triggers Short SignalExit (>95) only, NOT Long SignalExit (<105) -> hold.
        let b_hold_long = bar(2, 106.0, 107.0, 105.5, 106.0, 10.0);
        let sig = eval.evaluate(&b_hold_long, true);
        let out = mechanistic_action_with_signals(
            &cfg, 1.0, 115.0, 106.0, 1, 115.0, None, &[], b_hold_long.timestamp, Some(&sig),
        );
        assert_eq!(out.action, "hold");

        // In Long position, close=103 (<105) triggers Long SignalExit -> flat.
        let b_exit_long = bar(3, 104.0, 105.0, 102.0, 103.0, 10.0);
        let sig = eval.evaluate(&b_exit_long, true);
        let out = mechanistic_action_with_signals(
            &cfg, 1.0, 115.0, 103.0, 2, 115.0, None, &[], b_exit_long.timestamp, Some(&sig),
        );
        assert_eq!(out.action, "flat");
        assert_eq!(out.justification, "mechanistic signal_exit");

        // Short entry bar (close=85 < 90) -> short_open, then close=96 (>95) exits Short -> flat.
        let b_short = bar(4, 88.0, 89.0, 84.0, 85.0, 10.0);
        let sig = eval.evaluate(&b_short, false);
        let out = mechanistic_action_with_signals(
            &cfg, 0.0, 0.0, 85.0, 0, 0.0, None, &[], b_short.timestamp, Some(&sig),
        );
        assert_eq!(out.action, "short_open");

        let b_exit_short = bar(5, 95.0, 97.0, 94.0, 96.0, 10.0);
        let sig = eval.evaluate(&b_exit_short, true);
        let out = mechanistic_action_with_signals(
            &cfg, -1.0, 85.0, 96.0, 1, 85.0, None, &[], b_exit_short.timestamp, Some(&sig),
        );
        assert_eq!(out.action, "flat");
    }

    #[test]
    fn filter_hook_and_perps_context_wire_bar_perps_fields() {
        use crate::eval::executor::backtest::PerpsContext;
        use xvision_filters::{
            ActivationMode, AgentContextTemplateId, Condition, ConditionItem, ConditionTree, Filter,
            FilterId, FilterStatus, IndicatorRef, Operand, Operator, ScanCadence, StrategyId, Symbol,
            Timeframe, WakeInPosition, DEFAULT_AGENT_CONTEXT_TEMPLATE,
        };

        let mut strategy = test_strategy();
        strategy.activation_mode = ActivationMode::FilterGated;
        strategy.filter = Some(Filter {
            id: FilterId::new("f_perps"),
            strategy_id: StrategyId::new(strategy.manifest.id.clone()),
            display_name: "funding_flush".into(),
            description: None,
            status: FilterStatus::Active,
            asset_scope: vec![Symbol::new("BTC/USD")],
            timeframe: Timeframe::new("1m"),
            scan_cadence: ScanCadence::BarClose,
            conditions: ConditionTree::All(vec![
                ConditionItem::Leaf(Condition {
                    lhs: Operand::Indicator(IndicatorRef::parse_dsl("funding_rate").unwrap()),
                    op: Operator::Lt,
                    rhs: Operand::Numeric(-0.0005),
                }),
                ConditionItem::Leaf(Condition {
                    lhs: Operand::Indicator(IndicatorRef::parse_dsl("mark_index_basis").unwrap()),
                    op: Operator::Lt,
                    rhs: Operand::Numeric(-0.001),
                }),
            ]),
            fire: None,
            cooldown_bars: 0,
            max_wakeups_per_day: None,
            wake_when_in_position: WakeInPosition::Always,
            agent_context_template: AgentContextTemplateId::new(DEFAULT_AGENT_CONTEXT_TEMPLATE),
        });

        let mut hook = FilterHook::new(&strategy).unwrap().expect("filter hook");
        let mut ohlcv = bar(0, 50_000.0, 50_100.0, 49_900.0, 50_000.0, 100.0);
        ohlcv.funding_rate_8h = Some(-0.0008);
        ohlcv.open_interest = Some(250_000_000.0);
        ohlcv.mark_price = Some(49_900.0);
        ohlcv.mark_index_basis = Some(-0.002);

        let rec = hook.evaluate(&ohlcv, false);
        assert!(rec.outcome.decision.is_trip());

        let ctx = PerpsContext::from_ohlcv(&ohlcv);
        assert_eq!(ctx.funding_rate, Some(-0.0008));
        assert_eq!(ctx.open_interest, Some(250_000_000.0));
        assert_eq!(ctx.mark_index_basis, Some(-0.002));
    }
}
