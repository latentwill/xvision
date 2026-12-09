//! Decoupled Exit Engine for open positions.
//!
//! Independently manages position exits once an Entry Engine opens a trade:
//!   1. Hard SL / Breakeven SL / ATR-scaled Trailing Stop (highest priority)
//!   2. Multi-leg Partial Take-Profits (with optional SL-to-breakeven lock)
//!   3. Volatility-adjusted Time Exit (`effective_max_bars(current_vol_pct)`)
//!   4. Opportunity-cost exit (minimum progress after `check_bars`)

use xvision_core::market::Ohlcv;
use xvision_core::trading::Direction;

use crate::strategies::execution_policy::OrderUrgency;
use crate::strategies::exit_policy::ExitPolicyConfig;

/// Mutable per-position state tracked by the decoupled Exit Engine.
#[derive(Debug, Clone)]
pub struct ExitEngineState {
    pub direction: Direction,
    pub entry_price: f64,
    pub hwm: f64,
    pub bars_held: u32,
    pub entry_atr: Option<f64>,
    pub breakeven_activated: bool,
    pub filled_tp_legs: Vec<bool>,
    pub remaining_fraction: f64,
    pub policy: ExitPolicyConfig,
}

/// Signal emitted by [`ExitEngineState::evaluate_bar`].
#[derive(Debug, Clone, PartialEq)]
pub enum ExitSignal {
    FullExit {
        reason: &'static str,
        urgency: OrderUrgency,
        trigger_price: Option<f64>,
    },
    PartialExit {
        leg_index: usize,
        label: String,
        /// Fraction of the *current* open position to close (`0.0..=1.0`).
        close_fraction_of_remaining: f64,
        urgency: OrderUrgency,
        trigger_price: Option<f64>,
    },
}

impl ExitEngineState {
    pub fn new(
        direction: Direction,
        entry_price: f64,
        entry_atr: Option<f64>,
        policy: ExitPolicyConfig,
    ) -> Self {
        let leg_count = policy.partial_tp_legs.len();
        Self {
            direction,
            entry_price,
            hwm: entry_price,
            bars_held: 0,
            entry_atr,
            breakeven_activated: false,
            filled_tp_legs: vec![false; leg_count],
            remaining_fraction: 1.0,
            policy,
        }
    }

    fn update_hwm(&mut self, bar: &Ohlcv) {
        match self.direction {
            Direction::Long => {
                if bar.high > self.hwm {
                    self.hwm = bar.high;
                }
            }
            Direction::Short => {
                if bar.low < self.hwm {
                    self.hwm = bar.low;
                }
            }
            Direction::Flat => {}
        }
    }

    fn effective_sl_price(&self, current_atr: Option<f64>) -> (Option<f64>, &'static str) {
        let is_long = match self.direction {
            Direction::Long => true,
            Direction::Short => false,
            Direction::Flat => return (None, "stop_loss"),
        };

        let mut best: Option<(f64, &'static str)> = None;
        let mut consider = |price: f64, reason: &'static str| {
            if !price.is_finite() || price <= 0.0 {
                return;
            }
            best = Some(match best {
                None => (price, reason),
                Some((cur, cur_reason)) => {
                    if (is_long && price > cur) || (!is_long && price < cur) {
                        (price, reason)
                    } else {
                        (cur, cur_reason)
                    }
                }
            });
        };

        if let Some(pct) = self.policy.hard_stop_loss_pct {
            let p = if is_long {
                self.entry_price * (1.0 - pct / 100.0)
            } else {
                self.entry_price * (1.0 + pct / 100.0)
            };
            consider(p, "stop_loss");
        }

        if let (Some(mult), Some(atr)) = (self.policy.hard_stop_loss_atr_mult, self.entry_atr) {
            let p = if is_long {
                self.entry_price - atr * mult
            } else {
                self.entry_price + atr * mult
            };
            consider(p, "stop_loss");
        }

        if self.breakeven_activated {
            consider(self.entry_price, "stop_loss");
        }

        if let Some(trail) = &self.policy.atr_trailing_stop {
            if trail.enabled {
                let atr_opt = if trail.use_current_atr {
                    current_atr.or(self.entry_atr)
                } else {
                    self.entry_atr.or(current_atr)
                };
                if let Some(atr) = atr_opt {
                    let unrealized_pct = if is_long {
                        (self.hwm - self.entry_price) / self.entry_price * 100.0
                    } else {
                        (self.entry_price - self.hwm) / self.entry_price * 100.0
                    };
                    let activated = trail
                        .activation_profit_pct
                        .map(|req| unrealized_pct >= req)
                        .unwrap_or(true);
                    if activated {
                        let dist = atr * trail.atr_multiplier;
                        let p = if is_long {
                            self.hwm - dist
                        } else {
                            self.hwm + dist
                        };
                        consider(p, "atr_trailing_stop");
                    }
                }
            }
        }

        match best {
            Some((p, r)) => (Some(p), r),
            None => (None, "stop_loss"),
        }
    }

    pub fn evaluate_bar(
        &mut self,
        bar: &Ohlcv,
        current_atr: Option<f64>,
        current_vol_pct: Option<f64>,
    ) -> Option<ExitSignal> {
        if !self.policy.enabled || self.direction == Direction::Flat {
            return None;
        }
        self.bars_held = self.bars_held.saturating_add(1);

        let is_long = self.direction == Direction::Long;

        // 1. Hard SL / Breakeven SL / ATR-scaled Trailing Stop (evaluated against
        //    prior HWM so a single wide bar cannot both set a new peak and stop
        //    out at its own open/low).
        if let (Some(sl_price), sl_reason) = self.effective_sl_price(current_atr) {
            let hit = if is_long {
                bar.low <= sl_price
            } else {
                bar.high >= sl_price
            };
            if hit {
                return Some(ExitSignal::FullExit {
                    reason: sl_reason,
                    urgency: OrderUrgency::High,
                    trigger_price: Some(sl_price),
                });
            }
        }

        self.update_hwm(bar);

        // 2. Partial Take-Profit legs (in configured order)
        for idx in 0..self.policy.partial_tp_legs.len() {
            if self.filled_tp_legs.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let leg = &self.policy.partial_tp_legs[idx];
            let target_price = if let (Some(mult), Some(atr)) =
                (leg.target_atr_mult, self.entry_atr.or(current_atr))
            {
                if is_long {
                    self.entry_price + atr * mult
                } else {
                    self.entry_price - atr * mult
                }
            } else if let Some(pct) = leg.target_pct {
                if is_long {
                    self.entry_price * (1.0 + pct / 100.0)
                } else {
                    self.entry_price * (1.0 - pct / 100.0)
                }
            } else {
                continue;
            };

            let hit = if is_long {
                bar.high >= target_price
            } else {
                bar.low <= target_price
            };
            if hit {
                self.filled_tp_legs[idx] = true;
                if leg.move_sl_to_breakeven {
                    self.breakeven_activated = true;
                }
                let close_orig = leg.close_fraction.min(self.remaining_fraction);
                let frac_of_rem = if self.remaining_fraction > 1e-9 {
                    (close_orig / self.remaining_fraction).clamp(0.01, 1.0)
                } else {
                    1.0
                };
                self.remaining_fraction = (self.remaining_fraction - close_orig).max(0.0);
                if self.remaining_fraction <= 1e-4 || frac_of_rem >= 1.0 - 1e-4 {
                    return Some(ExitSignal::FullExit {
                        reason: "take_profit",
                        urgency: OrderUrgency::Normal,
                        trigger_price: Some(target_price),
                    });
                }
                return Some(ExitSignal::PartialExit {
                    leg_index: idx,
                    label: if leg.label.is_empty() {
                        format!("TP{}", idx + 1)
                    } else {
                        leg.label.clone()
                    },
                    close_fraction_of_remaining: frac_of_rem,
                    urgency: OrderUrgency::Normal,
                    trigger_price: Some(target_price),
                });
            }
        }

        // 3. Volatility-adjusted time exit
        if let Some(te) = &self.policy.vol_adjusted_time_exit {
            if te.enabled {
                let effective_bars = te.effective_bars(current_vol_pct);
                if self.bars_held >= effective_bars {
                    return Some(ExitSignal::FullExit {
                        reason: "vol_time_exit",
                        urgency: OrderUrgency::Normal,
                        trigger_price: None,
                    });
                }
            }
        }

        // 4. Opportunity-cost exit (stalled trade check)
        if let (Some(check_bars), Some(min_progress_pct)) = (
            self.policy.opportunity_cost_check_bars,
            self.policy.opportunity_cost_min_progress_pct,
        ) {
            if self.bars_held >= check_bars {
                let unrealized_pct = if is_long {
                    (bar.close - self.entry_price) / self.entry_price * 100.0
                } else {
                    (self.entry_price - bar.close) / self.entry_price * 100.0
                };
                if unrealized_pct < min_progress_pct {
                    return Some(ExitSignal::FullExit {
                        reason: "opportunity_cost_exit",
                        urgency: OrderUrgency::Low,
                        trigger_price: None,
                    });
                }
            }
        }

        None
    }
}

/// Compute Wilder-smoothed ATR over a chronological bar slice for `period`.
pub fn compute_atr_period(bars: &[&Ohlcv], period: usize) -> Option<f64> {
    let mut state = xvision_indicators::AtrState::new(period.max(2));
    let mut prev_close = None;
    for bar in bars {
        state.push(bar.high, bar.low, bar.close, prev_close);
        prev_close = Some(bar.close);
    }
    state.value()
}

/// Compute rolling per-bar realized volatility in percent (e.g. `1.25` = 1.25%)
/// over the last `window` log-returns.
pub fn compute_rolling_vol_pct(bars: &[&Ohlcv], window: usize) -> Option<f64> {
    if bars.len() < window.max(2) + 1 {
        return None;
    }
    let start = bars.len().saturating_sub(window.max(2) + 1);
    let slice = &bars[start..];
    let mut rets = Vec::with_capacity(slice.len().saturating_sub(1));
    for w in slice.windows(2) {
        let p0 = w[0].close;
        let p1 = w[1].close;
        if p0 > 0.0 && p1 > 0.0 {
            rets.push((p1 / p0).ln());
        }
    }
    if rets.len() < 2 {
        return None;
    }
    let n = rets.len() as f64;
    let mean = rets.iter().sum::<f64>() / n;
    let var = rets.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / n;
    Some(var.sqrt() * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strategies::exit_policy::{
        AtrTrailingStopConfig, PartialTpLeg, VolAdjustedTimeExit,
    };
    use chrono::Utc;

    fn bar(low: f64, high: f64, close: f64) -> Ohlcv {
        Ohlcv::new(Utc::now(), close, high, low, close, 1000.0)
    }

    #[test]
    fn atr_trailing_stop_ratchets_and_fires() {
        let policy = ExitPolicyConfig {
            enabled: true,
            atr_trailing_stop: Some(AtrTrailingStopConfig {
                enabled: true,
                atr_period: 14,
                atr_multiplier: 2.0,
                activation_profit_pct: None,
                use_current_atr: true,
            }),
            vol_adjusted_time_exit: None,
            partial_tp_legs: vec![],
            hard_stop_loss_pct: None,
            hard_stop_loss_atr_mult: None,
            opportunity_cost_min_progress_pct: None,
            opportunity_cost_check_bars: None,
        };
        let mut state = ExitEngineState::new(Direction::Long, 100.0, Some(2.0), policy);
        // Bar 1: rallies to 110 -> trailing SL = 110 - 2*2 = 106
        assert_eq!(state.evaluate_bar(&bar(100.0, 110.0, 109.0), Some(2.0), None), None);
        // Bar 2: dips to 105.5 <= 106 -> fires atr_trailing_stop
        let sig = state.evaluate_bar(&bar(105.5, 108.0, 106.0), Some(2.0), None);
        assert!(matches!(
            sig,
            Some(ExitSignal::FullExit {
                reason: "atr_trailing_stop",
                ..
            })
        ));
    }

    #[test]
    fn partial_tp_legs_scale_out_and_lock_breakeven() {
        let policy = ExitPolicyConfig {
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
        };
        let mut state = ExitEngineState::new(Direction::Long, 100.0, None, policy);
        let sig1 = state.evaluate_bar(&bar(99.0, 105.5, 104.0), None, None);
        assert!(matches!(
            sig1,
            Some(ExitSignal::PartialExit {
                leg_index: 0,
                close_fraction_of_remaining,
                ..
            }) if (close_fraction_of_remaining - 0.5).abs() < 1e-6
        ));
        assert!(state.breakeven_activated);

        // Pulling back to 99.5 hits breakeven SL at 100.0
        let sig2 = state.evaluate_bar(&bar(99.5, 102.0, 100.5), None, None);
        assert!(matches!(
            sig2,
            Some(ExitSignal::FullExit {
                reason: "stop_loss",
                ..
            })
        ));
    }

    #[test]
    fn vol_adjusted_time_exit_triggers_earlier_under_high_vol() {
        let policy = ExitPolicyConfig {
            enabled: true,
            atr_trailing_stop: None,
            vol_adjusted_time_exit: Some(VolAdjustedTimeExit {
                enabled: true,
                base_bars: 10,
                min_bars: 3,
                max_bars: 20,
                reference_vol_pct: 1.0,
                vol_scale_strength: 1.0,
            }),
            partial_tp_legs: vec![],
            hard_stop_loss_pct: None,
            hard_stop_loss_atr_mult: None,
            opportunity_cost_min_progress_pct: None,
            opportunity_cost_check_bars: None,
        };
        let mut state = ExitEngineState::new(Direction::Long, 100.0, None, policy);
        // At 2.5x vol -> 10 / 2.5 = 4 bars
        for _ in 0..3 {
            assert_eq!(state.evaluate_bar(&bar(99.5, 100.5, 100.0), None, Some(2.5)), None);
        }
        let sig = state.evaluate_bar(&bar(99.5, 100.5, 100.0), None, Some(2.5));
        assert!(matches!(
            sig,
            Some(ExitSignal::FullExit {
                reason: "vol_time_exit",
                ..
            })
        ));
    }
}
