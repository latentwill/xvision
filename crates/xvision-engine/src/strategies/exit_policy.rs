//! Decoupled Exit Engine policy configuration (strategy option).
//!
//! Separates exit management (ATR-scaled trailing stops, volatility-adjusted
//! time exits, partial take-profit legs, hard stops, and opportunity-cost
//! exits) from the strategy's entry signal generation.

use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_atr_period() -> usize {
    14
}

fn default_atr_multiplier() -> f64 {
    2.5
}

fn default_base_bars() -> u32 {
    24
}

fn default_min_bars() -> u32 {
    6
}

fn default_max_bars() -> u32 {
    72
}

fn default_reference_vol_pct() -> f64 {
    1.0
}

fn default_vol_scale_strength() -> f64 {
    0.75
}

/// One partial take-profit leg evaluated in order by the Exit Engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct PartialTpLeg {
    #[serde(default)]
    pub label: String,
    /// Optional fixed percentage target from entry (e.g. `1.5` = +1.5%).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_pct: Option<f64>,
    /// Optional ATR-multiple target from entry (e.g. `1.5` = 1.5 * ATR).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_atr_mult: Option<f64>,
    /// Fraction of the original position size to close at this leg, in `(0.0, 1.0]`.
    pub close_fraction: f64,
    /// When `true`, move the stop-loss floor to breakeven once this leg fills.
    #[serde(default)]
    pub move_sl_to_breakeven: bool,
}

/// Volatility-adjusted maximum hold duration (`time_exit_bars` scaled by
/// realized volatility vs `reference_vol_pct`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct VolAdjustedTimeExit {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_base_bars")]
    pub base_bars: u32,
    #[serde(default = "default_min_bars")]
    pub min_bars: u32,
    #[serde(default = "default_max_bars")]
    pub max_bars: u32,
    /// Reference per-bar realized volatility in percent (e.g. `1.0` = 1.0% / bar).
    #[serde(default = "default_reference_vol_pct")]
    pub reference_vol_pct: f64,
    /// Exponent controlling sensitivity to volatility shifts (`0.0` = fixed `base_bars`).
    #[serde(default = "default_vol_scale_strength")]
    pub vol_scale_strength: f64,
}

impl Default for VolAdjustedTimeExit {
    fn default() -> Self {
        Self {
            enabled: true,
            base_bars: default_base_bars(),
            min_bars: default_min_bars(),
            max_bars: default_max_bars(),
            reference_vol_pct: default_reference_vol_pct(),
            vol_scale_strength: default_vol_scale_strength(),
        }
    }
}

impl VolAdjustedTimeExit {
    /// Compute effective time-exit bar limit given current realized volatility
    /// in percent (`current_vol_pct`). Higher vol tightens the hold horizon;
    /// calmer vol expands it up to `max_bars`.
    pub fn effective_bars(&self, current_vol_pct: Option<f64>) -> u32 {
        let clamped_base = self.base_bars.clamp(self.min_bars, self.max_bars);
        if !self.enabled {
            return clamped_base;
        }
        match current_vol_pct {
            Some(vol) if vol.is_finite() && vol > 0.0 && self.reference_vol_pct > 0.0 => {
                let ratio = (vol / self.reference_vol_pct).clamp(0.25, 4.0);
                let scaled = (self.base_bars as f64) / ratio.powf(self.vol_scale_strength.max(0.0));
                scaled
                    .round()
                    .clamp(self.min_bars as f64, self.max_bars as f64) as u32
            }
            _ => clamped_base,
        }
    }
}

/// ATR-scaled trailing stop configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct AtrTrailingStopConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_atr_period")]
    pub atr_period: usize,
    #[serde(default = "default_atr_multiplier")]
    pub atr_multiplier: f64,
    /// Optional profit percentage required before the trailing stop engages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_profit_pct: Option<f64>,
    /// When `true`, trails with latest bar ATR; when `false`, freezes entry ATR.
    #[serde(default = "default_true")]
    pub use_current_atr: bool,
}

impl Default for AtrTrailingStopConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            atr_period: default_atr_period(),
            atr_multiplier: default_atr_multiplier(),
            activation_profit_pct: None,
            use_current_atr: true,
        }
    }
}

/// Strategy-level Decoupled Exit Engine options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct ExitPolicyConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atr_trailing_stop: Option<AtrTrailingStopConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vol_adjusted_time_exit: Option<VolAdjustedTimeExit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_tp_legs: Vec<PartialTpLeg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop_loss_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop_loss_atr_mult: Option<f64>,
    /// Minimum unrealized profit % required after `opportunity_cost_check_bars`
    /// to remain in the trade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opportunity_cost_min_progress_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opportunity_cost_check_bars: Option<u32>,
}

impl Default for ExitPolicyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            atr_trailing_stop: Some(AtrTrailingStopConfig::default()),
            vol_adjusted_time_exit: Some(VolAdjustedTimeExit::default()),
            partial_tp_legs: vec![
                PartialTpLeg {
                    label: "TP1".to_string(),
                    target_pct: None,
                    target_atr_mult: Some(1.5),
                    close_fraction: 0.5,
                    move_sl_to_breakeven: true,
                },
                PartialTpLeg {
                    label: "TP2".to_string(),
                    target_pct: None,
                    target_atr_mult: Some(3.0),
                    close_fraction: 0.5,
                    move_sl_to_breakeven: false,
                },
            ],
            hard_stop_loss_pct: Some(2.5),
            hard_stop_loss_atr_mult: Some(2.0),
            opportunity_cost_min_progress_pct: None,
            opportunity_cost_check_bars: None,
        }
    }
}

pub fn validate_exit_policy(cfg: &ExitPolicyConfig) -> Result<(), String> {
    if let Some(trail) = &cfg.atr_trailing_stop {
        if trail.atr_period < 2 {
            return Err("exit_policy.atr_trailing_stop.atr_period must be >= 2".into());
        }
        if !trail.atr_multiplier.is_finite() || trail.atr_multiplier <= 0.0 {
            return Err("exit_policy.atr_trailing_stop.atr_multiplier must be > 0".into());
        }
        if let Some(act) = trail.activation_profit_pct {
            if !act.is_finite() || act < 0.0 {
                return Err(
                    "exit_policy.atr_trailing_stop.activation_profit_pct must be >= 0".into(),
                );
            }
        }
    }
    if let Some(te) = &cfg.vol_adjusted_time_exit {
        if te.min_bars == 0 || te.min_bars > te.base_bars || te.base_bars > te.max_bars {
            return Err(
                "exit_policy.vol_adjusted_time_exit must satisfy 1 <= min_bars <= base_bars <= max_bars"
                    .into(),
            );
        }
        if !te.reference_vol_pct.is_finite() || te.reference_vol_pct <= 0.0 {
            return Err(
                "exit_policy.vol_adjusted_time_exit.reference_vol_pct must be > 0".into(),
            );
        }
        if !te.vol_scale_strength.is_finite() || te.vol_scale_strength < 0.0 {
            return Err(
                "exit_policy.vol_adjusted_time_exit.vol_scale_strength must be >= 0".into(),
            );
        }
    }
    let mut sum_frac = 0.0;
    for (idx, leg) in cfg.partial_tp_legs.iter().enumerate() {
        if !leg.close_fraction.is_finite() || leg.close_fraction <= 0.0 || leg.close_fraction > 1.0
        {
            return Err(format!(
                "exit_policy.partial_tp_legs[{idx}].close_fraction must be in (0.0, 1.0]"
            ));
        }
        if leg.target_pct.is_none() && leg.target_atr_mult.is_none() {
            return Err(format!(
                "exit_policy.partial_tp_legs[{idx}] must set target_pct or target_atr_mult"
            ));
        }
        if let Some(p) = leg.target_pct {
            if !p.is_finite() || p <= 0.0 {
                return Err(format!(
                    "exit_policy.partial_tp_legs[{idx}].target_pct must be > 0"
                ));
            }
        }
        if let Some(m) = leg.target_atr_mult {
            if !m.is_finite() || m <= 0.0 {
                return Err(format!(
                    "exit_policy.partial_tp_legs[{idx}].target_atr_mult must be > 0"
                ));
            }
        }
        sum_frac += leg.close_fraction;
    }
    if sum_frac > 1.0 + 1e-6 {
        return Err(format!(
            "exit_policy.partial_tp_legs close_fraction sum ({sum_frac:.3}) exceeds 1.0"
        ));
    }
    if let Some(sl) = cfg.hard_stop_loss_pct {
        if !sl.is_finite() || sl <= 0.0 {
            return Err("exit_policy.hard_stop_loss_pct must be > 0".into());
        }
    }
    if let Some(sl_atr) = cfg.hard_stop_loss_atr_mult {
        if !sl_atr.is_finite() || sl_atr <= 0.0 {
            return Err("exit_policy.hard_stop_loss_atr_mult must be > 0".into());
        }
    }
    if let Some(bars) = cfg.opportunity_cost_check_bars {
        if bars == 0 {
            return Err("exit_policy.opportunity_cost_check_bars must be >= 1".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vol_adjusted_time_exit_scales_inversely_with_volatility() {
        let te = VolAdjustedTimeExit {
            enabled: true,
            base_bars: 24,
            min_bars: 6,
            max_bars: 72,
            reference_vol_pct: 1.0,
            vol_scale_strength: 1.0,
        };
        assert_eq!(te.effective_bars(Some(1.0)), 24);
        // 2x vol -> half bars (12)
        assert_eq!(te.effective_bars(Some(2.0)), 12);
        // 0.5x vol -> double bars (48)
        assert_eq!(te.effective_bars(Some(0.5)), 48);
        // Clamped to min/max
        assert_eq!(te.effective_bars(Some(10.0)), 6);
        assert_eq!(te.effective_bars(Some(0.1)), 72);
    }

    #[test]
    fn validate_rejects_excess_partial_tp_sum() {
        let mut cfg = ExitPolicyConfig::default();
        cfg.partial_tp_legs.push(PartialTpLeg {
            label: "TP3".into(),
            target_pct: Some(5.0),
            target_atr_mult: None,
            close_fraction: 0.25,
            move_sl_to_breakeven: false,
        });
        assert!(validate_exit_policy(&cfg).is_err());
    }
}
