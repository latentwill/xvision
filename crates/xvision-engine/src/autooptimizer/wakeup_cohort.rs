//! Leak-free wakeup cohort exporter for Stage-B DSPy prompt/demonstration compilation.
//!
//! Replays cached bars chronologically with causal closed-bar features ONLY, enforces
//! strict chronological disjointness across `train < val < holdout`, guards against any
//! future/outcome keys inside `features`, and simulates mechanical close policies to
//! record net-of-fee outcomes.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::Context;
use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::SqlitePool;
use xvision_core::market::Ohlcv;
use xvision_filters::{Bar as FilterBar, IndicatorEngine, IndicatorName, IndicatorRef};

use crate::eval::bars::load_cached_bars_only;
use crate::eval::filter_hook::FilterHook;
use crate::strategies::{
    bar_granularity_for_cadence, select_entry_rule, trend_from_filter_context, ClosePolicy,
    EntryDirection, MechanisticConfig, Strategy,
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
    pub exported_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WakeupExportSummary {
    pub out_dir: String,
    pub train_count: usize,
    pub val_count: usize,
    pub holdout_count: usize,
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

fn session_allows_entry(spec: Option<&str>, ts: DateTime<Utc>) -> bool {
    let Some(spec) = spec else {
        return true;
    };
    let mut parts = spec.split('-');
    let (Ok(start), Ok(end)) = (
        parts.next().unwrap_or_default().trim().parse::<u32>(),
        parts.next().unwrap_or_default().trim().parse::<u32>(),
    ) else {
        return true;
    };
    if parts.next().is_some() || start > 24 || end > 24 || start == end {
        return true;
    }
    let h = ts.hour();
    if start < end {
        h >= start && h < end
    } else {
        h >= start || h < end
    }
}

fn simulate_mechanical_outcome(
    cfg: &MechanisticConfig,
    direction: &EntryDirection,
    bars: &[Ohlcv],
    entry_signal_idx: usize,
    split_end: DateTime<Utc>,
    fee_bps_roundtrip: f64,
) -> Option<WakeupOutcome> {
    let entry_bar = bars.get(entry_signal_idx + 1)?;
    if entry_bar.timestamp >= split_end || entry_bar.open <= 0.0 {
        return None;
    }
    let entry_price = entry_bar.open;
    let is_long = matches!(direction, EntryDirection::Long);
    let mut peak = entry_price;
    let mut exit_reason = "window_end".to_string();
    let mut exit_price = entry_bar.close;
    let mut bars_held = 1usize;

    for (offset, b) in bars.iter().enumerate().skip(entry_signal_idx + 1) {
        if b.timestamp >= split_end {
            break;
        }
        bars_held = offset - entry_signal_idx;
        if is_long {
            peak = peak.max(b.high);
        } else {
            peak = peak.min(b.low);
        }
        exit_price = b.close;

        let mark_pnl_pct = if is_long {
            (b.close - entry_price) / entry_price * 100.0
        } else {
            (entry_price - b.close) / entry_price * 100.0
        };

        let mut hit_reason: Option<&'static str> = None;
        for policy in &cfg.close_policies {
            let hit = match policy {
                ClosePolicy::StopLoss { pct } => (mark_pnl_pct <= -*pct, "stop_loss"),
                ClosePolicy::TakeProfit { pct } => (mark_pnl_pct >= *pct, "take_profit"),
                ClosePolicy::TrailingStop { pct } => {
                    let dist = *pct / 100.0;
                    let tripped = if is_long {
                        b.close <= peak * (1.0 - dist)
                    } else {
                        b.close >= peak * (1.0 + dist)
                    };
                    (tripped, "trailing_stop")
                }
                ClosePolicy::TimeExit { bars: max_bars } => (bars_held >= *max_bars as usize, "time_exit"),
                ClosePolicy::TargetPnl { .. } => (false, "target_pnl"),
            };
            if hit.0 {
                hit_reason = Some(hit.1);
                break;
            }
        }
        if let Some(reason) = hit_reason {
            exit_reason = reason.to_string();
            break;
        }
    }

    let gross_return_pct = if is_long {
        (exit_price - entry_price) / entry_price * 100.0
    } else {
        (entry_price - exit_price) / entry_price * 100.0
    };
    let net_return_pct = gross_return_pct - (fee_bps_roundtrip / 100.0);
    Some(WakeupOutcome {
        net_return_pct: round4(net_return_pct),
        gross_return_pct: round4(gross_return_pct),
        exit_reason,
        bars_held,
        won: net_return_pct > 0.0,
    })
}

/// Export leak-free `train.jsonl`, `val.jsonl`, `holdout.jsonl`, and `manifest.json`
/// directly from an ordered slice of historical OHLCV bars.
pub fn export_wakeup_cohort_from_bars(
    strategy: &Strategy,
    asset: &str,
    bars: &[Ohlcv],
    split: &WakeupSplitWindows,
    fee_bps_roundtrip: f64,
    out_dir: &Path,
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
    let mut train = Vec::new();
    let mut val = Vec::new();
    let mut holdout = Vec::new();
    let mut active_exit_until: Option<usize> = None;

    for i in 0..bars.len() {
        let bar = &bars[i];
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
        if in_position || !filter_active || !session_allows_entry(cfg.entry_session_utc.as_deref(), bar.timestamp) {
            continue;
        }

        let hist_start = i.saturating_sub(64);
        let hist_refs: Vec<&Ohlcv> = bars[hist_start..i].iter().collect();
        let trend = trend_from_filter_context(filter_ctx.as_ref(), bar.close);
        let Some(rule) = select_entry_rule(cfg, trend) else {
            continue;
        };
        let split_end = match bucket {
            SplitBucket::Train => split.train_end,
            SplitBucket::Val => split.val_end,
            SplitBucket::Holdout => split.holdout_end,
        };
        let Some(outcome) =
            simulate_mechanical_outcome(cfg, &rule.direction, bars, i, split_end, fee_bps_roundtrip)
        else {
            continue;
        };

        let features_val = build_causal_features(bar, &hist_refs, filter_ctx.as_ref());
        let features = features_val
            .as_object()
            .cloned()
            .unwrap_or_default();
        validate_causal_features(&features)?;

        let rec = WakeupRecord {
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
        };
        active_exit_until = Some(i + rec.outcome.bars_held);
        match bucket {
            SplitBucket::Train => train.push(rec),
            SplitBucket::Val => val.push(rec),
            SplitBucket::Holdout => holdout.push(rec),
        }
    }

    fs::create_dir_all(out_dir)
        .with_context(|| format!("create cohort dir {}", out_dir.display()))?;
    write_jsonl(&out_dir.join("train.jsonl"), &train)?;
    write_jsonl(&out_dir.join("val.jsonl"), &val)?;
    write_jsonl(&out_dir.join("holdout.jsonl"), &holdout)?;

    let manifest = WakeupExportManifest {
        schema_version: 1,
        strategy_id: strategy.manifest.id.clone(),
        asset: asset.to_string(),
        cadence_minutes: strategy.manifest.decision_cadence_minutes,
        fee_bps_roundtrip,
        split: split.clone(),
        train_count: train.len(),
        val_count: val.len(),
        holdout_count: holdout.len(),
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
    split.validate()?;
    let asset = strategy
        .manifest
        .asset_universe
        .first()
        .cloned()
        .unwrap_or_else(|| "BTC/USD".to_string());
    let granularity = bar_granularity_for_cadence(strategy.manifest.decision_cadence_minutes);
    // Pad 21 days before train_start for filter warmup without touching any future data.
    let fetch_start = split.train_start - Duration::days(21);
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
        })
        .collect();
    export_wakeup_cohort_from_bars(strategy, &asset, &ohlcv, split, fee_bps_roundtrip, out_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strategies::{DecisionMode, EntryRule};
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
            }],
            close_policies: vec![ClosePolicy::TimeExit { bars: 2 }],
            entry_session_utc: None,
            veto_slot: None,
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
                Ohlcv {
                    timestamp: t0 + Duration::hours(h),
                    open: c - 0.1,
                    high: c + 0.5,
                    low: c - 0.5,
                    close: c,
                    volume: 1000.0,
                }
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
}
