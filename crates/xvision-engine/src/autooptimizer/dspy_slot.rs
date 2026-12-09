//! Runtime Stage-B DSPy causal veto/sizing evaluator and artifact loader.
//!
//! Loads a `CompiledVetoArtifact` produced by `dspy/src/xvision_dspy/compile.py`,
//! converts it into `VetoSlotConfig`, and executes deterministic single-turn
//! (`temperature = 0.0`) entry veto/sizing decisions inside `backtest.rs`.

use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::llm::{LlmDispatch, LlmRequest, Message};
use crate::autooptimizer::wakeup_cohort::validate_causal_features;
use crate::strategies::mechanistic::{VetoDemo, VetoSlotConfig};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledVetoArtifact {
    pub schema_version: u32,
    pub strategy_id: String,
    pub optimizer: String,
    pub model: String,
    pub instruction: String,
    #[serde(default)]
    pub demos: Vec<VetoDemo>,
    #[serde(default)]
    pub train_score: f64,
    #[serde(default)]
    pub val_score: f64,
    #[serde(default)]
    pub baseline_val_score: f64,
    #[serde(default)]
    pub train_count: usize,
    #[serde(default)]
    pub val_count: usize,
    #[serde(default)]
    pub compiled_at: String,
    #[serde(default)]
    pub feature_keys: Vec<String>,
}

impl CompiledVetoArtifact {
    pub fn load_from_path(path: &Path) -> anyhow::Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("read compiled veto artifact {}", path.display()))?;
        let artifact: Self = serde_json::from_str(&raw)
            .with_context(|| format!("parse compiled veto artifact {}", path.display()))?;
        if artifact.instruction.trim().is_empty() {
            anyhow::bail!("compiled artifact instruction must not be empty");
        }
        Ok(artifact)
    }

    pub fn into_slot_config(
        self,
        provider: String,
        model_override: Option<String>,
        max_size_mult: f64,
    ) -> VetoSlotConfig {
        VetoSlotConfig {
            enabled: true,
            provider,
            model: model_override.unwrap_or(self.model),
            instruction: self.instruction,
            demos: self.demos,
            max_size_mult: max_size_mult.clamp(0.1, 2.0),
            artifact_optimizer: Some(self.optimizer),
            compiled_at: Some(self.compiled_at),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VetoDecision {
    pub action: String,
    pub size_mult: f64,
    pub rationale: String,
    pub vetoed: bool,
}

fn extract_json_object(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if v.is_object() {
            return Some(v);
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&trimmed[start..=end])
        .ok()
        .filter(|v| v.is_object())
}

pub fn parse_veto_response_text(raw: &str, max_size_mult: f64) -> VetoDecision {
    let Some(obj) = extract_json_object(raw) else {
        tracing::warn!("veto_slot returned non-JSON response; defaulting to fail-open take");
        return VetoDecision {
            action: "take".into(),
            size_mult: 1.0_f64.min(max_size_mult),
            rationale: "parse_fallback".into(),
            vetoed: false,
        };
    };
    let action_raw = obj
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("take")
        .trim()
        .to_ascii_lowercase();
    let mult_raw = obj
        .get("size_mult")
        .and_then(|v| v.as_f64())
        .unwrap_or(if action_raw == "veto" { 0.0 } else { 1.0 });
    let rationale = obj
        .get("rationale")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let is_veto_action = matches!(
        action_raw.as_str(),
        "veto" | "skip" | "reject" | "hold" | "false" | "0"
    );
    let clamped = if !mult_raw.is_finite() {
        1.0_f64.min(max_size_mult)
    } else {
        mult_raw.clamp(0.0, max_size_mult)
    };
    if is_veto_action || clamped <= 0.05 {
        VetoDecision {
            action: "veto".into(),
            size_mult: 0.0,
            rationale,
            vetoed: true,
        }
    } else {
        VetoDecision {
            action: "take".into(),
            size_mult: clamped,
            rationale,
            vetoed: false,
        }
    }
}

/// Detailed outcome from Stage-B LLM veto evaluation including token/latency telemetry.
#[derive(Debug, Clone)]
pub struct StageBVetoOutcome {
    pub decision: VetoDecision,
    pub model: String,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub latency_us: u128,
    pub parse_fallback: bool,
    pub response_text: String,
}

/// Evaluate a flat-entry signal through the compiled DSPy veto/sizing module using
/// strictly causal features and deterministic `temperature = 0.0`, returning full telemetry.
pub async fn evaluate_veto_slot_detailed(
    dispatch: &dyn LlmDispatch,
    slot: &VetoSlotConfig,
    direction: &str,
    signal_name: &str,
    features: &Value,
) -> anyhow::Result<StageBVetoOutcome> {
    if let Some(obj) = features.as_object() {
        validate_causal_features(obj)?;
    }

    let mut demos_block = String::new();
    for (idx, demo) in slot.demos.iter().take(6).enumerate() {
        demos_block.push_str(&format!(
            "\nExample {}:\nInput: {{\"direction\": {:?}, \"signal_name\": {:?}, \"features\": {}}}\nOutput: {{\"action\": {:?}, \"size_mult\": {}, \"rationale\": {:?}}}\n",
            idx + 1,
            demo.direction,
            demo.signal_name,
            demo.features_json,
            demo.action,
            demo.size_mult,
            demo.rationale,
        ));
    }

    let system_prompt = format!(
        "{}\n\nRespond ONLY with a single JSON object matching {{\"action\": \"take\"|\"veto\", \"size_mult\": <number 0.0..{:.2}>, \"rationale\": \"<short reason>\"}}.{}",
        slot.instruction.trim(),
        slot.max_size_mult,
        demos_block,
    );
    let user_prompt = serde_json::json!({
        "direction": direction,
        "signal_name": signal_name,
        "features": features,
    })
    .to_string();

    let req = LlmRequest {
        model: slot.model.clone(),
        system_prompt,
        messages: vec![Message::user_text(user_prompt)],
        max_tokens: Some(256),
        tools: Vec::new(),
        temperature: Some(0.0),
        response_schema: None,
        cache_control: None,
        force_json: true,
    };
    let started = std::time::Instant::now();
    let resp = dispatch.complete(req).await?;
    let latency_us = started.elapsed().as_micros();
    let response_text = resp.text();
    let decision = parse_veto_response_text(&response_text, slot.max_size_mult);
    let parse_fallback = decision.rationale == "parse_fallback";
    Ok(StageBVetoOutcome {
        decision,
        model: slot.model.clone(),
        input_tokens: resp.input_tokens,
        output_tokens: resp.output_tokens,
        latency_us,
        parse_fallback,
        response_text,
    })
}

/// Evaluate a flat-entry signal through the compiled DSPy veto/sizing module using
/// strictly causal features and deterministic `temperature = 0.0`.
pub async fn evaluate_veto_slot(
    dispatch: &dyn LlmDispatch,
    slot: &VetoSlotConfig,
    direction: &str,
    signal_name: &str,
    features: &Value,
) -> anyhow::Result<VetoDecision> {
    evaluate_veto_slot_detailed(dispatch, slot, direction, signal_name, features)
        .await
        .map(|o| o.decision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::llm::MockDispatch;

    #[test]
    fn parse_veto_response_clamps_and_respects_veto() {
        let take = parse_veto_response_text(
            r#"{"action":"TAKE","size_mult":2.5,"rationale":"strong momentum"}"#,
            1.0,
        );
        assert!(!take.vetoed);
        assert_eq!(take.action, "take");
        assert_eq!(take.size_mult, 1.0);

        let veto = parse_veto_response_text(
            r#"```json
            {"action":"veto","size_mult":0.8,"rationale":"bearish divergence"}
            ```"#,
            1.0,
        );
        assert!(veto.vetoed);
        assert_eq!(veto.action, "veto");
        assert_eq!(veto.size_mult, 0.0);

        let tiny = parse_veto_response_text(r#"{"action":"take","size_mult":0.01}"#, 1.0);
        assert!(tiny.vetoed);
    }

    #[tokio::test]
    async fn evaluate_veto_slot_rejects_future_leak_features_and_runs_temperature_zero() {
        let cfg = VetoSlotConfig {
            enabled: true,
            provider: "test".into(),
            model: "test-model".into(),
            instruction: "Evaluate closed-bar features.".into(),
            demos: vec![],
            max_size_mult: 1.0,
            artifact_optimizer: Some("bootstrap".into()),
            compiled_at: None,
        };
        let dispatch = MockDispatch::echo(r#"{"action":"veto","size_mult":0.0,"rationale":"chop"}"#);

        let bad_features = serde_json::json!({"close": 100.0, "next_bar_open": 101.0});
        assert!(
            evaluate_veto_slot(&dispatch, &cfg, "long", "rsi", &bad_features)
                .await
                .is_err()
        );

        let ok_features = serde_json::json!({"close": 100.0, "rsi_14": 31.0});
        let res = evaluate_veto_slot(&dispatch, &cfg, "long", "rsi", &ok_features)
            .await
            .unwrap();
        assert!(res.vetoed);
    }
}
