//! Leak-free wakeup cohort exporter for Stage-B DSPy prompt/demonstration compilation.
//!
//! Replays cached bars chronologically with causal closed-bar features ONLY, enforces
//! strict chronological disjointness across `train < val < holdout`, guards against any
//! future/outcome keys inside `features`, and simulates mechanical close policies to
//! record net-of-fee outcomes.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::SqlitePool;
use xvision_core::market::Ohlcv;
use xvision_core::trading::Direction;
use xvision_data::alpaca::MarketBar;
use xvision_filters::{Bar as FilterBar, IndicatorEngine, IndicatorName, IndicatorRef};

use crate::autooptimizer::onnx_meta::predict_onnx_p_win;
use crate::eval::bars::load_cached_bars_only;
use crate::eval::executor::backtest::{
    mechanistic_action, mechanistic_session_open, mechanistic_trend,
};
use crate::eval::executor::exit_engine::{
    compute_atr_period, compute_rolling_vol_pct, ExitEngineState, ExitSignal,
};
use crate::eval::executor::sltp::{compute_atr14, PositionRiskState, SltpTrigger};
use crate::eval::filter_hook::FilterHook;
use crate::eval::scenario::DEFAULT_WARMUP_BARS;
use crate::portfolio::{
    MarketRegime, RegimeClassification, RegimeClassifierConfig, RegimeRouterConfig,
    RegimeRouterEngine,
};
use crate::strategies::{
    bar_granularity_for_cadence, resolve_execution_decision, select_entry_rule, EntryDirection,
    ExecutionOrderKind, ExecutionPolicyConfig, MechanisticConfig, OrderUrgency, Strategy,
};

const FORBIDDEN_FEATURE_PREFIXES: &[&str] = &[
    "next_bar_open",
    "future_",
    "forward_",
    "outcome",
    "exit_",
    "target_",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WakeupSplitWindows {
    pub train_start: DateTime<Utc>,
    pub train_end: DateTime<Utc>,
    pub val_start: DateTime<Utc>,
    pub val_end: DateTime<Utc>,
    pub holdout_start: DateTime<Utc>,
    pub holdout_end: DateTime<Utc>,
}

impl WakeupSplitWindows {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.train_start >= self.train_end {
            anyhow::bail!("invalid train window: start {} >= end {}", self.train_start, self.train_end);
        }
        if self.val_start >= self.val_end {
            anyhow::bail!("invalid val window: start {} >= end {}", self.val_start, self.val_end);
        }
        if self.holdout_start >= self.holdout_end {
            anyhow::bail!(
                "invalid holdout window: start {} >= end {}",
                self.holdout_start,
                self.holdout_end
            );
        }
        if self.train_end > self.val_start {
            anyhow::bail!(
                "chronological split overlap: train_end ({}) > val_start ({})",
                self.train_end,
                self.val_start
            );
        }
        if self.val_end > self.holdout_start {
            anyhow::bail!(
                "chronological split overlap: val_end ({}) > holdout_start ({})",
                self.val_end,
                self.holdout_start
            );
        }
        Ok(())
    }

    fn bucket(&self, ts: DateTime<Utc>) -> Option<SplitBucket> {
        if ts >= self.train_start && ts < self.train_end {
            Some(SplitBucket::Train)
        } else if ts >= self.val_start && ts < self.val_end {
            Some(SplitBucket::Val)
        } else if ts >= self.holdout_start && ts < self.holdout_end {
            Some(SplitBucket::Holdout)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitBucket {
    Train,
    Val,
    Holdout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WakeupOutcome {
    pub net_return_pct: f64,
    pub gross_return_pct: f64,
    pub exit_reason: String,
    pub bars_held: usize,
    pub won: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maker_filled_legs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_exits: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WakeupRecord {
    pub strategy_id: String,
    pub asset: String,
    pub timestamp: DateTime<Utc>,
    pub direction: String,
    pub signal_name: String,
    pub features: Map<String, Value>,
    pub outcome: WakeupOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onnx_p_win: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WakeupExportManifest {
    pub schema_version: u32,
    pub strategy_id: String,
    pub asset: String,
    pub cadence_minutes: u32,
    pub fee_bps_roundtrip: f64,
    pub split: WakeupSplitWindows,
    pub train_count: usize,
    pub val_count: usize,
    pub holdout_count: usize,
    #[serde(default)]
    pub boundary_train_count: usize,
    #[serde(default)]
    pub boundary_val_count: usize,
    #[serde(default)]
    pub boundary_holdout_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onnx_model_used: Option<String>,
    pub exported_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WakeupExportSummary {
    pub out_dir: String,
    pub train_count: usize,
    pub val_count: usize,
    pub holdout_count: usize,
    #[serde(default)]
    pub boundary_train_count: usize,
    #[serde(default)]
    pub boundary_val_count: usize,
    #[serde(default)]
    pub boundary_holdout_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onnx_model_used: Option<String>,
}

/// Configuration for dual-track wakeup exporting:
/// - 100% of wakeups -> `train/val/holdout.jsonl` (ONNX tabular track)
/// - High-uncertainty / regime-transition boundary cases -> `boundary_*.jsonl` (LLM STaR/GRPO track)
#[derive(Debug, Clone)]
pub struct DualTrackExportOptions {
    pub onnx_model_path: Option<PathBuf>,
    pub boundary_low: f64,
    pub boundary_high: f64,
    pub maker_bps: f64,
    pub spread_bps: f64,
    pub regime_config: RegimeClassifierConfig,
}

impl Default for DualTrackExportOptions {
    fn default() -> Self {
        Self {
            onnx_model_path: None,
            boundary_low: 0.40,
            boundary_high: 0.60,
            maker_bps: 1.5,
            spread_bps: 4.0,
            regime_config: RegimeClassifierConfig::default(),
        }
    }
}

/// Reject any feature key matching a forbidden future/post-entry leakage prefix.
pub fn validate_causal_features(map: &Map<String, Value>) -> anyhow::Result<()> {
    fn visit(value: &Value, path: &str) -> anyhow::Result<()> {
        match value {
            Value::Object(obj) => {
                for (k, v) in obj {
                    let lower = k.trim().to_ascii_lowercase();
                    for forbidden in FORBIDDEN_FEATURE_PREFIXES {
                        if lower == *forbidden || lower.starts_with(forbidden) {
                            let full = if path.is_empty() {
                                k.clone()
                            } else {
                                format!("{path}.{k}")
                            };
                            anyhow::bail!(
                                "causal feature violation: forbidden key '{full}' matched '{forbidden}'"
                            );
                        }
                    }
                    let next = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    visit(v, &next)?;
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    visit(item, &format!("{path}[{i}]"))?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    for (k, v) in map {
        let lower = k.trim().to_ascii_lowercase();
        for forbidden in FORBIDDEN_FEATURE_PREFIXES {
            if lower == *forbidden || lower.starts_with(forbidden) {
                anyhow::bail!(
                    "causal feature violation: forbidden key '{k}' matched '{forbidden}'"
                );
            }
        }
        visit(v, k)?;
    }
    Ok(())
}

/// Build strictly causal closed-bar features shared identically between offline wakeup
/// cohort export and online Stage-B `veto_slot` backtest/live evaluation (no train/serve skew).
pub fn build_causal_features(
    bar: &Ohlcv,
    history: &[&Ohlcv],
    filter_context: Option<&Value>,
) -> Value {
    let mut map: BTreeMap<String, Value> = BTreeMap::new();
    map.insert("close".into(), serde_json::json!(round4(bar.close)));
    map.insert("volume".into(), serde_json::json!(round4(bar.volume)));
    map.insert("hour_utc".into(), serde_json::json!(bar.timestamp.hour()));
    map.insert(
        "dow_utc".into(),
        serde_json::json!(bar.timestamp.weekday().num_days_from_monday()),
    );

    if let Some(prev) = history.last() {
        if prev.close > 0.0 {
            map.insert(
                "ret_1_pct".into(),
                serde_json::json!(round4((bar.close - prev.close) / prev.close * 100.0)),
            );
        }
    }
    if history.len() >= 5 {
        let base = history[history.len() - 5].close;
        if base > 0.0 {
            map.insert(
                "ret_5_pct".into(),
                serde_json::json!(round4((bar.close - base) / base * 100.0)),
            );
        }
    }
    if history.len() >= 20 {
        let base = history[history.len() - 20].close;
        if base > 0.0 {
            map.insert(
                "ret_20_pct".into(),
                serde_json::json!(round4((bar.close - base) / base * 100.0)),
            );
        }
    }

    let rsi_ref = IndicatorRef::periodic(IndicatorName::Rsi, 14);
    let ema_ref = IndicatorRef::periodic(IndicatorName::Ema, 21);
    let atr_pct_ref = IndicatorRef::periodic(IndicatorName::AtrPct, 14);
    let refs = [&rsi_ref, &ema_ref, &atr_pct_ref];
    let mut engine = IndicatorEngine::new(refs.iter().copied());
    for h in history {
        engine.push(&FilterBar::with_timestamp(
            h.open,
            h.high,
            h.low,
            h.close,
            h.volume,
            h.timestamp,
        ));
    }
    engine.push(&FilterBar::with_timestamp(
        bar.open,
        bar.high,
        bar.low,
        bar.close,
        bar.volume,
        bar.timestamp,
    ));

    if let Some(rsi) = engine.value(&rsi_ref).filter(|v| v.is_finite()) {
        map.insert("rsi_14".into(), serde_json::json!(round4(rsi)));
    }
    if let Some(ema) = engine.value(&ema_ref).filter(|v| v.is_finite() && *v > 0.0) {
        map.insert("ema_21".into(), serde_json::json!(round4(ema)));
        map.insert(
            "ema_21_dist_pct".into(),
            serde_json::json!(round4((bar.close - ema) / ema * 100.0)),
        );
    }
    if let Some(atr_pct) = engine.value(&atr_pct_ref).filter(|v| v.is_finite()) {
        map.insert("atr_pct_14".into(), serde_json::json!(round4(atr_pct)));
    }

    // 20-bar realized return volatility (std dev of 1-bar pct returns, causal).
    if history.len() >= 20 {
        let tail = &history[history.len() - 20..];
        let mut rets = Vec::with_capacity(20);
        for pair in tail.windows(2) {
            if pair[0].close > 0.0 && pair[1].close.is_finite() {
                rets.push((pair[1].close - pair[0].close) / pair[0].close * 100.0);
            }
        }
        if let Some(last_h) = tail.last() {
            if last_h.close > 0.0 && bar.close.is_finite() {
                rets.push((bar.close - last_h.close) / last_h.close * 100.0);
            }
        }
        if rets.len() >= 2 {
            let mean = rets.iter().sum::<f64>() / (rets.len() as f64);
            let var = rets
                .iter()
                .map(|r| {
                    let d = r - mean;
                    d * d
                })
                .sum::<f64>()
                / (rets.len() as f64);
            if var.is_finite() {
                map.insert("vol_20_pct".into(), serde_json::json!(round4(var.sqrt())));
            }
        }
    }

    // 50-bar EMA trend distance (higher-timeframe causal proxy).
    if history.len() >= 50 {
        let ema50_ref = IndicatorRef::periodic(IndicatorName::Ema, 50);
        let mut ema50_eng = IndicatorEngine::new([&ema50_ref]);
        for h in history {
            ema50_eng.push(&FilterBar::with_timestamp(
                h.open,
                h.high,
                h.low,
                h.close,
                h.volume,
                h.timestamp,
            ));
        }
        ema50_eng.push(&FilterBar::with_timestamp(
            bar.open,
            bar.high,
            bar.low,
            bar.close,
            bar.volume,
            bar.timestamp,
        ));
        if let Some(ema50) = ema50_eng
            .value(&ema50_ref)
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            map.insert(
                "ema_50_dist_pct".into(),
                serde_json::json!(round4((bar.close - ema50) / ema50 * 100.0)),
            );
        }
    }

    // Causal perp microstructure snapshots when attached to the closed bar.
    for (key, opt) in [
        ("funding_rate_8h", bar.funding_rate_8h),
        ("open_interest", bar.open_interest),
        ("mark_index_basis", bar.mark_index_basis),
        ("long_short_ratio", bar.long_short_ratio),
    ] {
        if let Some(v) = opt.filter(|v| v.is_finite()) {
            map.insert(key.into(), serde_json::json!(round4(v)));
        }
    }

    if let Some(ctx) = filter_context {
        if let Some(obj) = ctx
            .get("context")
            .or(Some(ctx))
            .and_then(|v| v.as_object())
        {
            for (k, v) in obj {
                let lower = k.to_ascii_lowercase();
                if FORBIDDEN_FEATURE_PREFIXES
                    .iter()
                    .any(|p| lower == *p || lower.starts_with(p))
                {
                    continue;
                }
                if let Some(n) = v.as_f64().filter(|n| n.is_finite()) {
                    map.entry(format!("filter_{k}"))
                        .or_insert_with(|| serde_json::json!(round4(n)));
                }
            }
        }
    }

    let obj: Map<String, Value> = map.into_iter().collect();
    Value::Object(obj)
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn ohlcv_to_market_bar(bar: &Ohlcv) -> MarketBar {
    MarketBar {
        timestamp: bar.timestamp,
        open: bar.open,
        high: bar.high,
        low: bar.low,
        close: bar.close,
        volume: bar.volume,
        funding_rate_8h: bar.funding_rate_8h,
        open_interest: bar.open_interest,
        mark_price: bar.mark_price,
        mark_index_basis: bar.mark_index_basis,
        long_short_ratio: bar.long_short_ratio,
    }
}

fn regime_id(r: MarketRegime) -> u8 {
    match r {
        MarketRegime::Chop => 0,
        MarketRegime::Trend => 1,
        MarketRegime::Expansion => 2,
        MarketRegime::Crash => 3,
    }
}

/// Stamp causal 5-component Regime Router telemetry and distance-to-threshold
/// features onto a wakeup feature map (no future/outcome leakage).
pub fn stamp_regime_features(
    features: &mut Map<String, Value>,
    cfg: &RegimeClassifierConfig,
    cls: &RegimeClassification,
    is_transition: bool,
) {
    let f = &cls.features;
    if let Some(adx) = f.adx.filter(|v| v.is_finite()) {
        features.insert("regime_adx".into(), serde_json::json!(round4(adx)));
        features.insert(
            "regime_dist_trend_adx".into(),
            serde_json::json!(round4(adx - cfg.trend_adx_threshold)),
        );
    }
    if let Some(dp) = f.di_plus.filter(|v| v.is_finite()) {
        features.insert("regime_di_plus".into(), serde_json::json!(round4(dp)));
    }
    if let Some(dm) = f.di_minus.filter(|v| v.is_finite()) {
        features.insert("regime_di_minus".into(), serde_json::json!(round4(dm)));
    }
    if let Some(rv) = f.realized_vol.filter(|v| v.is_finite()) {
        features.insert("regime_realized_vol".into(), serde_json::json!(round4(rv)));
    }
    if let Some(vp) = f.realized_vol_percentile.filter(|v| v.is_finite()) {
        features.insert(
            "regime_realized_vol_percentile".into(),
            serde_json::json!(round4(vp)),
        );
        features.insert(
            "regime_dist_expansion_vol".into(),
            serde_json::json!(round4(vp - cfg.expansion_vol_percentile)),
        );
        features.insert(
            "regime_dist_crash_vol".into(),
            serde_json::json!(round4(vp - cfg.crash_vol_percentile)),
        );
    }
    if let Some(slope) = f.htf_slope.filter(|v| v.is_finite()) {
        features.insert("regime_htf_slope".into(), serde_json::json!(round4(slope)));
    }
    if f.drawdown_from_peak_pct.is_finite() {
        features.insert(
            "regime_drawdown_from_peak_pct".into(),
            serde_json::json!(round4(f.drawdown_from_peak_pct)),
        );
        features.insert(
            "regime_dist_crash_dd".into(),
            serde_json::json!(round4(cfg.crash_drawdown_pct - f.drawdown_from_peak_pct)),
        );
    }
    features.insert(
        "regime_active".into(),
        serde_json::json!(cls.active_regime.as_str()),
    );
    features.insert(
        "regime_active_id".into(),
        serde_json::json!(regime_id(cls.active_regime)),
    );
    features.insert(
        "regime_raw_id".into(),
        serde_json::json!(regime_id(cls.raw_regime)),
    );
    features.insert("regime_dwell_bars".into(), serde_json::json!(cls.dwell_bars));
    features.insert("regime_is_transition".into(), serde_json::json!(is_transition));
}

const REF_EQUITY_USD: f64 = 10_000.0;

fn next_open_within_split(
    bars: &[Ohlcv],
    trigger_idx: usize,
    split_end: DateTime<Utc>,
    fallback_close: f64,
) -> (f64, usize) {
    if let Some(next_bar) = bars.get(trigger_idx + 1) {
        if next_bar.timestamp < split_end && next_bar.open > 0.0 {
            return (next_bar.open, trigger_idx + 1);
        }
    }
    (fallback_close, trigger_idx)
}

fn leg_gross_return_pct(is_long: bool, entry_price: f64, exit_price: f64) -> f64 {
    if entry_price <= 0.0 {
        return 0.0;
    }
    if is_long {
        (exit_price - entry_price) / entry_price * 100.0
    } else {
        (entry_price - exit_price) / entry_price * 100.0
    }
}

fn resolve_leg_fill(
    exec_policy: Option<&ExecutionPolicyConfig>,
    spread_bps: f64,
    urgency: OrderUrgency,
    side_is_buy: bool,
    ref_price: f64,
    fill_bar: &Ohlcv,
    taker_half_fee_bps: f64,
    maker_bps: f64,
) -> (f64, f64, bool) {
    if let Some(ep) = exec_policy.filter(|p| p.enabled) {
        let dec = resolve_execution_decision(ep, spread_bps, urgency, side_is_buy, ref_price);
        if let (ExecutionOrderKind::MakerLimit, Some(limit_px)) = (dec.order_kind, dec.limit_price) {
            let touched = if side_is_buy {
                fill_bar.low <= limit_px
            } else {
                fill_bar.high >= limit_px
            };
            if touched || !ep.fallback_to_taker {
                return (limit_px, maker_bps, true);
            }
        }
    }
    (ref_price, taker_half_fee_bps, false)
}

fn simulate_exit_engine_outcome(
    strategy: &Strategy,
    direction: &EntryDirection,
    bars: &[Ohlcv],
    entry_signal_idx: usize,
    entry_hist: &[&Ohlcv],
    cadence_min: i64,
    split_end: DateTime<Utc>,
    fee_bps_roundtrip: f64,
    opts: &DualTrackExportOptions,
) -> Option<(WakeupOutcome, usize)> {
    let ep = strategy.exit_policy.as_ref().filter(|p| p.enabled)?;
    let entry_fill_idx = entry_signal_idx + 1;
    let entry_bar = bars.get(entry_fill_idx)?;
    if entry_bar.timestamp >= split_end || entry_bar.open <= 0.0 {
        return None;
    }
    let is_long = matches!(direction, EntryDirection::Long);
    let exec_policy = strategy.execution_policy.as_ref();
    let taker_half_fee_bps = fee_bps_roundtrip / 2.0;
    let entry_urgency = exec_policy
        .map(|p| p.entry_urgency)
        .unwrap_or(OrderUrgency::Normal);
    let (entry_price, entry_fee_bps, entry_maker) = resolve_leg_fill(
        exec_policy,
        opts.spread_bps,
        entry_urgency,
        is_long,
        entry_bar.open,
        entry_bar,
        taker_half_fee_bps,
        opts.maker_bps,
    );
    let mut maker_filled_legs: u32 = u32::from(entry_maker);

    let atr_period = ep
        .atr_trailing_stop
        .as_ref()
        .map(|a| a.atr_period)
        .unwrap_or(14);
    let entry_atr = compute_atr_period(entry_hist, atr_period);
    let dir = if is_long {
        Direction::Long
    } else {
        Direction::Short
    };
    let mut exit_state = ExitEngineState::new(dir, entry_price, entry_atr, ep.clone());

    let mut remaining_weight = 1.0_f64;
    let mut total_gross_pct = 0.0_f64;
    let mut total_exit_fee_bps = 0.0_f64;
    let mut partial_exits: u32 = 0;
    let mut exit_reason = "window_end".to_string();
    let mut last_close = entry_bar.close;
    let mut exit_bar_idx = entry_fill_idx;

    for (j, b) in bars.iter().enumerate().skip(entry_fill_idx) {
        if b.timestamp >= split_end {
            break;
        }
        last_close = b.close;
        exit_bar_idx = j;

        if cadence_min < 1440 && (b.timestamp.timestamp() / 60) % cadence_min != 0 {
            continue;
        }

        let hist_start = j.saturating_sub(atr_period.max(25) + 2);
        let hist_slice: Vec<&Ohlcv> = bars[hist_start..=j].iter().collect();
        let cur_atr = compute_atr_period(&hist_slice, atr_period);
        let cur_vol = compute_rolling_vol_pct(&hist_slice, 20);

        match exit_state.evaluate_bar(b, cur_atr, cur_vol) {
            Some(ExitSignal::PartialExit {
                close_fraction_of_remaining,
                urgency,
                trigger_price,
                ..
            }) => {
                let leg_weight = (remaining_weight * close_fraction_of_remaining).clamp(0.0, remaining_weight);
                let (ref_px, fill_bar_ref) = if let Some(tp) = trigger_price {
                    (tp, b)
                } else {
                    let (px, idx) = next_open_within_split(bars, j, split_end, b.close);
                    (px, &bars[idx])
                };
                let (fill_px, exit_fee_bps, is_maker) = resolve_leg_fill(
                    exec_policy,
                    opts.spread_bps,
                    urgency,
                    !is_long,
                    ref_px,
                    fill_bar_ref,
                    taker_half_fee_bps,
                    opts.maker_bps,
                );
                if is_maker {
                    maker_filled_legs += 1;
                }
                total_gross_pct += leg_weight * leg_gross_return_pct(is_long, entry_price, fill_px);
                total_exit_fee_bps += leg_weight * exit_fee_bps;
                remaining_weight = (remaining_weight - leg_weight).max(0.0);
                partial_exits += 1;
                if remaining_weight <= 1e-6 {
                    exit_reason = "take_profit".to_string();
                    break;
                }
            }
            Some(ExitSignal::FullExit {
                reason,
                urgency,
                trigger_price,
            }) => {
                let (ref_px, fill_bar_ref, fill_idx) = if let Some(tp) = trigger_price {
                    (tp, b, j)
                } else {
                    let (px, idx) = next_open_within_split(bars, j, split_end, b.close);
                    (px, &bars[idx], idx)
                };
                let (fill_px, exit_fee_bps, is_maker) = resolve_leg_fill(
                    exec_policy,
                    opts.spread_bps,
                    urgency,
                    !is_long,
                    ref_px,
                    fill_bar_ref,
                    taker_half_fee_bps,
                    opts.maker_bps,
                );
                if is_maker {
                    maker_filled_legs += 1;
                }
                total_gross_pct += remaining_weight * leg_gross_return_pct(is_long, entry_price, fill_px);
                total_exit_fee_bps += remaining_weight * exit_fee_bps;
                remaining_weight = 0.0;
                exit_reason = reason.to_string();
                exit_bar_idx = fill_idx;
                break;
            }
            None => {}
        }
    }

    if remaining_weight > 1e-6 {
        total_gross_pct += remaining_weight * leg_gross_return_pct(is_long, entry_price, last_close);
        total_exit_fee_bps += remaining_weight * taker_half_fee_bps;
    }

    let bars_held = (exit_state.bars_held as usize).max(1);
    let net_return_pct = total_gross_pct - ((entry_fee_bps + total_exit_fee_bps) / 100.0);
    Some((
        WakeupOutcome {
            net_return_pct: round4(net_return_pct),
            gross_return_pct: round4(total_gross_pct),
            exit_reason,
            bars_held,
            won: net_return_pct > 0.0,
            maker_filled_legs: Some(maker_filled_legs),
            partial_exits: Some(partial_exits),
        },
        exit_bar_idx,
    ))
}

fn simulate_mechanical_outcome(
    strategy: &Strategy,
    cfg: &MechanisticConfig,
    direction: &EntryDirection,
    bars: &[Ohlcv],
    entry_signal_idx: usize,
    entry_hist: &[&Ohlcv],
    cadence_min: i64,
    split_end: DateTime<Utc>,
    fee_bps_roundtrip: f64,
    opts: &DualTrackExportOptions,
) -> Option<(WakeupOutcome, usize)> {
    if strategy.exit_policy.as_ref().is_some_and(|p| p.enabled) {
        return simulate_exit_engine_outcome(
            strategy,
            direction,
            bars,
            entry_signal_idx,
            entry_hist,
            cadence_min,
            split_end,
            fee_bps_roundtrip,
            opts,
        );
    }

    let entry_fill_idx = entry_signal_idx + 1;
    let entry_bar = bars.get(entry_fill_idx)?;
    if entry_bar.timestamp >= split_end || entry_bar.open <= 0.0 {
        return None;
    }
    let entry_price = entry_bar.open;
    let is_long = matches!(direction, EntryDirection::Long);
    let qty = (REF_EQUITY_USD * strategy.risk.risk_pct_per_trade.max(0.0)) / entry_price;
    let position = if is_long { qty } else { -qty };

    let sl_atr_mult = (strategy.risk.stop_loss_atr_multiple > 0.0)
        .then_some(strategy.risk.stop_loss_atr_multiple);
    let entry_atr = sl_atr_mult.and_then(|_| compute_atr14(entry_hist));
    let mut risk_state = PositionRiskState::new(
        if is_long {
            Direction::Long
        } else {
            Direction::Short
        },
        entry_price,
        0.0,
        0.0,
        entry_atr,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        sl_atr_mult,
        None,
        None,
        None,
        None,
    );

    let mut exit_reason = "window_end".to_string();
    let mut exit_price = entry_bar.close;
    let mut exit_bar_idx = entry_fill_idx;
    let mut triggered = false;

    for (j, b) in bars.iter().enumerate().skip(entry_fill_idx) {
        if b.timestamp >= split_end {
            break;
        }
        exit_price = b.close;
        exit_bar_idx = j;

        if cadence_min < 1440 && (b.timestamp.timestamp() / 60) % cadence_min != 0 {
            continue;
        }

        if let Some(SltpTrigger::FullExit { reason }) =
            crate::eval::executor::sltp::check_and_update(&mut risk_state, b)
        {
            let (fill_price, fill_idx) = next_open_within_split(bars, j, split_end, b.close);
            exit_price = fill_price;
            exit_reason = reason.to_string();
            exit_bar_idx = fill_idx;
            triggered = true;
            break;
        }

        let mech_out = mechanistic_action(
            cfg,
            position,
            entry_price,
            b.close,
            risk_state.bars_held,
            risk_state.hwm,
            None,
            &[],
            b.timestamp,
        );
        if mech_out.action == "flat" {
            let (fill_price, fill_idx) = next_open_within_split(bars, j, split_end, b.close);
            exit_price = fill_price;
            exit_reason = mech_out
                .justification
                .strip_prefix("mechanistic ")
                .unwrap_or(&mech_out.justification)
                .to_string();
            exit_bar_idx = fill_idx;
            triggered = true;
            break;
        }
    }

    let bars_held = (risk_state.bars_held as usize).max(1);
    let _ = triggered;
    let gross_return_pct = if is_long {
        (exit_price - entry_price) / entry_price * 100.0
    } else {
        (entry_price - exit_price) / entry_price * 100.0
    };
    let net_return_pct = gross_return_pct - (fee_bps_roundtrip / 100.0);
    Some((
        WakeupOutcome {
            net_return_pct: round4(net_return_pct),
            gross_return_pct: round4(gross_return_pct),
            exit_reason,
            bars_held,
            won: net_return_pct > 0.0,
            maker_filled_legs: None,
            partial_exits: None,
        },
        exit_bar_idx,
    ))
}

fn classify_boundary_case(
    rec: &WakeupRecord,
    cls: &RegimeClassification,
    is_transition: bool,
    cfg: &RegimeClassifierConfig,
    opts: &DualTrackExportOptions,
) -> (Option<f64>, Option<String>) {
    if let Some(model_path) = opts.onnx_model_path.as_deref() {
        let feat_val = Value::Object(rec.features.clone());
        match predict_onnx_p_win(model_path, None, &rec.direction, &feat_val) {
            Ok(p_win) => {
                let p_rounded = round4(p_win);
                let in_band = p_win >= opts.boundary_low && p_win <= opts.boundary_high;
                if in_band && is_transition {
                    return (
                        Some(p_rounded),
                        Some(format!("onnx_uncertainty+regime_transition(p={p_rounded:.3})")),
                    );
                }
                if in_band {
                    return (
                        Some(p_rounded),
                        Some(format!("onnx_uncertainty(p={p_rounded:.3})")),
                    );
                }
                if is_transition {
                    return (
                        Some(p_rounded),
                        Some(format!("regime_transition(active={})", cls.active_regime.as_str())),
                    );
                }
                return (Some(p_rounded), None);
            }
            Err(err) => {
                tracing::warn!(
                    model = %model_path.display(),
                    "ONNX boundary scoring failed (falling back to regime boundary heuristic): {err}"
                );
            }
        }
    }

    if is_transition {
        return (
            None,
            Some(format!("regime_transition(active={})", cls.active_regime.as_str())),
        );
    }
    let f = &cls.features;
    if let Some(adx) = f.adx {
        if (adx - cfg.trend_adx_threshold).abs() <= 4.0 {
            return (
                None,
                Some(format!("regime_boundary_adx(adx={adx:.2})")),
            );
        }
    }
    if let Some(vp) = f.realized_vol_percentile {
        if (vp - cfg.expansion_vol_percentile).abs() <= 8.0 {
            return (
                None,
                Some(format!("regime_boundary_vol(vp={vp:.1})")),
            );
        }
    }
    if (cfg.crash_drawdown_pct - f.drawdown_from_peak_pct).abs() <= 3.0 {
        return (
            None,
            Some(format!("regime_boundary_dd(dd={:.2})", f.drawdown_from_peak_pct)),
        );
    }
    (None, None)
}

/// Export leak-free `train.jsonl`, `val.jsonl`, `holdout.jsonl`, `boundary_*.jsonl`,
/// and `manifest.json` directly from an ordered slice of historical OHLCV bars.
pub fn export_wakeup_cohort_from_bars(
    strategy: &Strategy,
    asset: &str,
    bars: &[Ohlcv],
    split: &WakeupSplitWindows,
    fee_bps_roundtrip: f64,
    out_dir: &Path,
) -> anyhow::Result<WakeupExportSummary> {
    export_wakeup_cohort_dual_track_from_bars(
        strategy,
        asset,
        bars,
        split,
        fee_bps_roundtrip,
        out_dir,
        &DualTrackExportOptions::default(),
    )
}

/// Dual-track wakeup exporter:
/// - 100% of wakeups -> `train.jsonl`, `val.jsonl`, `holdout.jsonl` (ONNX tabular track)
/// - Boundary / regime-transition cases -> `boundary_train.jsonl`, `boundary_val.jsonl`,
///   `boundary_holdout.jsonl` (LLM STaR/GRPO track).
pub fn export_wakeup_cohort_dual_track_from_bars(
    strategy: &Strategy,
    asset: &str,
    bars: &[Ohlcv],
    split: &WakeupSplitWindows,
    fee_bps_roundtrip: f64,
    out_dir: &Path,
    opts: &DualTrackExportOptions,
) -> anyhow::Result<WakeupExportSummary> {
    split.validate()?;
    let cfg = strategy.mechanistic_config.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "strategy '{}' must have mechanistic_config to export wakeup cohorts",
            strategy.manifest.id
        )
    })?;
    if cfg.entry_rules.is_empty() {
        anyhow::bail!(
            "strategy '{}' has no mechanistic entry_rules",
            strategy.manifest.id
        );
    }

    let mut filter_hook = FilterHook::new(strategy)?;
    let cadence_min = strategy.manifest.decision_cadence_minutes.max(1) as i64;
    let history_window = strategy.min_warmup_bars().max(DEFAULT_WARMUP_BARS) as usize;
    let mut train = Vec::new();
    let mut val = Vec::new();
    let mut holdout = Vec::new();
    let mut boundary_train = Vec::new();
    let mut boundary_val = Vec::new();
    let mut boundary_holdout = Vec::new();
    let mut active_exit_until: Option<usize> = None;

    let mut regime_router_cfg = RegimeRouterConfig::default();
    regime_router_cfg.classifier = opts.regime_config.clone();
    let mut regime_engine = RegimeRouterEngine::new(regime_router_cfg);
    let mut prev_active_regime: Option<MarketRegime> = None;

    for i in 0..bars.len() {
        let bar = &bars[i];
        let regime_cls = regime_engine.step(&ohlcv_to_market_bar(bar));
        let is_transition = prev_active_regime.is_some_and(|prev| prev != regime_cls.active_regime)
            || regime_cls.raw_regime != regime_cls.active_regime;
        prev_active_regime = Some(regime_cls.active_regime);

        let in_position = active_exit_until.is_some_and(|exit_idx| i <= exit_idx);
        let mut filter_active = true;
        let mut filter_ctx: Option<Value> = None;

        if let Some(hook) = filter_hook.as_mut() {
            if let Some(eval) = hook.evaluate_resampled(bar, in_position) {
                if !eval.outcome.decision.is_active() || !hook.mechanistic_ready() {
                    filter_active = false;
                } else {
                    filter_ctx = eval.trigger_context;
                }
            } else {
                filter_active = false;
            }
        }

        let Some(bucket) = split.bucket(bar.timestamp) else {
            continue;
        };
        if cadence_min < 1440 && (bar.timestamp.timestamp() / 60) % cadence_min != 0 {
            continue;
        }
        if in_position
            || !filter_active
            || !mechanistic_session_open(cfg.entry_session_utc.as_deref(), bar.timestamp)
        {
            continue;
        }

        let hist_start = i.saturating_sub(history_window);
        let hist_refs: Vec<&Ohlcv> = bars[hist_start..i].iter().collect();
        let trend = mechanistic_trend(filter_ctx.as_ref(), &hist_refs, bar.close);
        let Some(rule) = select_entry_rule(cfg, trend) else {
            continue;
        };
        let split_end = match bucket {
            SplitBucket::Train => split.train_end,
            SplitBucket::Val => split.val_end,
            SplitBucket::Holdout => split.holdout_end,
        };
        let Some((outcome, exit_bar_idx)) = simulate_mechanical_outcome(
            strategy,
            cfg,
            &rule.direction,
            bars,
            i,
            &hist_refs,
            cadence_min,
            split_end,
            fee_bps_roundtrip,
            opts,
        ) else {
            continue;
        };

        let features_val = build_causal_features(bar, &hist_refs, filter_ctx.as_ref());
        let mut features = features_val
            .as_object()
            .cloned()
            .unwrap_or_default();
        stamp_regime_features(&mut features, &opts.regime_config, &regime_cls, is_transition);
        validate_causal_features(&features)?;

        let mut rec = WakeupRecord {
            strategy_id: strategy.manifest.id.clone(),
            asset: asset.to_string(),
            timestamp: bar.timestamp,
            direction: match rule.direction {
                EntryDirection::Long => "long".to_string(),
                EntryDirection::Short => "short".to_string(),
            },
            signal_name: rule.signal_name.clone(),
            features,
            outcome,
            onnx_p_win: None,
            boundary_reason: None,
        };
        let (onnx_p_win, boundary_reason) =
            classify_boundary_case(&rec, &regime_cls, is_transition, &opts.regime_config, opts);
        rec.onnx_p_win = onnx_p_win;
        rec.boundary_reason = boundary_reason.clone();

        active_exit_until = Some(exit_bar_idx);
        match bucket {
            SplitBucket::Train => {
                if boundary_reason.is_some() {
                    boundary_train.push(rec.clone());
                }
                train.push(rec);
            }
            SplitBucket::Val => {
                if boundary_reason.is_some() {
                    boundary_val.push(rec.clone());
                }
                val.push(rec);
            }
            SplitBucket::Holdout => {
                if boundary_reason.is_some() {
                    boundary_holdout.push(rec.clone());
                }
                holdout.push(rec);
            }
        }
    }

    fs::create_dir_all(out_dir)
        .with_context(|| format!("create cohort dir {}", out_dir.display()))?;
    write_jsonl(&out_dir.join("train.jsonl"), &train)?;
    write_jsonl(&out_dir.join("val.jsonl"), &val)?;
    write_jsonl(&out_dir.join("holdout.jsonl"), &holdout)?;
    write_jsonl(&out_dir.join("boundary_train.jsonl"), &boundary_train)?;
    write_jsonl(&out_dir.join("boundary_val.jsonl"), &boundary_val)?;
    write_jsonl(&out_dir.join("boundary_holdout.jsonl"), &boundary_holdout)?;

    let onnx_model_used = opts
        .onnx_model_path
        .as_ref()
        .map(|p| p.display().to_string());
    let manifest = WakeupExportManifest {
        schema_version: 2,
        strategy_id: strategy.manifest.id.clone(),
        asset: asset.to_string(),
        cadence_minutes: strategy.manifest.decision_cadence_minutes,
        fee_bps_roundtrip,
        split: split.clone(),
        train_count: train.len(),
        val_count: val.len(),
        holdout_count: holdout.len(),
        boundary_train_count: boundary_train.len(),
        boundary_val_count: boundary_val.len(),
        boundary_holdout_count: boundary_holdout.len(),
        onnx_model_used: onnx_model_used.clone(),
        exported_at: Utc::now(),
    };
    fs::write(
        out_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest)? + "\n",
    )?;

    Ok(WakeupExportSummary {
        out_dir: out_dir.display().to_string(),
        train_count: train.len(),
        val_count: val.len(),
        holdout_count: holdout.len(),
        boundary_train_count: boundary_train.len(),
        boundary_val_count: boundary_val.len(),
        boundary_holdout_count: boundary_holdout.len(),
        onnx_model_used,
    })
}

fn write_jsonl(path: &Path, rows: &[WakeupRecord]) -> anyhow::Result<()> {
    let file = File::create(path).with_context(|| format!("create {}", path.display()))?;
    let mut writer = BufWriter::new(file);
    for row in rows {
        serde_json::to_writer(&mut writer, row)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    Ok(())
}

/// Convenience wrapper reading cached historical bars from SQLite `bars_cache`.
pub async fn export_wakeup_cohort_from_db(
    pool: &SqlitePool,
    strategy: &Strategy,
    split: &WakeupSplitWindows,
    fee_bps_roundtrip: f64,
    out_dir: &Path,
) -> anyhow::Result<WakeupExportSummary> {
    export_wakeup_cohort_dual_track_from_db(
        pool,
        strategy,
        split,
        fee_bps_roundtrip,
        out_dir,
        &DualTrackExportOptions::default(),
    )
    .await
}

/// Dual-track SQLite `bars_cache` wakeup cohort exporter.
pub async fn export_wakeup_cohort_dual_track_from_db(
    pool: &SqlitePool,
    strategy: &Strategy,
    split: &WakeupSplitWindows,
    fee_bps_roundtrip: f64,
    out_dir: &Path,
    opts: &DualTrackExportOptions,
) -> anyhow::Result<WakeupExportSummary> {
    split.validate()?;
    let asset = strategy
        .manifest
        .asset_universe
        .first()
        .cloned()
        .unwrap_or_else(|| "BTC/USD".to_string());
    let granularity = bar_granularity_for_cadence(strategy.manifest.decision_cadence_minutes);
    let history_window = strategy.min_warmup_bars().max(DEFAULT_WARMUP_BARS) as i64;
    // Pad enough history before train_start for full indicator/filter warmup without touching future data.
    let warmup_pad = Duration::seconds((granularity.seconds() as i64) * history_window)
        .max(Duration::days(21));
    let fetch_start = split.train_start - warmup_pad;
    let market_bars = load_cached_bars_only(pool, &asset, granularity, fetch_start, split.holdout_end)
        .await?;
    if market_bars.is_empty() {
        anyhow::bail!(
            "no cached bars found in bars_cache for asset '{}' ({}) between {} and {}",
            asset,
            granularity.as_alpaca_str(),
            fetch_start,
            split.holdout_end
        );
    }
    let ohlcv: Vec<Ohlcv> = market_bars
        .into_iter()
        .map(|b| Ohlcv {
            timestamp: b.timestamp,
            open: b.open,
            high: b.high,
            low: b.low,
            close: b.close,
            volume: b.volume,
            funding_rate_8h: b.funding_rate_8h,
            open_interest: b.open_interest,
            mark_price: b.mark_price,
            mark_index_basis: b.mark_index_basis,
            long_short_ratio: b.long_short_ratio,
        })
        .collect();
    export_wakeup_cohort_dual_track_from_bars(
        strategy,
        &asset,
        &ohlcv,
        split,
        fee_bps_roundtrip,
        out_dir,
        opts,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strategies::{ClosePolicy, DecisionMode, EntryRule};
    use chrono::TimeZone;

    fn sample_mech_strategy() -> Strategy {
        let mut s: Strategy = serde_json::from_value(serde_json::json!({
            "manifest": {
                "id": "01HZCOHORT000000000000000A",
                "display_name": "Cohort Exporter Test",
                "plain_summary": "Tests leak-free wakeup export.",
                "creator": "@test",
                "template": "custom",
                "regime_fit": [],
                "asset_universe": ["BTC/USD"],
                "decision_cadence_minutes": 60,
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
            }
        }))
        .unwrap();
        s.decision_mode = DecisionMode::Mechanistic;
        s.mechanistic_config = Some(MechanisticConfig {
            entry_rules: vec![EntryRule {
                signal_name: "trend_entry".into(),
                direction: EntryDirection::Long,
                conditions: None,
            }],
            close_policies: vec![ClosePolicy::TimeExit { bars: 2 }],
            entry_session_utc: None,
            veto_slot: None,
            veto_backend: None,
        });
        s
    }

    #[test]
    fn split_validation_rejects_overlap_or_inversion() {
        let t0 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let bad = WakeupSplitWindows {
            train_start: t0,
            train_end: t0 + Duration::days(10),
            val_start: t0 + Duration::days(9), // overlaps train!
            val_end: t0 + Duration::days(20),
            holdout_start: t0 + Duration::days(20),
            holdout_end: t0 + Duration::days(30),
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn validate_causal_features_blocks_future_keys() {
        let mut obj = Map::new();
        obj.insert("close".into(), serde_json::json!(100.0));
        assert!(validate_causal_features(&obj).is_ok());

        obj.insert("next_bar_open".into(), serde_json::json!(101.0));
        assert!(validate_causal_features(&obj).is_err());
    }

    #[test]
    fn exports_chronological_splits_with_zero_future_keys() {
        let strategy = sample_mech_strategy();
        let t0 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let bars: Vec<Ohlcv> = (0..120)
            .map(|h| {
                let c = 100.0 + (h as f64) * 0.5;
                Ohlcv::new(
                    t0 + Duration::hours(h),
                    c - 0.1,
                    c + 0.5,
                    c - 0.5,
                    c,
                    1000.0,
                )
            })
            .collect();
        let split = WakeupSplitWindows {
            train_start: t0 + Duration::hours(24),
            train_end: t0 + Duration::hours(60),
            val_start: t0 + Duration::hours(60),
            val_end: t0 + Duration::hours(90),
            holdout_start: t0 + Duration::hours(90),
            holdout_end: t0 + Duration::hours(120),
        };
        let tmp = tempfile::tempdir().unwrap();
        let summary = export_wakeup_cohort_from_bars(
            &strategy,
            "BTC/USD",
            &bars,
            &split,
            20.0,
            tmp.path(),
        )
        .unwrap();

        assert!(summary.train_count > 0);
        assert!(summary.val_count > 0);
        assert!(summary.holdout_count > 0);
        let train_text = fs::read_to_string(tmp.path().join("train.jsonl")).unwrap();
        assert!(!train_text.contains("next_bar_open"));
        assert!(tmp.path().join("manifest.json").exists());
    }

    #[test]
    fn outcome_exits_at_next_bar_open_not_trigger_close() {
        let mut strategy = sample_mech_strategy();
        strategy.risk.stop_loss_atr_multiple = 0.0;
        strategy.mechanistic_config = Some(MechanisticConfig {
            entry_rules: vec![EntryRule {
                signal_name: "tp_test".into(),
                direction: EntryDirection::Long,
                conditions: None,
            }],
            close_policies: vec![ClosePolicy::TakeProfit { pct: 5.0 }],
            entry_session_utc: None,
            veto_slot: None,
            veto_backend: None,
        });
        let t0 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        // Bar 0: signal bar
        // Bar 1: entry at open=100.0, close=101.0 (no TP)
        // Bar 2: close=106.0 (triggers 5% TP)
        // Bar 3: open=110.0 (actual fill price), close=110.0
        let prices = [
            (99.0, 99.0),
            (100.0, 101.0),
            (101.0, 106.0),
            (110.0, 110.0),
        ];
        let bars: Vec<Ohlcv> = prices
            .iter()
            .enumerate()
            .map(|(h, &(open, close))| {
                Ohlcv::new(
                    t0 + Duration::hours(h as i64),
                    open,
                    open.max(close),
                    open.min(close),
                    close,
                    1000.0,
                )
            })
            .collect();
        let split = WakeupSplitWindows {
            train_start: t0,
            train_end: t0 + Duration::hours(4),
            val_start: t0 + Duration::hours(4),
            val_end: t0 + Duration::hours(5),
            holdout_start: t0 + Duration::hours(5),
            holdout_end: t0 + Duration::hours(6),
        };
        let tmp = tempfile::tempdir().unwrap();
        export_wakeup_cohort_from_bars(&strategy, "BTC/USD", &bars, &split, 0.0, tmp.path()).unwrap();
        let line = fs::read_to_string(tmp.path().join("train.jsonl")).unwrap();
        let rec: WakeupRecord = serde_json::from_str(line.lines().next().unwrap()).unwrap();
        assert_eq!(rec.outcome.exit_reason, "take_profit");
        // Must fill at bar 3 open (110.0 -> +10%), NOT bar 2 close (106.0 -> +6%).
        assert!((rec.outcome.gross_return_pct - 10.0).abs() < 1e-4);
    }

    #[test]
    fn target_pnl_triggers_and_labels_target_pnl() {
        let mut strategy = sample_mech_strategy();
        strategy.risk.stop_loss_atr_multiple = 0.0;
        strategy.risk.risk_pct_per_trade = 0.1; // $1000 notional on $10k ref equity -> 10 units @ 100
        strategy.mechanistic_config = Some(MechanisticConfig {
            entry_rules: vec![EntryRule {
                signal_name: "target_pnl_test".into(),
                direction: EntryDirection::Long,
                conditions: None,
            }],
            close_policies: vec![ClosePolicy::TargetPnl { usd: 50.0 }],
            entry_session_utc: None,
            veto_slot: None,
            veto_backend: None,
        });
        let t0 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let bars = vec![
            Ohlcv::new(t0, 100.0, 100.0, 100.0, 100.0, 100.0),
            Ohlcv::new(t0 + Duration::hours(1), 100.0, 106.0, 100.0, 106.0, 100.0),
            Ohlcv::new(t0 + Duration::hours(2), 107.0, 107.0, 107.0, 107.0, 100.0),
        ];
        let split = WakeupSplitWindows {
            train_start: t0,
            train_end: t0 + Duration::hours(3),
            val_start: t0 + Duration::hours(3),
            val_end: t0 + Duration::hours(4),
            holdout_start: t0 + Duration::hours(4),
            holdout_end: t0 + Duration::hours(5),
        };
        let tmp = tempfile::tempdir().unwrap();
        export_wakeup_cohort_from_bars(&strategy, "BTC/USD", &bars, &split, 0.0, tmp.path()).unwrap();
        let line = fs::read_to_string(tmp.path().join("train.jsonl")).unwrap();
        let rec: WakeupRecord = serde_json::from_str(line.lines().next().unwrap()).unwrap();
        assert_eq!(rec.outcome.exit_reason, "target_pnl");
        assert!((rec.outcome.gross_return_pct - 7.0).abs() < 1e-4);
    }

    #[test]
    fn short_trailing_stop_ratchets_down_and_matches_mechanistic_action() {
        let mut strategy = sample_mech_strategy();
        strategy.risk.stop_loss_atr_multiple = 0.0;
        strategy.mechanistic_config = Some(MechanisticConfig {
            entry_rules: vec![EntryRule {
                signal_name: "short_trail".into(),
                direction: EntryDirection::Short,
                conditions: None,
            }],
            close_policies: vec![ClosePolicy::TrailingStop { pct: 2.0 }],
            entry_session_utc: None,
            veto_slot: None,
            veto_backend: None,
        });
        let t0 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        // Bar 0: signal
        // Bar 1: entry short @ 100.0, drops to low=90.0 (peak=90.0 -> trail level = 91.8), close=90.5
        // Bar 2: bounces to close=92.0 (>= 91.8 -> triggers trailing_stop!)
        // Bar 3: fill @ open=92.5 -> gross short return = (100 - 92.5)/100 = +7.5%
        let bars = vec![
            Ohlcv::new(t0, 100.0, 100.0, 100.0, 100.0, 100.0),
            Ohlcv::new(t0 + Duration::hours(1), 100.0, 100.0, 90.0, 90.5, 100.0),
            Ohlcv::new(t0 + Duration::hours(2), 90.5, 92.5, 90.5, 92.0, 100.0),
            Ohlcv::new(t0 + Duration::hours(3), 92.5, 93.0, 92.0, 92.5, 100.0),
        ];
        let split = WakeupSplitWindows {
            train_start: t0,
            train_end: t0 + Duration::hours(4),
            val_start: t0 + Duration::hours(4),
            val_end: t0 + Duration::hours(5),
            holdout_start: t0 + Duration::hours(5),
            holdout_end: t0 + Duration::hours(6),
        };
        let tmp = tempfile::tempdir().unwrap();
        export_wakeup_cohort_from_bars(&strategy, "BTC/USD", &bars, &split, 0.0, tmp.path()).unwrap();
        let line = fs::read_to_string(tmp.path().join("train.jsonl")).unwrap();
        let rec: WakeupRecord = serde_json::from_str(line.lines().next().unwrap()).unwrap();
        assert_eq!(rec.outcome.exit_reason, "trailing_stop");
        assert!((rec.outcome.gross_return_pct - 7.5).abs() < 1e-4);
    }

    #[test]
    fn history_window_respects_default_200_bar_warmup_not_64() {
        let mut strategy = sample_mech_strategy();
        strategy.risk.stop_loss_atr_multiple = 0.0;
        // Two rules so mechanistic_trend (EMA-21 over history_window) decides Long vs Short.
        // With >64 bars before entry (e.g., 150 rising bars after an initial flat stretch),
        // EMA-21 uses the full window rather than truncating at 64.
        let t0 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        // Verify build_causal_features + warmup window size produces valid ema_21 when >64 bars precede entry.
        let bars: Vec<Ohlcv> = (0..220)
            .map(|h| {
                let c = 100.0 + (h as f64) * 0.25;
                Ohlcv::new(
                    t0 + Duration::hours(h),
                    c,
                    c + 0.5,
                    c - 0.5,
                    c,
                    1000.0,
                )
            })
            .collect();
        let split = WakeupSplitWindows {
            train_start: t0 + Duration::hours(205),
            train_end: t0 + Duration::hours(212),
            val_start: t0 + Duration::hours(212),
            val_end: t0 + Duration::hours(216),
            holdout_start: t0 + Duration::hours(216),
            holdout_end: t0 + Duration::hours(220),
        };
        let tmp = tempfile::tempdir().unwrap();
        let summary = export_wakeup_cohort_from_bars(&strategy, "BTC/USD", &bars, &split, 0.0, tmp.path()).unwrap();
        assert!(summary.train_count > 0);
        // Also verify min_warmup_bars().max(DEFAULT_WARMUP_BARS) == 200
        assert_eq!(strategy.min_warmup_bars().max(DEFAULT_WARMUP_BARS), 200);
    }

    #[test]
    fn dual_track_exit_engine_partial_tp_and_maker_bps() {
        use crate::strategies::exit_policy::{ExitPolicyConfig, PartialTpLeg};
        use crate::strategies::execution_policy::{ExecutionPolicyConfig, ExecutionPolicyMode};

        let mut strategy = sample_mech_strategy();
        strategy.exit_policy = Some(ExitPolicyConfig {
            enabled: true,
            atr_trailing_stop: None,
            vol_adjusted_time_exit: None,
            partial_tp_legs: vec![
                PartialTpLeg {
                    label: "TP1".into(),
                    target_pct: Some(5.0),
                    target_atr_mult: None,
                    close_fraction: 0.5,
                    move_sl_to_breakeven: true,
                },
                PartialTpLeg {
                    label: "TP2".into(),
                    target_pct: Some(10.0),
                    target_atr_mult: None,
                    close_fraction: 0.5,
                    move_sl_to_breakeven: false,
                },
            ],
            hard_stop_loss_pct: Some(4.0),
            hard_stop_loss_atr_mult: None,
            opportunity_cost_min_progress_pct: None,
            opportunity_cost_check_bars: None,
        });
        strategy.execution_policy = Some(ExecutionPolicyConfig {
            enabled: true,
            mode: ExecutionPolicyMode::MakerOnly,
            maker_price_offset_bps: 0.0,
            fallback_to_taker: false,
            ..Default::default()
        });

        let t0 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let bars = vec![
            Ohlcv::new(t0, 100.0, 100.0, 100.0, 100.0, 1000.0),
            Ohlcv::new(t0 + Duration::hours(1), 100.0, 105.5, 99.5, 104.0, 1000.0), // entry + TP1 @ 105
            Ohlcv::new(t0 + Duration::hours(2), 104.0, 110.5, 103.5, 110.0, 1000.0), // TP2 @ 110
        ];
        let split = WakeupSplitWindows {
            train_start: t0,
            train_end: t0 + Duration::hours(3),
            val_start: t0 + Duration::hours(3),
            val_end: t0 + Duration::hours(4),
            holdout_start: t0 + Duration::hours(4),
            holdout_end: t0 + Duration::hours(5),
        };
        let tmp = tempfile::tempdir().unwrap();
        let opts = DualTrackExportOptions {
            maker_bps: 1.0,
            ..Default::default()
        };
        let summary = export_wakeup_cohort_dual_track_from_bars(
            &strategy,
            "BTC/USD",
            &bars,
            &split,
            35.0,
            tmp.path(),
            &opts,
        )
        .unwrap();
        assert_eq!(summary.train_count, 1);
        let line = fs::read_to_string(tmp.path().join("train.jsonl")).unwrap();
        let rec: WakeupRecord = serde_json::from_str(line.lines().next().unwrap()).unwrap();
        assert_eq!(rec.outcome.partial_exits, Some(1));
        assert_eq!(rec.outcome.maker_filled_legs, Some(3)); // entry + TP1 + TP2
        // 50% @ +5% + 50% @ +10% = +7.5% gross; maker fee = (1.0 + 1.0)/100 = 0.02% -> 7.48% net
        assert!((rec.outcome.gross_return_pct - 7.5).abs() < 1e-3);
        assert!((rec.outcome.net_return_pct - 7.48).abs() < 1e-3);
        assert!(rec.features.contains_key("regime_active"));
        assert!(rec.features.contains_key("regime_drawdown_from_peak_pct"));
        assert!(validate_causal_features(&rec.features).is_ok());
        assert!(tmp.path().join("boundary_train.jsonl").exists());
    }
}
