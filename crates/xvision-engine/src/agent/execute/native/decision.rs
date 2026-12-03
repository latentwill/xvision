use super::*;
use crate::agent::llm::{ContentBlock, ToolDefinition};
use crate::eval::executor::trader_output::extract_last_trader_output_json;
use crate::tools::ToolName;
use serde_json::json;
use std::sync::LazyLock;

pub(super) fn sanitize(prompt: &mut String) {
    static CONFLICT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)output[^\n]*json[^\n]*only|strict\s+json|json\s+only|output\s+json").unwrap()
    });
    if !prompt.contains("JSON text is also accepted") && CONFLICT.is_match(prompt) {
        prompt.push_str("\n\nIMPORTANT: Prefer the submit_decision tool when your model can call tools. JSON text is also accepted: if you cannot call the tool, output exactly one JSON object matching the decision schema, with no prose or markdown.");
    }
}

pub(in crate::agent::execute) fn definitions(
    names: &[String],
    registry: &ToolRegistry,
    schema: Option<&ResponseSchema>,
) -> Vec<ToolDefinition> {
    let mut defs = Vec::<ToolDefinition>::with_capacity(names.len() + usize::from(schema.is_some()));
    for name in names {
        if name == SUBMIT_DECISION_TOOL || defs.iter().any(|def| &def.name == name) {
            continue;
        }
        if let Some(tool) = registry.get(&ToolName::new(name.clone())) {
            let desc = tool.descriptor();
            defs.push(ToolDefinition {
                name: desc.name,
                description: desc.description,
                input_schema: desc.input_schema,
            });
        }
    }
    if let Some(schema) = schema {
        defs.push(ToolDefinition {
        name: SUBMIT_DECISION_TOOL.into(),
        description: "Submit your final structured decision as a single JSON object matching the provided schema. Call this exactly once; the call completes the run.".into(),
        input_schema: schema.schema.clone(),
    });
    }
    defs
}

pub(in crate::agent::execute) fn repair_prompt(schema: &ResponseSchema) -> String {
    if schema.name == "trader_output" {
        raw_json_repair_prompt()
    } else {
        format!("Call submit_decision, or output exactly one JSON object matching this schema. No prose or markdown.\n{}", schema.schema)
    }
}
pub(in crate::agent::execute) enum Decision {
    Accepted(String),
    Continue,
    Missing,
}
impl NativeRun {
    pub(in crate::agent::execute) async fn decision(
        &self,
        resp: &LlmResponse,
        schema: &ResponseSchema,
        upstream: &Value,
    ) -> anyhow::Result<Decision> {
        for block in &resp.content {
            if let ContentBlock::ToolUse { name, input, .. } = block {
                if name != SUBMIT_DECISION_TOOL {
                    continue;
                }
                if !input.is_object() {
                    return Err(NativeRuntimeError::InvalidDecision.into());
                }
                let text = serde_json::to_string(input)?;
                self.terminal(&text).await?;
                if let Some(obs) = &self.obs {
                    emit_summary(obs, input, self.context.as_ref().unwrap_or(upstream), &text).await;
                }
                return Ok(Decision::Accepted(text));
            }
        }
        if resp
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
        {
            return Ok(Decision::Continue);
        }
        let (clean, _) = strip_and_capture_think_blocks(&resp.text());
        let json = if schema.name == "trader_output" {
            extract_last_trader_output_json(&clean)
        } else {
            serde_json::from_str::<Value>(&clean)
                .ok()
                .filter(Value::is_object)
                .map(|value| value.to_string())
        };
        match json {
            Some(text) => {
                self.terminal(&text).await?;
                Ok(Decision::Accepted(text))
            }
            None => Ok(Decision::Missing),
        }
    }
}

fn string_field<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| obj.get(key)?.as_str().filter(|s| !s.trim().is_empty()))
}
fn positions(obj: &Value) -> Option<&Value> {
    ["active_positions", "activePositions", "positions", "position"]
        .iter()
        .find_map(|key| obj.get(key))
        .or_else(|| {
            ["active_positions", "activePositions", "positions"]
                .iter()
                .find_map(|key| obj.get("portfolio")?.get(key))
        })
}
fn active(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.),
        Value::String(s) => !matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "none" | "flat" | "no_position"
        ),
        Value::Array(a) => a.iter().any(active),
        Value::Object(obj) => {
            for key in ["qty", "quantity", "size", "position", "net_position", "amount"] {
                if let Some(v) = obj.get(key) {
                    if let Some(n) = v
                        .as_f64()
                        .or_else(|| {
                            v.as_str().and_then(|s| {
                                if s.trim().is_empty() {
                                    Some(0.)
                                } else {
                                    s.trim().parse().ok()
                                }
                            })
                        })
                        .filter(|n| n.is_finite())
                    {
                        return n != 0.;
                    }
                }
            }
            obj.values().any(active)
        }
        _ => false,
    }
}
async fn emit_summary(obs: &ObsEmitter, input: &Value, ctx: &Value, text: &str) {
    let action = string_field(input, &["action", "decision", "side", "order_side"]).unwrap_or("unknown");
    let positions = positions(input)
        .filter(|v| !v.is_null())
        .or_else(|| positions(ctx));
    let outcome = match action.to_ascii_lowercase().as_str() {
        "buy" | "bought" | "long" | "long_open" | "open_long" => "bought",
        "sell" | "sold" | "short" | "short_open" | "open_short" => "sold",
        "close" | "closed" | "exit" | "close_long" | "close_short" => "closed",
        "flat" if positions.is_some_and(active) => "closed",
        "hold" | "held" | "noop" | "no_op" | "none" | "flat" => "held",
        _ => "unknown",
    };
    let mut payload = json!({"action":action,"outcome":outcome,"decision_json":text});
    if let Some(asset) =
        string_field(input, &["asset", "symbol"]).or_else(|| string_field(ctx, &["asset", "symbol"]))
    {
        payload["asset"] = asset.into();
    }
    if let Some(v) = positions {
        payload["active_positions"] = v.clone();
    }
    if let Some(v) = [input, ctx]
        .iter()
        .find_map(|v| v.get("portfolio").filter(|p| p.is_object()))
    {
        payload["portfolio"] = v.clone();
    }
    obs.emit_decision_recorded(action, outcome, payload).await;
}

const SUBMIT_DECISION_TOOL: &str = "submit_decision";

pub(in crate::agent::execute) fn decision_instruction() -> &'static str {
    "Follow the slot instructions. You may call tools to fetch additional data \
     for the current decision asset only. Prefer calling the submit_decision \
     tool with your decision as a JSON argument. If your model cannot call that \
     tool reliably, output exactly one JSON object matching the decision schema; \
     no prose or markdown."
}

fn raw_json_repair_prompt() -> String {
    "Output only a JSON object with your trading decision — no prose, no markdown. \
        Optional bracket keys may be omitted when not needed; if present, use these exact key names:\n\
        {\"action\": \"long_open|short_open|flat|hold\", \"conviction\": 0.0-1.0, \"justification\": \"reason\", \
        \"stop_loss_pct\": 2.0, \"take_profit_pct\": 4.0, \"trailing_stop_pct\": 1.5, \
        \"breakeven_trigger_pct\": 2.0, \"breakeven_offset_pct\": 0.2, \"fade_sl_bars\": 6, \
        \"fade_sl_start_pct\": 3.0, \"fade_sl_end_pct\": 1.0, \"max_bars_held\": 12, \
        \"sl_atr_mult\": 2.0, \"tp_atr_mult\": 3.0, \"tp1_pct\": 3.0, \
        \"tp1_close_fraction\": 0.5, \"tp2_pct\": 6.0}"
        .to_string()
}

/// Strip `<think>…</think>` blocks (case-insensitive) AND return the
/// captured chain-of-thought (WS-17 reasoning capture).
///
/// Called before JSON extraction so reasoning traces don't shadow the
/// decision object. Returns `(clean_body, Option<reasoning>)`:
/// - `clean_body` is byte-identical to the historic strip output (think
///   block removed, trimmed) — the trader still parses the same clean
///   JSON.
/// - `reasoning` is the concatenation of every captured `<think>` inner
///   text (joined with `\n` when a model emits more than one block),
///   trimmed; `None` when no `<think>` block was present.
///
/// The inner text of an UNCLOSED `<think>` (no matching `</think>`) is
/// captured too — the engine treats everything from the tag to end of
/// string as reasoning, so it's surfaced rather than silently dropped.
pub fn strip_and_capture_think_blocks(s: &str) -> (String, Option<String>) {
    let mut result = s.to_string();
    let mut captured: Vec<String> = Vec::new();
    loop {
        let lower = result.to_ascii_lowercase();
        let Some(start) = lower.find("<think>") else { break };
        let after_open = start + "<think>".len();
        match lower[after_open..].find("</think>") {
            Some(rel) => {
                let inner_end = after_open + rel;
                let end = inner_end + "</think>".len();
                let inner = result[after_open..inner_end].trim();
                if !inner.is_empty() {
                    captured.push(inner.to_string());
                }
                result = format!("{}{}", &result[..start], result[end..].trim_start());
            }
            None => {
                // Unclosed <think> — strip everything from the tag to end
                // of string, capturing the partial reasoning.
                let inner = result[after_open..].trim();
                if !inner.is_empty() {
                    captured.push(inner.to_string());
                }
                result = result[..start].trim_end().to_string();
                break;
            }
        }
    }
    let reasoning = if captured.is_empty() {
        None
    } else {
        Some(captured.join("\n"))
    };
    (result.trim().to_string(), reasoning)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_instruction_allows_raw_json_for_weak_tool_callers() {
        let instruction = decision_instruction();
        assert!(instruction.contains("submit_decision"));
        assert!(instruction.contains("JSON object"));
        assert!(!instruction.contains("Do NOT output prose, raw JSON"));
        assert!(!instruction.contains("Outputting text instead of calling the tool will fail"));
    }

    #[test]
    fn raw_json_repair_prompt_mentions_optional_bracket_fields() {
        let prompt = raw_json_repair_prompt();
        assert!(prompt.contains("long_open|short_open|flat|hold"));
        for field in [
            "\"stop_loss_pct\"",
            "\"take_profit_pct\"",
            "\"trailing_stop_pct\"",
            "\"breakeven_trigger_pct\"",
            "\"tp1_close_fraction\"",
            "\"tp2_pct\"",
        ] {
            assert!(prompt.contains(field), "repair prompt missing {field}: {prompt}");
        }
        assert!(
            !prompt.contains("_pct?") && !prompt.contains("_mult?") && !prompt.contains("_bars?"),
            "repair prompt must not show parser-invalid question-mark keys: {prompt}"
        );
    }
}
