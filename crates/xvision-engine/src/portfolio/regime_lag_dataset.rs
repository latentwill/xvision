//! Regime-Lag & Boundary Dataset Generator for Qwen4 Regime-Boundary Critic training.
//!
//! Runs the deterministic 5-component `RegimeRouterEngine` causally over historical
//! bars, then computes post-hoc forward metrics (`24h-72h` horizon) to identify
//! structural inflection points where dwell hysteresis or static thresholds lagged
//! (e.g. missed crash bypass, chop whipsaw false trend, missed expansion breakout).
//!
//! Strictly separates `causal_features` (validated via `validate_causal_features`
//! with zero future leakage) from post-hoc `hindsight` metrics used as training
//! targets and teacher distillation labels.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::Context;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::SqlitePool;
use xvision_data::alpaca::{BarGranularity, MarketBar};

use crate::autooptimizer::wakeup_cohort::{stamp_regime_features, validate_causal_features};
use crate::eval::bars::load_cached_bars_only;
use crate::portfolio::regime_router::{
    MarketRegime, RegimeClassification, RegimeClassifierConfig, RegimeRouterConfig,
    RegimeRouterEngine,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegimeLagConfig {
    #[serde(default)]
    pub classifier: RegimeClassifierConfig,
    /// Post-hoc evaluation horizon in bars (e.g. `48` = 48h on 1h bars, covering 24h-72h).
    pub horizon_bars: usize,
    /// Emit 1 in N aligned bars as `"confirm_router"` negative controls (`0` disables).
    pub confirm_sample_every: usize,
    /// Warmup bars before emitting records so rolling indicators are populated.
    pub min_warmup_bars: usize,
}

impl Default for RegimeLagConfig {
    fn default() -> Self {
        Self {
            classifier: RegimeClassifierConfig::default(),
            horizon_bars: 48,
            confirm_sample_every: 20,
            min_warmup_bars: 100,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegimeLagKind {
    MissedCrashLag,
    ChopWhipsawFalseTrend,
    MissedExpansionLag,
    FalseCrashOverreaction,
    Aligned,
}

impl RegimeLagKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissedCrashLag => "missed_crash_lag",
            Self::ChopWhipsawFalseTrend => "chop_whipsaw_false_trend",
            Self::MissedExpansionLag => "missed_expansion_lag",
            Self::FalseCrashOverreaction => "false_crash_overreaction",
            Self::Aligned => "aligned",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HindsightRegimeMetrics {
    pub horizon_bars: usize,
    pub forward_return_pct: f64,
    pub forward_vol_pct: f64,
    pub forward_max_drawdown_pct: f64,
    pub trend_efficiency: f64,
    pub hindsight_regime: MarketRegime,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RegimeLagRecord {
    pub asset: String,
    pub timestamp: DateTime<Utc>,
    pub close: f64,
    pub predicted_regime: MarketRegime,
    pub raw_regime: MarketRegime,
    pub dwell_bars: u32,
    pub router_reason: String,
    pub lag_kind: RegimeLagKind,
    pub recommended_action: String,
    pub causal_features: Map<String, Value>,
    pub hindsight: HindsightRegimeMetrics,
    pub distill_prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegimeLagExportSummary {
    pub out_dir: String,
    pub asset: String,
    pub granularity: String,
    pub horizon_bars: usize,
    pub total_bars: usize,
    pub exported_records: usize,
    pub missed_crash_lag: usize,
    pub chop_whipsaw_false_trend: usize,
    pub missed_expansion_lag: usize,
    pub false_crash_overreaction: usize,
    pub aligned_controls: usize,
    pub exported_at: DateTime<Utc>,
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn compute_forward_metrics(
    bars: &[MarketBar],
    idx: usize,
    horizon: usize,
    cfg: &RegimeClassifierConfig,
) -> Option<HindsightRegimeMetrics> {
    let end_idx = idx.checked_add(horizon)?;
    if end_idx >= bars.len() || horizon < 2 {
        return None;
    }
    let start_close = bars[idx].close;
    let end_close = bars[end_idx].close;
    if !start_close.is_finite() || start_close <= 0.0 || !end_close.is_finite() {
        return None;
    }

    let forward_return_pct = (end_close - start_close) / start_close * 100.0;

    // Max drawdown from running peak inside [idx..=end_idx].
    let mut peak = start_close;
    let mut max_dd_pct = 0.0_f64;
    let mut path_len = 0.0_f64;
    let mut rets = Vec::with_capacity(horizon);

    for k in (idx + 1)..=end_idx {
        let prev_c = bars[k - 1].close;
        let cur_c = bars[k].close;
        let cur_low = bars[k].low.min(cur_c);
        if bars[k].high > peak {
            peak = bars[k].high;
        }
        if cur_c > peak {
            peak = cur_c;
        }
        if peak > 0.0 && cur_low.is_finite() {
            let dd = ((peak - cur_low) / peak * 100.0).max(0.0);
            if dd > max_dd_pct {
                max_dd_pct = dd;
            }
        }
        if prev_c.is_finite() && prev_c > 0.0 && cur_c.is_finite() {
            path_len += (cur_c - prev_c).abs();
            rets.push((cur_c - prev_c) / prev_c * 100.0);
        }
    }

    let forward_vol_pct = if rets.len() >= 2 {
        let n = rets.len() as f64;
        let mean = rets.iter().sum::<f64>() / n;
        let var = rets.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / n;
        var.sqrt()
    } else {
        0.0
    };

    let trend_efficiency = if path_len > 1e-12 {
        ((end_close - start_close).abs() / path_len).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let hindsight_regime = if max_dd_pct >= cfg.crash_drawdown_pct
        || (forward_return_pct <= -(cfg.crash_drawdown_pct * 0.8) && forward_vol_pct >= 1.2)
    {
        MarketRegime::Crash
    } else if forward_return_pct >= 3.0 && trend_efficiency >= 0.35 && forward_vol_pct >= 0.8 {
        MarketRegime::Expansion
    } else if trend_efficiency >= 0.35 && forward_return_pct.abs() >= 2.0 {
        MarketRegime::Trend
    } else {
        MarketRegime::Chop
    };

    Some(HindsightRegimeMetrics {
        horizon_bars: horizon,
        forward_return_pct: round4(forward_return_pct),
        forward_vol_pct: round4(forward_vol_pct),
        forward_max_drawdown_pct: round4(max_dd_pct),
        trend_efficiency: round4(trend_efficiency),
        hindsight_regime,
    })
}

fn classify_lag(predicted: MarketRegime, hindsight: MarketRegime) -> (RegimeLagKind, &'static str) {
    if predicted == hindsight {
        return (RegimeLagKind::Aligned, "confirm_router");
    }
    match (predicted, hindsight) {
        (_, MarketRegime::Crash) => (
            RegimeLagKind::MissedCrashLag,
            "preemptive_crash_bypass",
        ),
        (MarketRegime::Crash, _) => (
            RegimeLagKind::FalseCrashOverreaction,
            "adjust_crash_thresholds",
        ),
        (MarketRegime::Trend | MarketRegime::Expansion, MarketRegime::Chop) => (
            RegimeLagKind::ChopWhipsawFalseTrend,
            "tighten_trend_thresholds",
        ),
        (MarketRegime::Chop | MarketRegime::Trend, MarketRegime::Expansion) => (
            RegimeLagKind::MissedExpansionLag,
            "loosen_expansion_thresholds",
        ),
        (MarketRegime::Chop, MarketRegime::Trend) => (
            RegimeLagKind::MissedExpansionLag,
            "loosen_trend_thresholds",
        ),
        _ => (RegimeLagKind::Aligned, "confirm_router"),
    }
}

fn build_causal_bar_features(
    bar: &MarketBar,
    prev_bar: Option<&MarketBar>,
    cfg: &RegimeClassifierConfig,
    cls: &RegimeClassification,
    is_transition: bool,
) -> anyhow::Result<Map<String, Value>> {
    let mut map = Map::new();
    map.insert("close".into(), serde_json::json!(round4(bar.close)));
    map.insert("volume".into(), serde_json::json!(round4(bar.volume)));
    if let Some(prev) = prev_bar.filter(|p| p.close > 0.0) {
        map.insert(
            "ret_1_pct".into(),
            serde_json::json!(round4((bar.close - prev.close) / prev.close * 100.0)),
        );
    }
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
    stamp_regime_features(&mut map, cfg, cls, is_transition);
    validate_causal_features(&map)?;
    Ok(map)
}

fn format_distill_prompt(
    asset: &str,
    bar: &MarketBar,
    cls: &RegimeClassification,
    lag_kind: RegimeLagKind,
    recommended_action: &str,
    causal_features: &Map<String, Value>,
) -> String {
    let telemetry = serde_json::to_string(causal_features).unwrap_or_else(|_| "{}".to_string());
    format!(
        "You are an Xvision Regime-Boundary Critic.\n\
         Asset: {asset} | Timestamp: {} | Close: {:.4}\n\
         Router Active Regime: {} (raw={}, dwell={} bars) — {}\n\
         Causal Telemetry: {telemetry}\n\
         Target Classification Label: lag_kind={}, recommended_action={recommended_action}\n\
         Produce a concise <think> trace explaining why the deterministic router either aligned \
         or lagged at this bar, and specify whether to confirm_router, trigger preemptive_crash_bypass, \
         or adjust `xvn regime-router set-thresholds`.",
        bar.timestamp.to_rfc3339(),
        bar.close,
        cls.active_regime.as_str(),
        cls.raw_regime.as_str(),
        cls.dwell_bars,
        cls.reason,
        lag_kind.as_str(),
    )
}

/// Build causal-vs-hindsight Regime-Lag & Boundary records from an ordered `MarketBar` slice.
pub fn build_regime_lag_records(
    asset: &str,
    bars: &[MarketBar],
    cfg: &RegimeLagConfig,
) -> anyhow::Result<Vec<RegimeLagRecord>> {
    if bars.len() <= cfg.min_warmup_bars + cfg.horizon_bars {
        return Ok(Vec::new());
    }

    let mut router_cfg = RegimeRouterConfig::default();
    router_cfg.classifier = cfg.classifier.clone();
    let mut engine = RegimeRouterEngine::new(router_cfg);

    let mut classifications: Vec<(RegimeClassification, bool)> = Vec::with_capacity(bars.len());
    let mut prev_active: Option<MarketRegime> = None;

    for bar in bars {
        let cls = engine.step(bar);
        let is_transition = prev_active.is_some_and(|p| p != cls.active_regime)
            || cls.raw_regime != cls.active_regime;
        prev_active = Some(cls.active_regime);
        classifications.push((cls, is_transition));
    }

    let mut records = Vec::new();
    let mut aligned_seen = 0usize;
    let max_idx = bars.len().saturating_sub(cfg.horizon_bars);

    for idx in cfg.min_warmup_bars..max_idx {
        let Some(hindsight) =
            compute_forward_metrics(bars, idx, cfg.horizon_bars, &cfg.classifier)
        else {
            continue;
        };
        let (cls, is_transition) = &classifications[idx];
        let (lag_kind, recommended_action) =
            classify_lag(cls.active_regime, hindsight.hindsight_regime);

        if lag_kind == RegimeLagKind::Aligned {
            aligned_seen += 1;
            if cfg.confirm_sample_every == 0 || aligned_seen % cfg.confirm_sample_every != 0 {
                continue;
            }
        }

        let prev_bar = idx.checked_sub(1).and_then(|p| bars.get(p));
        let causal_features =
            build_causal_bar_features(&bars[idx], prev_bar, &cfg.classifier, cls, *is_transition)?;
        let distill_prompt = format_distill_prompt(
            asset,
            &bars[idx],
            cls,
            lag_kind,
            recommended_action,
            &causal_features,
        );

        records.push(RegimeLagRecord {
            asset: asset.to_string(),
            timestamp: bars[idx].timestamp,
            close: round4(bars[idx].close),
            predicted_regime: cls.active_regime,
            raw_regime: cls.raw_regime,
            dwell_bars: cls.dwell_bars,
            router_reason: cls.reason.clone(),
            lag_kind,
            recommended_action: recommended_action.to_string(),
            causal_features,
            hindsight,
            distill_prompt,
        });
    }

    Ok(records)
}

/// Export `regime_lag.jsonl` and `summary.json` from a slice of historical `MarketBar`s.
pub fn export_regime_lag_dataset_from_bars(
    asset: &str,
    granularity: &str,
    bars: &[MarketBar],
    cfg: &RegimeLagConfig,
    out_dir: &Path,
) -> anyhow::Result<RegimeLagExportSummary> {
    let records = build_regime_lag_records(asset, bars, cfg)?;
    fs::create_dir_all(out_dir)
        .with_context(|| format!("create regime lag dir {}", out_dir.display()))?;

    let jsonl_path = out_dir.join("regime_lag.jsonl");
    let file = File::create(&jsonl_path)
        .with_context(|| format!("create {}", jsonl_path.display()))?;
    let mut writer = BufWriter::new(file);
    for rec in &records {
        serde_json::to_writer(&mut writer, rec)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;

    let mut missed_crash_lag = 0usize;
    let mut chop_whipsaw_false_trend = 0usize;
    let mut missed_expansion_lag = 0usize;
    let mut false_crash_overreaction = 0usize;
    let mut aligned_controls = 0usize;
    for r in &records {
        match r.lag_kind {
            RegimeLagKind::MissedCrashLag => missed_crash_lag += 1,
            RegimeLagKind::ChopWhipsawFalseTrend => chop_whipsaw_false_trend += 1,
            RegimeLagKind::MissedExpansionLag => missed_expansion_lag += 1,
            RegimeLagKind::FalseCrashOverreaction => false_crash_overreaction += 1,
            RegimeLagKind::Aligned => aligned_controls += 1,
        }
    }

    let summary = RegimeLagExportSummary {
        out_dir: out_dir.display().to_string(),
        asset: asset.to_string(),
        granularity: granularity.to_string(),
        horizon_bars: cfg.horizon_bars,
        total_bars: bars.len(),
        exported_records: records.len(),
        missed_crash_lag,
        chop_whipsaw_false_trend,
        missed_expansion_lag,
        false_crash_overreaction,
        aligned_controls,
        exported_at: Utc::now(),
    };
    fs::write(
        out_dir.join("summary.json"),
        serde_json::to_string_pretty(&summary)? + "\n",
    )?;
    Ok(summary)
}

/// Export `regime_lag.jsonl` and `summary.json` from cached bars in SQLite `bars_cache`.
pub async fn export_regime_lag_dataset_from_db(
    pool: &SqlitePool,
    asset: &str,
    granularity: BarGranularity,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    cfg: &RegimeLagConfig,
    out_dir: &Path,
) -> anyhow::Result<RegimeLagExportSummary> {
    let effective_end = end.unwrap_or_else(Utc::now);
    let effective_start = start.unwrap_or_else(|| effective_end - Duration::days(180));
    let bars = load_cached_bars_only(pool, asset, granularity, effective_start, effective_end).await?;
    if bars.is_empty() {
        anyhow::bail!(
            "no cached bars found in bars_cache for asset '{}' ({}) between {} and {}",
            asset,
            granularity.canonical(),
            effective_start,
            effective_end
        );
    }
    export_regime_lag_dataset_from_bars(
        asset,
        &granularity.canonical(),
        &bars,
        cfg,
        out_dir,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn make_bar(ts: DateTime<Utc>, close: f64, spread: f64) -> MarketBar {
        MarketBar {
            timestamp: ts,
            open: close,
            high: close + spread,
            low: (close - spread).max(0.01),
            close,
            volume: 1000.0,
            ..Default::default()
        }
    }

    #[test]
    fn detects_missed_crash_lag_and_enforces_causal_features() {
        let t0 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let mut bars = Vec::new();
        // 120 calm/chop bars around 100.0
        for h in 0..120 {
            let osc = if h % 2 == 0 { 0.3 } else { -0.3 };
            bars.push(make_bar(t0 + Duration::hours(h), 100.0 + osc, 0.5));
        }
        // Sharp crash from bar 120..160 (-22% drawdown)
        for h in 120..160 {
            let drop = (h - 119) as f64 * 0.55;
            bars.push(make_bar(t0 + Duration::hours(h), (100.0 - drop).max(70.0), 0.8));
        }

        let cfg = RegimeLagConfig {
            min_warmup_bars: 60,
            horizon_bars: 24,
            confirm_sample_every: 10,
            ..Default::default()
        };
        let records = build_regime_lag_records("BTC/USD", &bars, &cfg).unwrap();
        assert!(!records.is_empty());
        assert!(
            records.iter().any(|r| r.lag_kind == RegimeLagKind::MissedCrashLag
                && r.recommended_action == "preemptive_crash_bypass"),
            "expected at least one missed_crash_lag before crash threshold cleared"
        );
        for rec in &records {
            assert!(validate_causal_features(&rec.causal_features).is_ok());
            assert!(rec.distill_prompt.contains("Regime-Boundary Critic"));
        }
    }

    #[test]
    fn exports_regime_lag_jsonl_and_summary() {
        let t0 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let bars: Vec<MarketBar> = (0..180)
            .map(|h| {
                let c = 100.0 + ((h as f64) * 0.15).sin() * 2.0;
                make_bar(t0 + Duration::hours(h), c, 0.4)
            })
            .collect();
        let cfg = RegimeLagConfig {
            min_warmup_bars: 60,
            horizon_bars: 24,
            confirm_sample_every: 5,
            ..Default::default()
        };
        let tmp = tempfile::tempdir().unwrap();
        let summary = export_regime_lag_dataset_from_bars(
            "BTC/USD",
            "1h",
            &bars,
            &cfg,
            tmp.path(),
        )
        .unwrap();
        assert!(summary.exported_records > 0);
        assert!(tmp.path().join("regime_lag.jsonl").is_file());
        assert!(tmp.path().join("summary.json").is_file());
    }
}
