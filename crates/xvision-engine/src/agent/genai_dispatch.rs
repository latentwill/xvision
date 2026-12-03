//! Provider-independent streaming boundary for the native agent loop.

mod provider;
mod request;

pub use provider::ProviderResolveError;

use super::llm::{ContentBlock, LlmDispatch, LlmRequest, LlmResponse, StopReason};
use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::{stream, Stream, StreamExt};
use genai::adapter::AdapterKind;
use genai::chat::{ChatStreamEvent, StopReason as WireReason, Usage};
use genai::resolver::{AuthData, Endpoint};
use genai::{Client, ModelIden, ServiceTarget};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::VecDeque, pin::Pin, sync::Mutex};
use xvision_core::config::ProviderEntry;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ThoughtSignature(String),
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    Usage {
        /// Total prompt tokens, including the cache read/write subsets below.
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        cost_usd: Option<f64>,
    },
    Finish {
        stop_reason: StopReason,
        raw_reason: Option<String>,
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamRequest {
    pub request: LlmRequest,
    pub reasoning_effort: Option<String>,
}

impl From<LlmRequest> for StreamRequest {
    fn from(request: LlmRequest) -> Self {
        Self {
            request,
            reasoning_effort: None,
        }
    }
}

pub type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>>;

#[async_trait]
pub trait StreamLlmDispatch: Send + Sync {
    async fn stream(&self, req: StreamRequest) -> Result<EventStream>;
    fn provider_name(&self) -> &str;
    fn is_synthetic_baseline(&self) -> bool {
        false
    }
}

/// One script per turn. Exhaustion is an error, not a repeated final response.
pub struct ScriptedStreamDispatch {
    turns: Mutex<VecDeque<Vec<StreamEvent>>>,
}

impl ScriptedStreamDispatch {
    pub fn new(turns: Vec<Vec<StreamEvent>>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
        }
    }
}

#[async_trait]
impl StreamLlmDispatch for ScriptedStreamDispatch {
    async fn stream(&self, _: StreamRequest) -> Result<EventStream> {
        let turn = self
            .turns
            .lock()
            .expect("script mutex poisoned")
            .pop_front()
            .context("stream script exhausted")?;
        Ok(Box::pin(stream::iter(turn.into_iter().map(Ok))))
    }
    fn provider_name(&self) -> &str {
        "scripted"
    }
    fn is_synthetic_baseline(&self) -> bool {
        true
    }
}

pub struct GenaiStreamDispatch {
    client: Client,
    provider: String,
    adapter: AdapterKind,
}

impl GenaiStreamDispatch {
    /// Credentials are scoped to this client. Even a provider-looking model ID on a
    /// custom gateway must never cause adapter inference or a credential lookup.
    pub fn new(entry: &ProviderEntry, api_key: Option<&str>) -> Result<Self> {
        if xvision_core::providers::policy::is_groq_provider(
            &entry.name,
            &entry.base_url,
            &entry.api_key_env,
        ) {
            anyhow::bail!("{}", xvision_core::providers::policy::GROQ_DISABLED_MESSAGE);
        }
        let (adapter, base) = provider::resolve(entry)?;
        let endpoint = Endpoint::from_owned(base);
        let auth = match api_key.filter(|k| !k.is_empty()) {
            Some(key) => AuthData::from_single(key),
            // Plain OpenAI rejects AuthData::None and an empty key sends a malformed
            // Bearer header. Use genai's explicit request override for anonymous proxies.
            None if adapter == AdapterKind::OpenAI => {
                let base = reqwest::Url::parse(endpoint.base_url())?;
                let mut url = base.join("chat/completions")?;
                url.set_query(base.query());
                AuthData::RequestOverride {
                    url: url.into(),
                    headers: Default::default(),
                }
            }
            None => AuthData::None,
        };
        let client = Client::builder()
            .with_service_target_resolver_fn(move |target: ServiceTarget| {
                Ok(ServiceTarget {
                    model: target.model,
                    auth: auth.clone(),
                    endpoint: endpoint.clone(),
                })
            })
            .build()?;
        Ok(Self {
            client,
            provider: entry.name.clone(),
            adapter,
        })
    }
}

#[async_trait]
impl StreamLlmDispatch for GenaiStreamDispatch {
    fn provider_name(&self) -> &str {
        &self.provider
    }

    async fn stream(&self, req: StreamRequest) -> Result<EventStream> {
        let (model, chat, options) = request::convert(req, self.adapter)?;
        let id = ModelIden::new(self.adapter, model);
        let mut wire = self
            .client
            .exec_chat_stream(id, chat, Some(&options))
            .await
            .with_context(|| format!("starting {} stream", self.provider))?
            .stream;
        let provider = self.provider.clone();
        Ok(Box::pin(async_stream::try_stream! {
            loop {
                let event = wire.next().await.with_context(|| format!("{provider} stream closed without finish"))?
                    .with_context(|| format!("reading {provider} stream"))?;
                match event {
                    ChatStreamEvent::Chunk(c) => yield StreamEvent::TextDelta(c.content),
                    ChatStreamEvent::ReasoningChunk(c) => yield StreamEvent::ReasoningDelta(c.content),
                    ChatStreamEvent::ThoughtSignatureChunk(c) => yield StreamEvent::ThoughtSignature(c.content),
                    ChatStreamEvent::Start | ChatStreamEvent::Heartbeat | ChatStreamEvent::ToolCallChunk(_) => (),
                    ChatStreamEvent::End(mut end) => {
                        let reason = end.captured_stop_reason.take();
                        let usage = end.captured_usage.take();
                        // ToolCallChunk carries fragments, not executable calls. Consume
                        // the adapter's parsed, indexed calls exactly once at stream end.
                        let calls = end.captured_into_tool_calls().unwrap_or_default();
                        let finish = finish_event(reason, !calls.is_empty());
                        for call in calls {
                            yield StreamEvent::ToolCall { id: call.call_id, name: call.fn_name, input: call.fn_arguments };
                        }
                        if let Some(usage) = usage { yield usage_event(usage); }
                        yield finish;
                        break;
                    }
                }
            }
        }))
    }
}

fn usage_event(usage: Usage) -> StreamEvent {
    let tokens = |count: Option<i32>| u64::try_from(count.unwrap_or_default()).unwrap_or_default();
    let details = usage.prompt_tokens_details.unwrap_or_default();
    StreamEvent::Usage {
        input_tokens: tokens(usage.prompt_tokens),
        output_tokens: tokens(usage.completion_tokens),
        cache_read_tokens: tokens(details.cached_tokens),
        cache_write_tokens: tokens(details.cache_creation_tokens),
        cost_usd: None,
    }
}

fn finish_event(reason: Option<WireReason>, has_calls: bool) -> StreamEvent {
    let raw_reason = reason.as_ref().map(|r| r.raw().to_owned());
    let (stop_reason, error) = match reason {
        Some(WireReason::MaxTokens(_)) => (StopReason::MaxTokens, None),
        Some(WireReason::ContentFilter(raw) | WireReason::Other(raw)) => (StopReason::EndTurn, Some(raw)),
        Some(WireReason::ToolCall(_)) => (StopReason::ToolUse, None),
        _ if has_calls => (StopReason::ToolUse, None), // Gemini may report STOP for a function call.
        _ => (StopReason::EndTurn, None),
    };
    StreamEvent::Finish {
        stop_reason,
        raw_reason,
        error,
    }
}

pub async fn collect_stream_to_llm_response(mut stream: EventStream) -> Result<LlmResponse> {
    let mut content = Vec::new();
    let (mut input_tokens, mut output_tokens) = (0, 0);
    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::TextDelta(delta) => match content.last_mut() {
                Some(ContentBlock::Text { text }) => text.push_str(&delta),
                _ => content.push(ContentBlock::Text { text: delta }),
            },
            StreamEvent::ToolCall { id, name, input } => {
                content.push(ContentBlock::ToolUse { id, name, input })
            }
            StreamEvent::Usage {
                input_tokens: i,
                output_tokens: o,
                ..
            } => {
                input_tokens = i.try_into()?;
                output_tokens = o.try_into()?;
            }
            StreamEvent::Finish {
                error: Some(error), ..
            } => anyhow::bail!("provider stopped: {error}"),
            StreamEvent::Finish { stop_reason, .. } => {
                return Ok(LlmResponse {
                    content,
                    stop_reason,
                    input_tokens,
                    output_tokens,
                })
            }
            StreamEvent::ReasoningDelta(_) | StreamEvent::ThoughtSignature(_) => (),
        }
    }
    anyhow::bail!("stream closed without finish")
}

#[async_trait]
impl LlmDispatch for GenaiStreamDispatch {
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse> {
        collect_stream_to_llm_response(self.stream(req.into()).await?).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xvision_core::config::ProviderKind::*;

    #[test]
    fn routes_by_kind_host_port_and_explicit_base_path() {
        use AdapterKind as A;
        let cases = [
            (Anthropic, "", A::Anthropic, "https://api.anthropic.com/v1/"),
            (
                Anthropic,
                "https://gateway/prefix/v1//",
                A::Anthropic,
                "https://gateway/prefix/v1/",
            ),
            (
                OpenaiCompat,
                "https://generativelanguage.googleapis.com",
                A::Gemini,
                "https://generativelanguage.googleapis.com/v1beta/",
            ),
            (
                OpenaiCompat,
                "https://generativelanguage.googleapis.com/v1beta/openai/",
                A::OpenAI,
                "https://generativelanguage.googleapis.com/v1beta/openai/",
            ),
            (
                OpenaiCompat,
                "https://generativelanguage.googleapis.com/openai/v1",
                A::OpenAI,
                "https://generativelanguage.googleapis.com/openai/v1/",
            ),
            (
                OpenaiCompat,
                "https://api.deepseek.com",
                A::DeepSeek,
                "https://api.deepseek.com/v1/",
            ),
            (
                OpenaiCompat,
                "https://api.groq.com",
                A::Groq,
                "https://api.groq.com/openai/v1/",
            ),
            (
                OpenaiCompat,
                "https://openrouter.ai/api/v1",
                A::OpenRouter,
                "https://openrouter.ai/api/v1/",
            ),
            (
                OpenaiCompat,
                "https://api.openai.com",
                A::OpenAI,
                "https://api.openai.com/v1/",
            ),
            (OpenaiCompat, "https://api.x.ai", A::Xai, "https://api.x.ai/v1/"),
            (
                OpenaiCompat,
                "https://api.together.xyz",
                A::Together,
                "https://api.together.xyz/v1/",
            ),
            (
                OpenaiCompat,
                "https://api.fireworks.ai",
                A::Fireworks,
                "https://api.fireworks.ai/inference/v1/",
            ),
            (
                OpenaiCompat,
                "https://api.mistral.ai",
                A::Mistral,
                "https://api.mistral.ai/v1/",
            ),
            (
                OpenaiCompat,
                "http://localhost:20128",
                A::OpenAI,
                "http://localhost:20128/v1/",
            ),
            (
                OpenaiCompat,
                "http://127.0.0.1:20128/v1",
                A::OpenAI,
                "http://127.0.0.1:20128/v1/",
            ),
            (
                OpenaiCompat,
                "https://9router/edge",
                A::OpenAI,
                "https://9router/edge/",
            ),
            (
                OpenaiCompat,
                "https://api.deepseek.com.proxy/custom",
                A::OpenAI,
                "https://api.deepseek.com.proxy/custom/",
            ),
            (
                OpenaiCompat,
                "http://127.0.0.1:1234",
                A::OpenAI,
                "http://127.0.0.1:1234/v1/",
            ),
            (
                OpenaiCompat,
                "http://remote:11434/proxy",
                A::OpenAI,
                "http://remote:11434/proxy/v1/",
            ),
            (
                Ollama,
                "http://localhost:11434/v1/",
                A::OpenAI,
                "http://localhost:11434/v1/",
            ),
            (LlamaCpp, "http://llama:8000", A::OpenAI, "http://llama:8000/v1/"),
            (
                Vllm,
                "http://remote:8000/models/v1",
                A::OpenAI,
                "http://remote:8000/models/v1/",
            ),
        ];
        let mut entry = ProviderEntry {
            name: "test".into(),
            kind: LocalCandle,
            base_url: String::new(),
            api_key_env: String::new(),
            enabled_models: vec![],
        };
        assert!(matches!(
            provider::resolve(&entry),
            Err(ProviderResolveError::Unsupported {
                kind: LocalCandle,
                ..
            })
        ));
        entry.kind = OpenaiCompat;
        assert!(
            provider::resolve(&entry).is_err(),
            "an absent proxy must never fall back to OpenAI"
        );
        for (kind, base, adapter, endpoint) in cases {
            entry.kind = kind;
            entry.base_url = base.into();
            assert_eq!(
                provider::resolve(&entry).unwrap(),
                (adapter, endpoint.into()),
                "{base}"
            );
        }
    }

    #[test]
    fn groq_provider_is_rejected_before_client_build() {
        use xvision_core::config::ProviderKind::OpenaiCompat;
        for (name, base_url, api_key_env) in [
            ("groq", "https://proxy.example/v1", "CUSTOM_KEY"),
            ("custom", "https://api.groq.com/openai/v1", "CUSTOM_KEY"),
            ("custom", "https://proxy.example/v1", "GROQ_API_KEY"),
        ] {
            let entry = ProviderEntry {
                name: name.into(),
                kind: OpenaiCompat,
                base_url: base_url.into(),
                api_key_env: api_key_env.into(),
                enabled_models: vec![],
            };
            let err = match GenaiStreamDispatch::new(&entry, Some("test-key")) {
                Ok(_) => panic!("expected Groq provider ({name}, {base_url}, {api_key_env}) to be rejected"),
                Err(err) => err,
            };
            assert!(
                err.to_string()
                    .contains(xvision_core::providers::policy::GROQ_DISABLED_MESSAGE),
                "unexpected error: {err}"
            );
        }
    }
}
