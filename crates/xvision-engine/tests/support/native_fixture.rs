//! Deterministic native model turns; optional JSONL capture of actual user prompts.
#![allow(dead_code)]
use serde_json::{json, Value};
use std::{
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use xvision_engine::agent::{
    genai_dispatch::{EventStream, StreamEvent, StreamLlmDispatch, StreamRequest},
    llm::{ContentBlock, StopReason},
};

pub const HOLD: &str = r#"{"action":"hold","conviction":0.5,"justification":"fixture"}"#;

pub fn hold_stream() -> Arc<dyn StreamLlmDispatch> {
    stream(json!(HOLD), None)
}

pub fn stream(decisions: Value, capture: Option<PathBuf>) -> Arc<dyn StreamLlmDispatch> {
    Arc::new(Fixture {
        decisions: Mutex::new(decisions),
        capture,
    })
}

struct Fixture {
    decisions: Mutex<Value>,
    capture: Option<PathBuf>,
}

#[async_trait::async_trait]
impl StreamLlmDispatch for Fixture {
    fn provider_name(&self) -> &str {
        "anthropic"
    }
    async fn stream(&self, req: StreamRequest) -> anyhow::Result<EventStream> {
        let req = req.request;
        let router = req
            .tools
            .iter()
            .any(|t| t.name == "submit_decision" && t.input_schema.to_string().contains("target_role"));
        let role = req
            .system_prompt
            .split_whitespace()
            .find_map(|s| s.strip_prefix("role="))
            .unwrap_or(if router { "router" } else { "trader" });
        if let Some(path) = &self.capture {
            let prompt = req
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let mut file = std::fs::OpenOptions::new().append(true).create(true).open(path)?;
            writeln!(file, "{}", json!({"role":role,"prompt":prompt}))?;
        }
        let mut decisions = self.decisions.lock().unwrap();
        let choice = if decisions.is_object() {
            decisions
                .get_mut(role)
                .ok_or_else(|| anyhow::anyhow!("no fixture decision for {role}"))?
        } else {
            &mut *decisions
        };
        let next = match choice.as_array_mut() {
            Some(xs) if xs.len() > 1 => xs.remove(0),
            Some(xs) => xs
                .first()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("empty decision script"))?,
            None => choice.clone(),
        };
        let text = next
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("fixture decision is not text"))?;
        let event = match serde_json::from_str::<Value>(text) {
            Ok(input) if input.is_object() => StreamEvent::ToolCall {
                id: "decision".into(),
                name: "submit_decision".into(),
                input,
            },
            _ => StreamEvent::TextDelta(text.to_owned()),
        };
        Ok(Box::pin(futures::stream::iter(
            [
                event,
                StreamEvent::Usage {
                    input_tokens: 11,
                    output_tokens: 7,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd: None,
                },
                StreamEvent::Finish {
                    stop_reason: StopReason::EndTurn,
                    raw_reason: None,
                    error: None,
                },
            ]
            .into_iter()
            .map(Ok),
        )))
    }
}
