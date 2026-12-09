use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DecisionMode {
    #[default]
    Agentic,
    Mechanistic,
}

impl DecisionMode {
    pub fn is_agentic(&self) -> bool {
        *self == DecisionMode::Agentic
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EntryDirection {
    Long,
    Short,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EntryRule {
    pub signal_name: String,
    pub direction: EntryDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditions: Option<xvision_filters::ConditionTree>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClosePolicy {
    StopLoss {
        pct: f64,
    },
    TakeProfit {
        pct: f64,
    },
    TrailingStop {
        pct: f64,
    },
    /// Exit after this many completed strategy decision cycles. With a 5m
    /// decision cadence, `bars` is measured in 5m bars (12 = one hour).
    TimeExit {
        bars: u32,
    },
    TargetPnl {
        usd: f64,
    },
    SignalExit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conditions: Option<xvision_filters::ConditionTree>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direction: Option<EntryDirection>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExitReason {
    StopLoss,
    TakeProfit,
    TrailingStop,
    TimeExpiry,
    Signal,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VetoDemo {
    pub direction: String,
    pub signal_name: String,
    pub features_json: String,
    pub action: String,
    pub size_mult: f64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rationale: String,
}

fn default_veto_enabled() -> bool {
    true
}

fn default_max_size_mult() -> f64 {
    1.0
}

fn default_onnx_threshold() -> f64 {
    0.52
}

fn default_quarter_kelly_p_max() -> f64 {
    0.80
}

fn default_quarter_kelly_min_mult() -> f64 {
    0.25
}

fn default_quarter_kelly_max_mult() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SizingCurve {
    /// Quarter-Kelly linear ramp: skip (`None`) when `p_win < threshold`, and
    /// scale smoothly from `min_size_mult` at `threshold` up to
    /// `max_size_mult` as `p_win -> p_max`.
    QuarterKelly {
        #[serde(default = "default_quarter_kelly_p_max")]
        p_max: f64,
        #[serde(default = "default_quarter_kelly_min_mult")]
        min_size_mult: f64,
        #[serde(default = "default_quarter_kelly_max_mult")]
        max_size_mult: f64,
    },
    /// Linear ramp from `0.0` at `threshold` up to `max_size_mult` at `1.0`.
    Linear {
        #[serde(default = "default_max_size_mult")]
        max_size_mult: f64,
    },
    /// Constant multiplier whenever `p_win >= threshold`.
    Step {
        #[serde(default = "default_max_size_mult")]
        size_mult: f64,
    },
}

impl Default for SizingCurve {
    fn default() -> Self {
        Self::QuarterKelly {
            p_max: default_quarter_kelly_p_max(),
            min_size_mult: default_quarter_kelly_min_mult(),
            max_size_mult: default_quarter_kelly_max_mult(),
        }
    }
}

impl SizingCurve {
    /// Map calibrated `p_win` and decision `threshold` to `Some(size_mult)`,
    /// or `None` when the trade should be vetoed (`p_win < threshold`).
    pub fn size_mult(&self, p_win: f64, threshold: f64) -> Option<f64> {
        if !p_win.is_finite() || !threshold.is_finite() || p_win < threshold {
            return None;
        }
        let mult = match *self {
            Self::QuarterKelly {
                p_max,
                min_size_mult,
                max_size_mult,
            } => {
                let hi = p_max.max(threshold + 1e-6);
                let frac = ((p_win - threshold) / (hi - threshold)).clamp(0.0, 1.0);
                let lo_m = min_size_mult.clamp(0.0, 2.0);
                let hi_m = max_size_mult.clamp(lo_m, 2.0);
                lo_m + frac * (hi_m - lo_m)
            }
            Self::Linear { max_size_mult } => {
                let denom = (1.0 - threshold).max(1e-6);
                let frac = ((p_win - threshold) / denom).clamp(0.0, 1.0);
                frac * max_size_mult.clamp(0.0, 2.0)
            }
            Self::Step { size_mult } => size_mult.clamp(0.0, 2.0),
        };
        if !mult.is_finite() || mult <= 0.0 {
            None
        } else {
            Some(mult)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VetoBackend {
    LlmSlot(VetoSlotConfig),
    OnnxMetaModel {
        #[serde(default = "default_veto_enabled")]
        enabled: bool,
        path: String,
        #[serde(default = "default_onnx_threshold")]
        threshold: f64,
        #[serde(default)]
        sizing_curve: SizingCurve,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feature_names: Option<Vec<String>>,
    },
}

impl VetoBackend {
    pub fn is_enabled(&self) -> bool {
        match self {
            Self::LlmSlot(slot) => slot.enabled,
            Self::OnnxMetaModel { enabled, .. } => *enabled,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VetoSlotConfig {
    #[serde(default = "default_veto_enabled")]
    pub enabled: bool,
    pub provider: String,
    pub model: String,
    pub instruction: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub demos: Vec<VetoDemo>,
    #[serde(default = "default_max_size_mult")]
    pub max_size_mult: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_optimizer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiled_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct MechanisticConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entry_rules: Vec<EntryRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub close_policies: Vec<ClosePolicy>,
    /// Optional UTC entry session, formatted as an inclusive start/exclusive
    /// end hour range such as `"18-24"`. Session restrictions apply only to
    /// flat-to-position entries. Close policies remain active at all times.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_session_utc: Option<String>,
    /// Optional Stage-B DSPy causal veto/sizing overlay evaluated on flat entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub veto_slot: Option<VetoSlotConfig>,
    /// Optional unified Stage-B veto/sizing backend (supports in-process
    /// sub-ms ONNX meta-labeling or LLM veto slot). Takes precedence over
    /// `veto_slot` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub veto_backend: Option<VetoBackend>,
}

impl MechanisticConfig {
    pub fn has_rules(&self) -> bool {
        !self.entry_rules.is_empty() || !self.close_policies.is_empty()
    }

    pub fn effective_veto_backend(&self) -> Option<VetoBackend> {
        self.veto_backend
            .clone()
            .or_else(|| self.veto_slot.clone().map(VetoBackend::LlmSlot))
    }

    pub fn has_rule_conditions(&self) -> bool {
        self.entry_rules.iter().any(|r| r.conditions.is_some())
            || self
                .close_policies
                .iter()
                .any(|p| matches!(p, ClosePolicy::SignalExit { conditions: Some(_), .. }))
    }
}
/// Infer the trend branch from the same resampled filter context used by both
/// executor paths. The payload may be wrapped under `context`,
/// `filter_context`, or `indicator_snapshot`.
pub fn trend_from_filter_context(
    filter_context: Option<&serde_json::Value>,
    current_price: f64,
) -> Option<bool> {
    let value = filter_context?;
    let number = |key: &str| find_indicator_number(value, key);
    let close = number("close").or_else(|| current_price.is_finite().then_some(current_price))?;
    let ema_21 = number("ema_21")?;
    Some(close > ema_21)
}

fn find_indicator_number(value: &serde_json::Value, key: &str) -> Option<f64> {
    if let Some(number) = value.get(key).and_then(serde_json::Value::as_f64) {
        return Some(number);
    }
    for wrapper in ["context", "filter_context", "indicator_snapshot", "indicators"] {
        if let Some(child) = value.get(wrapper) {
            if let Some(number) = find_indicator_number(child, key) {
                return Some(number);
            }
        }
    }
    None
}
/// Select an entry rule: a single rule pins direction; a long/short pair
/// follows the trend inferred from the active filter context.
pub fn select_entry_rule(config: &MechanisticConfig, trend_long: Option<bool>) -> Option<&EntryRule> {
    if config.entry_rules.len() <= 1 {
        return config.entry_rules.first();
    }
    trend_long
        .map(|long| {
            if long {
                EntryDirection::Long
            } else {
                EntryDirection::Short
            }
        })
        .and_then(|direction| config.entry_rules.iter().find(|rule| rule.direction == direction))
        .or_else(|| config.entry_rules.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mechanistic_config_has_rules_with_entry() {
        let cfg = MechanisticConfig {
            entry_rules: vec![EntryRule {
                signal_name: "ma_cross".into(),
                direction: EntryDirection::Long,
                conditions: None,
            }],
            close_policies: vec![],
            entry_session_utc: None,
            veto_slot: None,
            veto_backend: None,
        };
        assert!(cfg.has_rules());
    }

    #[test]
    fn mechanistic_config_has_rules_with_policy() {
        let cfg = MechanisticConfig {
            entry_rules: vec![],
            close_policies: vec![ClosePolicy::StopLoss { pct: 2.0 }],
            entry_session_utc: None,
            veto_slot: None,
            veto_backend: None,
        };
        assert!(cfg.has_rules());
    }

    #[test]
    fn mechanistic_config_empty_has_no_rules() {
        assert!(!MechanisticConfig::default().has_rules());
    }

    #[test]
    fn decision_mode_default_is_agentic() {
        assert_eq!(DecisionMode::default(), DecisionMode::Agentic);
        assert!(DecisionMode::Agentic.is_agentic());
        assert!(!DecisionMode::Mechanistic.is_agentic());
    }
    #[test]
    fn paired_entry_rules_follow_wrapped_filter_context() {
        let cfg = MechanisticConfig {
            entry_rules: vec![
                EntryRule {
                    signal_name: "long".into(),
                    direction: EntryDirection::Long,
                    conditions: None,
                },
                EntryRule {
                    signal_name: "short".into(),
                    direction: EntryDirection::Short,
                    conditions: None,
                },
            ],
            close_policies: vec![],
            entry_session_utc: None,
            veto_slot: None,
            veto_backend: None,
        };
        let context = serde_json::json!({
            "filter_context": {"context": {"close": 90.0, "ema_21": 100.0}}
        });
        let trend = trend_from_filter_context(Some(&context), 999.0);
        assert_eq!(trend, Some(false));
        assert_eq!(
            select_entry_rule(&cfg, trend).map(|rule| &rule.direction),
            Some(&EntryDirection::Short)
        );
    }

    #[test]
    fn close_policy_roundtrips_json() {
        let tree = xvision_filters::ConditionTree::All(vec![xvision_filters::ConditionItem::Leaf(
            xvision_filters::Condition {
                lhs: xvision_filters::Operand::Indicator(xvision_filters::IndicatorRef::close()),
                op: xvision_filters::Operator::Gt,
                rhs: xvision_filters::Operand::Numeric(100.0),
            },
        )]);
        let policies = [
            ClosePolicy::StopLoss { pct: 2.5 },
            ClosePolicy::TakeProfit { pct: 5.0 },
            ClosePolicy::TrailingStop { pct: 1.5 },
            ClosePolicy::TimeExit { bars: 20 },
            ClosePolicy::TargetPnl { usd: 100.0 },
            ClosePolicy::SignalExit {
                conditions: Some(tree.clone()),
                direction: Some(EntryDirection::Long),
            },
        ];
        for policy in &policies {
            let json = serde_json::to_string(policy).unwrap();
            let back: ClosePolicy = serde_json::from_str(&json).unwrap();
            assert_eq!(&back, policy);
        }

        let rule = EntryRule {
            signal_name: "long_momentum".into(),
            direction: EntryDirection::Long,
            conditions: Some(tree),
        };
        let json = serde_json::to_string(&rule).unwrap();
        let back: EntryRule = serde_json::from_str(&json).unwrap();
        assert_eq!(back, rule);
    }

    #[test]
    fn sizing_curve_quarter_kelly_vetoes_and_scales() {
        let curve = SizingCurve::default();
        assert_eq!(curve.size_mult(0.519, 0.52), None);
        assert_eq!(curve.size_mult(f64::NAN, 0.52), None);
        let at_thr = curve.size_mult(0.52, 0.52).unwrap();
        assert!((at_thr - 0.25).abs() < 1e-9);
        let mid = curve.size_mult(0.66, 0.52).unwrap();
        assert!((mid - 0.625).abs() < 1e-9);
        let at_max = curve.size_mult(0.80, 0.52).unwrap();
        assert!((at_max - 1.0).abs() < 1e-9);
        let above = curve.size_mult(0.95, 0.52).unwrap();
        assert!((above - 1.0).abs() < 1e-9);
    }

    #[test]
    fn veto_backend_onnx_roundtrips_and_takes_precedence() {
        let onnx = VetoBackend::OnnxMetaModel {
            enabled: true,
            path: "models/btc_meta.onnx".into(),
            threshold: 0.52,
            sizing_curve: SizingCurve::default(),
            feature_names: Some(vec!["direction_long".into(), "rsi_14".into()]),
        };
        let json = serde_json::to_string(&onnx).unwrap();
        assert!(json.contains("\"kind\":\"onnx_meta_model\""));
        let back: VetoBackend = serde_json::from_str(&json).unwrap();
        assert_eq!(back, onnx);

        let slot = VetoSlotConfig {
            enabled: true,
            provider: "vertex-ai".into(),
            model: "google/gemini-3.8-flash".into(),
            instruction: "check".into(),
            demos: vec![],
            max_size_mult: 1.0,
            artifact_optimizer: None,
            compiled_at: None,
        };
        let mut cfg = MechanisticConfig {
            veto_slot: Some(slot.clone()),
            ..Default::default()
        };
        assert_eq!(cfg.effective_veto_backend(), Some(VetoBackend::LlmSlot(slot)));
        cfg.veto_backend = Some(onnx.clone());
        assert_eq!(cfg.effective_veto_backend(), Some(onnx));
    }
}
