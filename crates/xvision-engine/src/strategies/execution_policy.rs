//! Execution Policy Layer (strategy option).
//!
//! Selects between passive maker limit orders (GTX / POST_ONLY) and taker
//! market orders based on quoted spread (bps) and order urgency, reducing fee
//! drag on perpetual venues such as Aster and Orderly.

use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_max_spread_bps_for_taker() -> f64 {
    6.0
}

fn default_min_spread_bps_for_maker() -> f64 {
    3.0
}

fn default_maker_price_offset_bps() -> f64 {
    1.5
}

fn default_maker_timeout_secs() -> u64 {
    15
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPolicyMode {
    #[default]
    Auto,
    MakerPreferred,
    TakerAlways,
    MakerOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
#[serde(rename_all = "snake_case")]
pub enum OrderUrgency {
    Low,
    #[default]
    Normal,
    High,
    Emergency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOrderKind {
    MakerLimit,
    TakerMarket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggressorKind {
    Maker,
    Taker,
}

/// Strategy-level Execution Policy options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct ExecutionPolicyConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub mode: ExecutionPolicyMode,
    /// In `Auto` mode, spreads wider than this trigger passive maker quotes
    /// even for normal urgency to avoid crossing wide spreads.
    #[serde(default = "default_max_spread_bps_for_taker")]
    pub max_spread_bps_for_taker: f64,
    /// Minimum spread (bps) above which `Auto` prefers maker limit orders.
    #[serde(default = "default_min_spread_bps_for_maker")]
    pub min_spread_bps_for_maker: f64,
    /// Passive offset from reference price in basis points when quoting maker limits.
    #[serde(default = "default_maker_price_offset_bps")]
    pub maker_price_offset_bps: f64,
    #[serde(default = "default_maker_timeout_secs")]
    pub maker_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub fallback_to_taker: bool,
    /// Enforce post-only (`GTX` on Aster, `POST_ONLY` on Orderly) on maker limit orders.
    #[serde(default = "default_true")]
    pub post_only: bool,
    #[serde(default = "default_entry_urgency")]
    pub entry_urgency: OrderUrgency,
    #[serde(default = "default_tp_urgency")]
    pub tp_urgency: OrderUrgency,
    #[serde(default = "default_sl_urgency")]
    pub sl_urgency: OrderUrgency,
}

fn default_entry_urgency() -> OrderUrgency {
    OrderUrgency::Normal
}

fn default_tp_urgency() -> OrderUrgency {
    OrderUrgency::Low
}

fn default_sl_urgency() -> OrderUrgency {
    OrderUrgency::High
}

impl Default for ExecutionPolicyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: ExecutionPolicyMode::Auto,
            max_spread_bps_for_taker: default_max_spread_bps_for_taker(),
            min_spread_bps_for_maker: default_min_spread_bps_for_maker(),
            maker_price_offset_bps: default_maker_price_offset_bps(),
            maker_timeout_secs: default_maker_timeout_secs(),
            fallback_to_taker: true,
            post_only: true,
            entry_urgency: default_entry_urgency(),
            tp_urgency: default_tp_urgency(),
            sl_urgency: default_sl_urgency(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionDecision {
    pub order_kind: ExecutionOrderKind,
    pub limit_price: Option<f64>,
    pub post_only: bool,
    pub aggressor: AggressorKind,
    pub reason: String,
}

fn passive_limit_price(reference_price: f64, side_is_buy: bool, offset_bps: f64) -> f64 {
    let frac = offset_bps.max(0.0) / 10_000.0;
    if side_is_buy {
        (reference_price * (1.0 - frac)).max(1e-8)
    } else {
        reference_price * (1.0 + frac)
    }
}

/// Deterministically resolve whether an order should be placed as a passive
/// maker limit or an immediate taker market order.
pub fn resolve_execution_decision(
    policy: &ExecutionPolicyConfig,
    spread_bps: f64,
    urgency: OrderUrgency,
    side_is_buy: bool,
    reference_price: f64,
) -> ExecutionDecision {
    if !policy.enabled || policy.mode == ExecutionPolicyMode::TakerAlways {
        return ExecutionDecision {
            order_kind: ExecutionOrderKind::TakerMarket,
            limit_price: None,
            post_only: false,
            aggressor: AggressorKind::Taker,
            reason: if !policy.enabled {
                "execution policy disabled -> taker market".into()
            } else {
                "mode=taker_always -> taker market".into()
            },
        };
    }

    if urgency == OrderUrgency::Emergency
        || (urgency == OrderUrgency::High && policy.mode != ExecutionPolicyMode::MakerOnly)
    {
        return ExecutionDecision {
            order_kind: ExecutionOrderKind::TakerMarket,
            limit_price: None,
            post_only: false,
            aggressor: AggressorKind::Taker,
            reason: format!("urgency={urgency:?} -> taker market"),
        };
    }

    let make_limit = |reason: String| {
        let lp = passive_limit_price(reference_price, side_is_buy, policy.maker_price_offset_bps);
        ExecutionDecision {
            order_kind: ExecutionOrderKind::MakerLimit,
            limit_price: Some(lp),
            post_only: policy.post_only,
            aggressor: AggressorKind::Maker,
            reason,
        }
    };

    match policy.mode {
        ExecutionPolicyMode::MakerOnly => {
            make_limit("mode=maker_only -> passive maker limit".into())
        }
        ExecutionPolicyMode::MakerPreferred => make_limit(format!(
            "mode=maker_preferred with urgency={urgency:?} -> passive maker limit"
        )),
        ExecutionPolicyMode::Auto => {
            if urgency == OrderUrgency::Low
                || spread_bps >= policy.min_spread_bps_for_maker
                || spread_bps > policy.max_spread_bps_for_taker
            {
                make_limit(format!(
                    "auto: spread={spread_bps:.2}bps urgency={urgency:?} -> passive maker limit"
                ))
            } else {
                ExecutionDecision {
                    order_kind: ExecutionOrderKind::TakerMarket,
                    limit_price: None,
                    post_only: false,
                    aggressor: AggressorKind::Taker,
                    reason: format!(
                        "auto: tight spread {spread_bps:.2}bps < {:.2}bps -> taker market",
                        policy.min_spread_bps_for_maker
                    ),
                }
            }
        }
        ExecutionPolicyMode::TakerAlways => unreachable!(),
    }
}

pub fn validate_execution_policy(cfg: &ExecutionPolicyConfig) -> Result<(), String> {
    if !cfg.max_spread_bps_for_taker.is_finite() || cfg.max_spread_bps_for_taker < 0.0 {
        return Err("execution_policy.max_spread_bps_for_taker must be >= 0".into());
    }
    if !cfg.min_spread_bps_for_maker.is_finite() || cfg.min_spread_bps_for_maker < 0.0 {
        return Err("execution_policy.min_spread_bps_for_maker must be >= 0".into());
    }
    if !cfg.maker_price_offset_bps.is_finite() || cfg.maker_price_offset_bps < 0.0 {
        return Err("execution_policy.maker_price_offset_bps must be >= 0".into());
    }
    if cfg.fallback_to_taker && cfg.maker_timeout_secs == 0 {
        return Err(
            "execution_policy.maker_timeout_secs must be > 0 when fallback_to_taker is true".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_mode_picks_maker_on_wide_spread_and_taker_on_high_urgency() {
        let cfg = ExecutionPolicyConfig::default();

        let wide = resolve_execution_decision(&cfg, 5.0, OrderUrgency::Normal, true, 100.0);
        assert_eq!(wide.order_kind, ExecutionOrderKind::MakerLimit);
        assert_eq!(wide.aggressor, AggressorKind::Maker);
        assert!(wide.limit_price.unwrap() < 100.0);
        assert!(wide.post_only);

        let tight = resolve_execution_decision(&cfg, 1.0, OrderUrgency::Normal, true, 100.0);
        assert_eq!(tight.order_kind, ExecutionOrderKind::TakerMarket);
        assert_eq!(tight.aggressor, AggressorKind::Taker);

        let urgent = resolve_execution_decision(&cfg, 10.0, OrderUrgency::High, false, 100.0);
        assert_eq!(urgent.order_kind, ExecutionOrderKind::TakerMarket);
    }
}
