//! 5-Component Regime Router (Portfolio Layer).
//!
//! Instead of relying on one all-weather strategy, the router separates
//! market-state inference from strategy selection and capital allocation across
//! five deterministic components:
//!
//! 1. **Feature Extractor** (`RegimeFeatureExtractor`): causally computes
//!    Wilder ADX (+DI/-DI), rolling realized-volatility percentile, causal HTF
//!    normalized slope, and running peak drawdown.
//! 2. **Deterministic Classifier** (`RegimeClassifierConfig` + `classify`):
//!    maps features into `trend | chop | crash | expansion` with a dwell-bar
//!    hysteresis filter (`crash` bypasses dwell for immediate protection).
//! 3. **Regime Route Table** (`RegimeRouteEntry`): maps each regime to a
//!    specialized Stage-A/B strategy ID (or cash/flat when `None`) and weight.
//! 4. **Capital Allocator** (`CapitalAllocatorConfig`): applies cash reserve,
//!    crash cash floor, max allocation cap, and transition policy.
//! 5. **Portfolio Router Engine** (`RegimeRouterEngine`): evaluates bar series
//!    causally and emits current classification, allocation, distribution, and
//!    transition log.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use xvision_data::alpaca::MarketBar;
use xvision_indicators::{
    compute_normalized_slope, AdxState, RealizedVolPercentileState,
};

use crate::api::{ApiError, ApiResult};

/// Deterministic market regime labels routed by the portfolio layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
#[serde(rename_all = "snake_case")]
pub enum MarketRegime {
    Trend,
    Chop,
    Crash,
    Expansion,
}

impl MarketRegime {
    pub const ALL: [MarketRegime; 4] = [
        MarketRegime::Trend,
        MarketRegime::Chop,
        MarketRegime::Crash,
        MarketRegime::Expansion,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trend => "trend",
            Self::Chop => "chop",
            Self::Crash => "crash",
            Self::Expansion => "expansion",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "trend" => Some(Self::Trend),
            "chop" => Some(Self::Chop),
            "crash" => Some(Self::Crash),
            "expansion" => Some(Self::Expansion),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Component 1: Feature Extractor
// ---------------------------------------------------------------------------

/// Point-in-time quantitative regime features computed causally up to the
/// current closed bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeFeatures {
    pub adx: Option<f64>,
    pub di_plus: Option<f64>,
    pub di_minus: Option<f64>,
    pub realized_vol: Option<f64>,
    pub realized_vol_percentile: Option<f64>,
    pub htf_slope: Option<f64>,
    pub drawdown_from_peak_pct: f64,
}

/// Component 1: causal streaming feature extractor for ADX, realized-vol
/// percentile, HTF normalized slope, and running drawdown.
pub struct RegimeFeatureExtractor {
    adx_state: AdxState,
    vol_state: RealizedVolPercentileState,
    htf_aggregation_bars: usize,
    htf_slope_lookback: usize,
    htf_bar_counter: usize,
    htf_closes: VecDeque<f64>,
    peak_close: f64,
    latest: RegimeFeatures,
}

impl RegimeFeatureExtractor {
    pub fn new(cfg: &RegimeClassifierConfig) -> Self {
        let htf_agg = cfg.htf_aggregation_bars.max(1);
        let htf_lb = cfg.htf_slope_lookback.max(2);
        Self {
            adx_state: AdxState::new(cfg.adx_period.max(2)),
            vol_state: RealizedVolPercentileState::new(
                cfg.vol_window.max(2),
                cfg.vol_percentile_window.max(2),
            ),
            htf_aggregation_bars: htf_agg,
            htf_slope_lookback: htf_lb,
            htf_bar_counter: 0,
            htf_closes: VecDeque::with_capacity(htf_lb),
            peak_close: 0.0,
            latest: RegimeFeatures::default(),
        }
    }

    pub fn push(&mut self, bar: &MarketBar) -> RegimeFeatures {
        self.adx_state.push(bar.high, bar.low, bar.close);
        self.vol_state.push(bar.close);

        if bar.close > self.peak_close {
            self.peak_close = bar.close;
        }
        let drawdown_from_peak_pct = if self.peak_close > 0.0 {
            ((self.peak_close - bar.close) / self.peak_close * 100.0).max(0.0)
        } else {
            0.0
        };

        // Causal HTF aggregation: only emit a completed HTF close every
        // `htf_aggregation_bars` bars so there is zero intrabar lookahead.
        self.htf_bar_counter += 1;
        if self.htf_bar_counter >= self.htf_aggregation_bars {
            self.htf_bar_counter = 0;
            if self.htf_closes.len() == self.htf_slope_lookback {
                self.htf_closes.pop_front();
            }
            self.htf_closes.push_back(bar.close);
        }

        let htf_slope = if self.htf_closes.len() >= 2 {
            let slice: Vec<f64> = self.htf_closes.iter().copied().collect();
            compute_normalized_slope(&slice)
        } else {
            None
        };

        let adx_out = self.adx_state.value();
        let vol_out = self.vol_state.value();

        self.latest = RegimeFeatures {
            adx: adx_out.map(|o| o.adx),
            di_plus: adx_out.map(|o| o.di_plus),
            di_minus: adx_out.map(|o| o.di_minus),
            realized_vol: vol_out.map(|o| o.realized_vol),
            realized_vol_percentile: vol_out.map(|o| o.percentile),
            htf_slope,
            drawdown_from_peak_pct,
        };
        self.latest.clone()
    }

    pub fn latest(&self) -> &RegimeFeatures {
        &self.latest
    }
}

// ---------------------------------------------------------------------------
// Component 2: Deterministic Regime Classifier
// ---------------------------------------------------------------------------

fn default_adx_period() -> usize {
    14
}
fn default_trend_adx_threshold() -> f64 {
    22.0
}
fn default_vol_window() -> usize {
    20
}
fn default_vol_percentile_window() -> usize {
    100
}
fn default_expansion_vol_percentile() -> f64 {
    70.0
}
fn default_crash_vol_percentile() -> f64 {
    90.0
}
fn default_crash_drawdown_pct() -> f64 {
    10.0
}
fn default_htf_aggregation_bars() -> usize {
    4
}
fn default_htf_slope_lookback() -> usize {
    8
}
fn default_trend_htf_slope_min() -> f64 {
    0.0003
}
fn default_expansion_htf_slope_min() -> f64 {
    0.0005
}
fn default_crash_htf_slope_max() -> f64 {
    -0.001
}
fn default_min_dwell_bars() -> u32 {
    3
}

/// Thresholds and windows for Component 2 (Deterministic Regime Classifier).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeClassifierConfig {
    #[serde(default = "default_adx_period")]
    pub adx_period: usize,
    #[serde(default = "default_trend_adx_threshold")]
    pub trend_adx_threshold: f64,
    #[serde(default = "default_vol_window")]
    pub vol_window: usize,
    #[serde(default = "default_vol_percentile_window")]
    pub vol_percentile_window: usize,
    #[serde(default = "default_expansion_vol_percentile")]
    pub expansion_vol_percentile: f64,
    #[serde(default = "default_crash_vol_percentile")]
    pub crash_vol_percentile: f64,
    #[serde(default = "default_crash_drawdown_pct")]
    pub crash_drawdown_pct: f64,
    #[serde(default = "default_htf_aggregation_bars")]
    pub htf_aggregation_bars: usize,
    #[serde(default = "default_htf_slope_lookback")]
    pub htf_slope_lookback: usize,
    #[serde(default = "default_trend_htf_slope_min")]
    pub trend_htf_slope_min: f64,
    #[serde(default = "default_expansion_htf_slope_min")]
    pub expansion_htf_slope_min: f64,
    #[serde(default = "default_crash_htf_slope_max")]
    pub crash_htf_slope_max: f64,
    /// Minimum consecutive bars a candidate non-crash regime must persist before
    /// switching (prevents whip-saw on single-bar boundary noise).
    #[serde(default = "default_min_dwell_bars")]
    pub min_dwell_bars: u32,
}

impl Default for RegimeClassifierConfig {
    fn default() -> Self {
        Self {
            adx_period: default_adx_period(),
            trend_adx_threshold: default_trend_adx_threshold(),
            vol_window: default_vol_window(),
            vol_percentile_window: default_vol_percentile_window(),
            expansion_vol_percentile: default_expansion_vol_percentile(),
            crash_vol_percentile: default_crash_vol_percentile(),
            crash_drawdown_pct: default_crash_drawdown_pct(),
            htf_aggregation_bars: default_htf_aggregation_bars(),
            htf_slope_lookback: default_htf_slope_lookback(),
            trend_htf_slope_min: default_trend_htf_slope_min(),
            expansion_htf_slope_min: default_expansion_htf_slope_min(),
            crash_htf_slope_max: default_crash_htf_slope_max(),
            min_dwell_bars: default_min_dwell_bars(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeClassification {
    pub raw_regime: MarketRegime,
    pub active_regime: MarketRegime,
    pub reason: String,
    pub features: RegimeFeatures,
    pub dwell_bars: u32,
}

pub fn classify_raw_regime(
    cfg: &RegimeClassifierConfig,
    f: &RegimeFeatures,
) -> (MarketRegime, String) {
    let vol_pct = f.realized_vol_percentile.unwrap_or(50.0);
    let adx = f.adx.unwrap_or(0.0);
    let htf_slope = f.htf_slope.unwrap_or(0.0);

    // 1. Crash takes highest priority for capital preservation.
    if f.drawdown_from_peak_pct >= cfg.crash_drawdown_pct {
        return (
            MarketRegime::Crash,
            format!(
                "drawdown {:.2}% >= crash threshold {:.2}%",
                f.drawdown_from_peak_pct, cfg.crash_drawdown_pct
            ),
        );
    }
    if f.realized_vol_percentile.is_some()
        && f.htf_slope.is_some()
        && vol_pct >= cfg.crash_vol_percentile
        && htf_slope <= cfg.crash_htf_slope_max
    {
        return (
            MarketRegime::Crash,
            format!(
                "vol_pct {:.1} >= {:.1} and htf_slope {:.5} <= {:.5}",
                vol_pct, cfg.crash_vol_percentile, htf_slope, cfg.crash_htf_slope_max
            ),
        );
    }

    // 2. Expansion: elevated volatility + directional ADX + positive HTF slope.
    if f.realized_vol_percentile.is_some()
        && f.adx.is_some()
        && f.htf_slope.is_some()
        && vol_pct >= cfg.expansion_vol_percentile
        && adx >= cfg.trend_adx_threshold
        && htf_slope >= cfg.expansion_htf_slope_min
    {
        return (
            MarketRegime::Expansion,
            format!(
                "vol_pct {:.1} >= {:.1}, adx {:.1} >= {:.1}, htf_slope {:.5} >= {:.5}",
                vol_pct,
                cfg.expansion_vol_percentile,
                adx,
                cfg.trend_adx_threshold,
                htf_slope,
                cfg.expansion_htf_slope_min
            ),
        );
    }

    // 3. Trend: sustained directional ADX + meaningful HTF slope (up or down).
    if f.adx.is_some()
        && f.htf_slope.is_some()
        && adx >= cfg.trend_adx_threshold
        && htf_slope.abs() >= cfg.trend_htf_slope_min
    {
        return (
            MarketRegime::Trend,
            format!(
                "adx {:.1} >= {:.1} and |htf_slope| {:.5} >= {:.5}",
                adx,
                cfg.trend_adx_threshold,
                htf_slope.abs(),
                cfg.trend_htf_slope_min
            ),
        );
    }

    // 4. Chop: low ADX or flat HTF slope without crash.
    (
        MarketRegime::Chop,
        format!(
            "range/chop (adx={:.1}, vol_pct={:.1}, htf_slope={:.5})",
            adx, vol_pct, htf_slope
        ),
    )
}

// ---------------------------------------------------------------------------
// Component 3: Regime Route Table
// ---------------------------------------------------------------------------

fn default_true() -> bool {
    true
}

/// Component 3: maps a classified `MarketRegime` to a specialized Stage-A/B
/// strategy (or cash/flat when `strategy_id` is `None`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeRouteEntry {
    pub regime: MarketRegime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_id: Option<String>,
    /// Target capital allocation fraction in `[0.0, 1.0]` when this regime is active.
    pub target_weight: f64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub notes: String,
}

pub fn default_routes() -> Vec<RegimeRouteEntry> {
    vec![
        RegimeRouteEntry {
            regime: MarketRegime::Trend,
            strategy_id: None,
            target_weight: 0.85,
            enabled: true,
            notes: "Trend-following / breakout Stage-A+B specialist".to_string(),
        },
        RegimeRouteEntry {
            regime: MarketRegime::Chop,
            strategy_id: None,
            target_weight: 0.50,
            enabled: true,
            notes: "Mean-reversion / range specialist with tighter size".to_string(),
        },
        RegimeRouteEntry {
            regime: MarketRegime::Crash,
            strategy_id: None,
            target_weight: 0.20,
            enabled: true,
            notes: "Defensive cash / short-hedge specialist".to_string(),
        },
        RegimeRouteEntry {
            regime: MarketRegime::Expansion,
            strategy_id: None,
            target_weight: 0.95,
            enabled: true,
            notes: "High-momentum expansion specialist".to_string(),
        },
    ]
}

// ---------------------------------------------------------------------------
// Component 4: Capital Allocator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
#[serde(rename_all = "snake_case")]
pub enum TransitionPolicy {
    #[default]
    FlattenOnSwitch,
    GradualRebalance,
    HoldExisting,
}

fn default_max_total_allocation() -> f64 {
    1.0
}
fn default_cash_reserve_pct() -> f64 {
    0.05
}
fn default_crash_cash_floor_pct() -> f64 {
    0.50
}

/// Component 4: portfolio capital constraints and regime-transition behavior.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct CapitalAllocatorConfig {
    #[serde(default = "default_max_total_allocation")]
    pub max_total_allocation: f64,
    #[serde(default = "default_cash_reserve_pct")]
    pub cash_reserve_pct: f64,
    #[serde(default = "default_crash_cash_floor_pct")]
    pub crash_cash_floor_pct: f64,
    #[serde(default)]
    pub transition_policy: TransitionPolicy,
}

impl Default for CapitalAllocatorConfig {
    fn default() -> Self {
        Self {
            max_total_allocation: default_max_total_allocation(),
            cash_reserve_pct: default_cash_reserve_pct(),
            crash_cash_floor_pct: default_crash_cash_floor_pct(),
            transition_policy: TransitionPolicy::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct AllocationDecision {
    pub active_regime: MarketRegime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_strategy_id: Option<String>,
    pub target_weight: f64,
    pub effective_weight: f64,
    pub allocated_capital_usd: f64,
    pub cash_reserve_usd: f64,
    pub transition_policy: TransitionPolicy,
    pub reason: String,
}

pub fn allocate_capital(
    regime: MarketRegime,
    routes: &[RegimeRouteEntry],
    allocator: &CapitalAllocatorConfig,
    total_capital_usd: f64,
) -> AllocationDecision {
    let route = routes.iter().find(|r| r.regime == regime);
    let investable_cap = (allocator.max_total_allocation - allocator.cash_reserve_pct).clamp(0.0, 1.0);
    let regime_cap = if regime == MarketRegime::Crash {
        investable_cap.min((1.0 - allocator.crash_cash_floor_pct).clamp(0.0, 1.0))
    } else {
        investable_cap
    };

    let (active_strategy_id, target_weight, effective_weight, reason) = match route {
        Some(r) if r.enabled && r.strategy_id.is_some() => {
            let eff = r.target_weight.clamp(0.0, 1.0).min(regime_cap);
            (
                r.strategy_id.clone(),
                r.target_weight,
                eff,
                format!(
                    "routed `{}` -> strategy `{}` (target {:.0}%, effective {:.0}%)",
                    regime.as_str(),
                    r.strategy_id.as_deref().unwrap_or(""),
                    r.target_weight * 100.0,
                    eff * 100.0
                ),
            )
        }
        Some(r) if !r.enabled => (
            None,
            0.0,
            0.0,
            format!("route for `{}` is disabled — holding 100% cash", regime.as_str()),
        ),
        _ => (
            None,
            0.0,
            0.0,
            format!("no strategy assigned for `{}` — holding 100% cash", regime.as_str()),
        ),
    };

    let allocated_capital_usd = (total_capital_usd.max(0.0) * effective_weight).max(0.0);
    let cash_reserve_usd = (total_capital_usd.max(0.0) - allocated_capital_usd).max(0.0);

    AllocationDecision {
        active_regime: regime,
        active_strategy_id,
        target_weight,
        effective_weight,
        allocated_capital_usd,
        cash_reserve_usd,
        transition_policy: allocator.transition_policy,
        reason,
    }
}

// ---------------------------------------------------------------------------
// Component 5: Portfolio Router Engine & Config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeRouterConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub classifier: RegimeClassifierConfig,
    #[serde(default = "default_routes")]
    pub routes: Vec<RegimeRouteEntry>,
    #[serde(default)]
    pub allocator: CapitalAllocatorConfig,
}

impl Default for RegimeRouterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            classifier: RegimeClassifierConfig::default(),
            routes: default_routes(),
            allocator: CapitalAllocatorConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeTransition {
    pub bar_index: usize,
    #[cfg_attr(feature = "ts-export", ts(type = "string"))]
    pub timestamp: DateTime<Utc>,
    pub from_regime: MarketRegime,
    pub to_regime: MarketRegime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_strategy_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_strategy_id: Option<String>,
    pub reason: String,
    pub features: RegimeFeatures,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeBarCount {
    pub regime: MarketRegime,
    pub bars: usize,
    pub pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeSimulationReport {
    pub bars_evaluated: usize,
    pub capital_usd: f64,
    pub current: RegimeClassification,
    pub allocation: AllocationDecision,
    pub distribution: Vec<RegimeBarCount>,
    pub transitions: Vec<RegimeTransition>,
}

/// Component 5: stateful causal portfolio router engine.
pub struct RegimeRouterEngine {
    config: RegimeRouterConfig,
    extractor: RegimeFeatureExtractor,
    active_regime: MarketRegime,
    candidate_regime: Option<MarketRegime>,
    candidate_streak: u32,
    active_dwell: u32,
}

impl RegimeRouterEngine {
    pub fn new(config: RegimeRouterConfig) -> Self {
        let extractor = RegimeFeatureExtractor::new(&config.classifier);
        Self {
            config,
            extractor,
            active_regime: MarketRegime::Chop,
            candidate_regime: None,
            candidate_streak: 0,
            active_dwell: 0,
        }
    }

    pub fn step(&mut self, bar: &MarketBar) -> RegimeClassification {
        let features = self.extractor.push(bar);
        let (raw_regime, reason) = classify_raw_regime(&self.config.classifier, &features);

        if raw_regime == self.active_regime {
            self.candidate_regime = None;
            self.candidate_streak = 0;
            self.active_dwell = self.active_dwell.saturating_add(1);
        } else if raw_regime == MarketRegime::Crash
            || self.config.classifier.min_dwell_bars <= 1
        {
            // Crash bypasses dwell for immediate capital protection.
            self.active_regime = raw_regime;
            self.candidate_regime = None;
            self.candidate_streak = 0;
            self.active_dwell = 1;
        } else {
            if self.candidate_regime == Some(raw_regime) {
                self.candidate_streak += 1;
            } else {
                self.candidate_regime = Some(raw_regime);
                self.candidate_streak = 1;
            }
            if self.candidate_streak >= self.config.classifier.min_dwell_bars {
                self.active_regime = raw_regime;
                self.candidate_regime = None;
                self.candidate_streak = 0;
                self.active_dwell = 1;
            } else {
                self.active_dwell = self.active_dwell.saturating_add(1);
            }
        }

        RegimeClassification {
            raw_regime,
            active_regime: self.active_regime,
            reason,
            features,
            dwell_bars: self.active_dwell,
        }
    }

    pub fn allocation(&self, total_capital_usd: f64) -> AllocationDecision {
        allocate_capital(
            self.active_regime,
            &self.config.routes,
            &self.config.allocator,
            total_capital_usd,
        )
    }

    /// Evaluate a chronological bar slice causally and return the final
    /// classification, capital allocation, regime distribution, and transition log.
    pub fn evaluate_bars(
        config: &RegimeRouterConfig,
        bars: &[MarketBar],
        capital_usd: f64,
    ) -> ApiResult<RegimeSimulationReport> {
        if bars.is_empty() {
            return Err(ApiError::Validation(
                "at least 1 bar is required for regime evaluation".into(),
            ));
        }

        let mut engine = Self::new(config.clone());
        let mut counts: BTreeMap<MarketRegime, usize> = MarketRegime::ALL
            .into_iter()
            .map(|r| (r, 0usize))
            .collect();
        let mut transitions = Vec::new();
        let mut prev_regime: Option<MarketRegime> = None;
        let mut prev_strategy: Option<String> = None;
        let mut last_class = None;

        for (idx, bar) in bars.iter().enumerate() {
            let class = engine.step(bar);
            *counts.entry(class.active_regime).or_insert(0) += 1;

            let next_strategy = config
                .routes
                .iter()
                .find(|r| r.regime == class.active_regime && r.enabled)
                .and_then(|r| r.strategy_id.clone());

            if let Some(prev) = prev_regime {
                if prev != class.active_regime {
                    transitions.push(RegimeTransition {
                        bar_index: idx,
                        timestamp: bar.timestamp,
                        from_regime: prev,
                        to_regime: class.active_regime,
                        from_strategy_id: prev_strategy.clone(),
                        to_strategy_id: next_strategy.clone(),
                        reason: class.reason.clone(),
                        features: class.features.clone(),
                    });
                }
            }
            prev_regime = Some(class.active_regime);
            prev_strategy = next_strategy;
            last_class = Some(class);
        }

        let current = last_class.expect("non-empty bars");
        let allocation = engine.allocation(capital_usd);
        let total = bars.len() as f64;
        let distribution = MarketRegime::ALL
            .into_iter()
            .map(|regime| {
                let b = *counts.get(&regime).unwrap_or(&0);
                RegimeBarCount {
                    regime,
                    bars: b,
                    pct: (b as f64) / total * 100.0,
                }
            })
            .collect();

        Ok(RegimeSimulationReport {
            bars_evaluated: bars.len(),
            capital_usd,
            current,
            allocation,
            distribution,
            transitions,
        })
    }
}

// ---------------------------------------------------------------------------
// Validation & Persistence
// ---------------------------------------------------------------------------

pub fn validate_regime_router_config(cfg: &RegimeRouterConfig) -> ApiResult<()> {
    let c = &cfg.classifier;
    if c.adx_period < 2 {
        return Err(ApiError::Validation("classifier.adx_period must be >= 2".into()));
    }
    if c.vol_window < 2 {
        return Err(ApiError::Validation("classifier.vol_window must be >= 2".into()));
    }
    if c.vol_percentile_window < 2 {
        return Err(ApiError::Validation(
            "classifier.vol_percentile_window must be >= 2".into(),
        ));
    }
    if !c.trend_adx_threshold.is_finite() || !(1.0..=100.0).contains(&c.trend_adx_threshold) {
        return Err(ApiError::Validation(
            "classifier.trend_adx_threshold must be in [1.0, 100.0]".into(),
        ));
    }
    if !c.expansion_vol_percentile.is_finite()
        || !c.crash_vol_percentile.is_finite()
        || !(0.0..=100.0).contains(&c.expansion_vol_percentile)
        || !(0.0..=100.0).contains(&c.crash_vol_percentile)
    {
        return Err(ApiError::Validation(
            "classifier vol percentiles must be in [0.0, 100.0]".into(),
        ));
    }
    if c.expansion_vol_percentile > c.crash_vol_percentile {
        return Err(ApiError::Validation(
            "classifier.expansion_vol_percentile must be <= crash_vol_percentile".into(),
        ));
    }
    if !c.crash_drawdown_pct.is_finite() || !(0.5..=95.0).contains(&c.crash_drawdown_pct) {
        return Err(ApiError::Validation(
            "classifier.crash_drawdown_pct must be in [0.5, 95.0]".into(),
        ));
    }
    if c.htf_aggregation_bars == 0 || c.htf_slope_lookback < 2 {
        return Err(ApiError::Validation(
            "classifier.htf_aggregation_bars >= 1 and htf_slope_lookback >= 2 required".into(),
        ));
    }

    let mut seen = std::collections::HashSet::new();
    for route in &cfg.routes {
        if !seen.insert(route.regime) {
            return Err(ApiError::Validation(format!(
                "duplicate route for regime `{}`",
                route.regime.as_str()
            )));
        }
        if !route.target_weight.is_finite() || !(0.0..=1.0).contains(&route.target_weight) {
            return Err(ApiError::Validation(format!(
                "route `{}` target_weight must be in [0.0, 1.0]",
                route.regime.as_str()
            )));
        }
    }
    for r in MarketRegime::ALL {
        if !seen.contains(&r) {
            return Err(ApiError::Validation(format!(
                "missing route entry for regime `{}`",
                r.as_str()
            )));
        }
    }

    let a = &cfg.allocator;
    if !a.max_total_allocation.is_finite() || !(0.0..=1.0).contains(&a.max_total_allocation) {
        return Err(ApiError::Validation(
            "allocator.max_total_allocation must be in [0.0, 1.0]".into(),
        ));
    }
    if !a.cash_reserve_pct.is_finite() || !(0.0..=1.0).contains(&a.cash_reserve_pct) {
        return Err(ApiError::Validation(
            "allocator.cash_reserve_pct must be in [0.0, 1.0]".into(),
        ));
    }
    if !a.crash_cash_floor_pct.is_finite() || !(0.0..=1.0).contains(&a.crash_cash_floor_pct) {
        return Err(ApiError::Validation(
            "allocator.crash_cash_floor_pct must be in [0.0, 1.0]".into(),
        ));
    }
    Ok(())
}

pub fn regime_router_config_path(xvn_home: &Path) -> PathBuf {
    xvn_home.join("config").join("regime_router.json")
}

pub fn load_regime_router_config(xvn_home: &Path) -> ApiResult<RegimeRouterConfig> {
    let path = regime_router_config_path(xvn_home);
    if !path.is_file() {
        return Ok(RegimeRouterConfig::default());
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| ApiError::Internal(format!("read {}: {e}", path.display())))?;
    let cfg: RegimeRouterConfig = serde_json::from_str(&raw)
        .map_err(|e| ApiError::Validation(format!("parse {}: {e}", path.display())))?;
    validate_regime_router_config(&cfg)?;
    Ok(cfg)
}

pub fn save_regime_router_config(xvn_home: &Path, cfg: &RegimeRouterConfig) -> ApiResult<()> {
    validate_regime_router_config(cfg)?;
    let path = regime_router_config_path(xvn_home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| ApiError::Internal(format!("create {}: {e}", parent.display())))?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| ApiError::Internal(format!("serialize regime_router: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)
        .map_err(|e| ApiError::Internal(format!("write {}: {e}", tmp.display())))?;
    std::fs::rename(&tmp, &path)
        .map_err(|e| ApiError::Internal(format!("rename {}: {e}", path.display())))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn make_bars(closes: &[f64], spread: f64) -> Vec<MarketBar> {
        let start = Utc::now();
        closes
            .iter()
            .enumerate()
            .map(|(i, &c)| MarketBar {
                timestamp: start + Duration::hours(i as i64),
                open: c,
                high: c + spread,
                low: (c - spread).max(0.01),
                close: c,
                volume: 1000.0,
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn router_classifies_trend_chop_crash_and_routes_capital() {
        let mut cfg = RegimeRouterConfig::default();
        cfg.classifier.adx_period = 5;
        cfg.classifier.vol_window = 5;
        cfg.classifier.vol_percentile_window = 15;
        cfg.classifier.htf_aggregation_bars = 2;
        cfg.classifier.htf_slope_lookback = 4;
        cfg.classifier.min_dwell_bars = 2;

        for route in &mut cfg.routes {
            route.strategy_id = Some(format!("strat-{}", route.regime.as_str()));
        }

        // Chop -> Uptrend -> Crash
        let mut closes = Vec::new();
        for i in 0..24 {
            closes.push(100.0 + if i % 2 == 0 { 0.1 } else { -0.1 });
        }
        for i in 0..24 {
            closes.push(100.0 + (i as f64) * 1.8);
        }
        let peak = *closes.last().unwrap();
        for i in 1..=10 {
            closes.push(peak * (1.0 - (i as f64) * 0.03));
        }
        let bars = make_bars(&closes, 0.3);

        let report = RegimeRouterEngine::evaluate_bars(&cfg, &bars, 10_000.0).unwrap();
        assert_eq!(report.bars_evaluated, bars.len());
        assert_eq!(report.current.active_regime, MarketRegime::Crash);
        assert_eq!(
            report.allocation.active_strategy_id.as_deref(),
            Some("strat-crash")
        );
        // Crash cash floor = 50%, route weight = 20% -> allocated = $2000
        assert!((report.allocation.allocated_capital_usd - 2000.0).abs() < 1e-6);
        assert!(!report.transitions.is_empty());
    }

    #[test]
    fn crash_bypasses_dwell_while_non_crash_obeys_hysteresis() {
        let mut cfg = RegimeRouterConfig::default();
        cfg.classifier.min_dwell_bars = 4;
        cfg.classifier.crash_drawdown_pct = 12.0;

        let mut engine = RegimeRouterEngine::new(cfg);
        // Peak at 100
        let b1 = make_bars(&[100.0], 0.2);
        let c1 = engine.step(&b1[0]);
        assert_eq!(c1.active_regime, MarketRegime::Chop);

        // Immediate 20% drop -> Crash immediately without waiting 4 bars
        let b2 = make_bars(&[80.0], 0.5);
        let c2 = engine.step(&b2[0]);
        assert_eq!(c2.active_regime, MarketRegime::Crash);
    }

    #[test]
    fn config_persistence_roundtrips_in_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = RegimeRouterConfig::default();
        cfg.routes[0].strategy_id = Some("donchian-1h".to_string());
        save_regime_router_config(dir.path(), &cfg).unwrap();
        let loaded = load_regime_router_config(dir.path()).unwrap();
        assert_eq!(cfg, loaded);
    }
}
