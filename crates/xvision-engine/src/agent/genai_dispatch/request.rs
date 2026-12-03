use super::{AdapterKind, StreamRequest};
use crate::agent::llm::{
    resolve_cache_control, sanitize_openai_tool_schema, ContentBlock, Message, CACHE_HINT_EMITTED_CALLS,
};
use anyhow::{bail, Context, Result};
use genai::chat::{
    CacheControl, ChatMessage, ChatOptions, ChatRequest, ChatResponseFormat, ChatRole, ContentPart, JsonSpec,
    MessageContent, MessageOptions, ReasoningEffort, Tool, ToolCall, ToolResponse,
};
use std::sync::atomic::Ordering;

fn cached(message: &mut ChatMessage) {
    message.options = Some(MessageOptions::default().with_cache_control(CacheControl::Ephemeral));
}

pub(super) fn convert(
    req: StreamRequest,
    adapter: AdapterKind,
) -> Result<(String, ChatRequest, ChatOptions)> {
    let mut req_llm = req.request;
    let anthropic = adapter == AdapterKind::Anthropic;
    let use_cache = anthropic && resolve_cache_control(&req_llm).is_some();
    let mut options = ChatOptions::default()
        .with_capture_usage(true)
        .with_capture_content(true)
        .with_capture_reasoning_content(true)
        .with_capture_tool_calls(true);
    options.temperature = req_llm.temperature;
    options.max_tokens = req_llm.max_tokens.or_else(|| {
        anthropic.then(|| xvision_core::providers::lookup_model(&req_llm.model).auto_max_tokens())
    });
    options.reasoning_effort = req
        .reasoning_effort
        .as_deref()
        .map(|s| {
            ReasoningEffort::from_keyword(s).with_context(|| format!("unsupported reasoning effort '{s}'"))
        })
        .transpose()?;
    let mut late_contract = None;
    if let Some(schema) = req_llm.response_schema {
        let contract = schema.prompt_contract();
        if anthropic {
            req_llm.system_prompt.push_str(&contract);
        } else {
            late_contract = Some(contract);
            options.response_format = Some(ChatResponseFormat::JsonSpec(JsonSpec::new(
                schema.name,
                schema.schema,
            )));
        }
    } else if req_llm.force_json && !anthropic {
        options.response_format = Some(ChatResponseFormat::JsonMode);
    }
    let mut messages = Vec::with_capacity(req_llm.messages.len() + 1);
    if !req_llm.system_prompt.is_empty() {
        let mut system = ChatMessage::system(req_llm.system_prompt);
        if use_cache {
            cached(&mut system);
        }
        messages.push(system);
    }
    let cache_message = if use_cache {
        let mut users = req_llm
            .messages
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(i, m)| (m.role == "user").then_some(i));
        let last = users.next();
        users.next().or(last)
    } else {
        None
    };
    for (idx, message) in req_llm.messages.into_iter().enumerate() {
        let start = messages.len();
        append_message(&mut messages, message, adapter)?;
        if cache_message == Some(idx) {
            if let Some(last) = messages[start..].last_mut() {
                cached(last);
            }
        }
    }
    if let Some(contract) = late_contract {
        match messages.last_mut().and_then(|m| m.content.iter_mut().last()) {
            Some(ContentPart::Text(text)) => text.push_str(&contract),
            Some(ContentPart::ToolResponse(response)) => response.content.push_str(&contract),
            _ => messages.push(ChatMessage::user(contract)),
        }
    }
    let mut chat = ChatRequest::new(messages);
    if !req_llm.tools.is_empty() {
        chat = chat.with_tools(req_llm.tools.into_iter().map(|tool| {
            let schema = if anthropic || adapter == AdapterKind::Gemini {
                tool.input_schema
            } else {
                sanitize_openai_tool_schema(&tool.input_schema)
            };
            Tool::new(tool.name)
                .with_description(tool.description)
                .with_schema(schema)
        }));
    }
    if use_cache {
        CACHE_HINT_EMITTED_CALLS.fetch_add(1, Ordering::Relaxed);
    }
    Ok((req_llm.model, chat, options))
}

/// Tool results are engine user blocks but genai expects Tool-role messages.
/// Split only where the role changes, preserving parallel calls and block order.
fn append_message(messages: &mut Vec<ChatMessage>, message: Message, adapter: AdapterKind) -> Result<()> {
    let role = match message.role.as_str() {
        "assistant" => ChatRole::Assistant,
        "user" => ChatRole::User,
        "system" => ChatRole::System,
        other => bail!("unsupported LLM message role '{other}'"),
    };
    let mut current_role = role.clone();
    let mut parts = Vec::new();
    for block in message.content {
        let (part_role, part) =
            match block {
                ContentBlock::Text { text } => (role.clone(), ContentPart::Text(text)),
                ContentBlock::ToolUse { id, name, input } => (
                    ChatRole::Assistant,
                    ContentPart::ToolCall(ToolCall {
                        call_id: id,
                        fn_name: name,
                        fn_arguments: input,
                        thought_signatures: None,
                    }),
                ),
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    // ToolResponse has no is_error field. Keep the failure visible to the model.
                    let content = if is_error == Some(true) {
                        format!("[is_error: true]\n{content}")
                    } else {
                        content
                    };
                    let mut response = ToolResponse::new(tool_use_id, content);
                    if adapter == AdapterKind::Gemini {
                        response.fn_name = messages.iter().rev().flat_map(|m| m.content.iter()).find_map(
                            |part| match part {
                                ContentPart::ToolCall(call) if call.call_id == response.call_id => {
                                    Some(call.fn_name.clone())
                                }
                                _ => None,
                            },
                        );
                    }
                    (ChatRole::Tool, ContentPart::ToolResponse(response))
                }
            };
        if part_role != current_role && !parts.is_empty() {
            messages.push(ChatMessage::new(
                current_role,
                MessageContent::from_parts(std::mem::take(&mut parts)),
            ));
        }
        current_role = part_role;
        parts.push(part);
    }
    if !parts.is_empty() {
        messages.push(ChatMessage::new(current_role, MessageContent::from_parts(parts)));
    }
    Ok(())
}
