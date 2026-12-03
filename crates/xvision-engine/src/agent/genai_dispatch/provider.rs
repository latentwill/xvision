use genai::adapter::AdapterKind;
use reqwest::Url;
use xvision_core::config::{ProviderEntry, ProviderKind};

#[derive(Debug, thiserror::Error)]
pub enum ProviderResolveError {
    #[error("provider '{name}' ({kind:?}) is in-process and has no network dispatch")]
    Unsupported { name: String, kind: ProviderKind },
    #[error("provider '{name}' requires an absolute HTTP(S) base URL")]
    InvalidEndpoint { name: String },
}

pub(super) fn resolve(entry: &ProviderEntry) -> Result<(AdapterKind, String), ProviderResolveError> {
    use AdapterKind as A;
    use ProviderKind as P;
    if entry.kind == P::LocalCandle {
        return Err(ProviderResolveError::Unsupported {
            name: entry.name.clone(),
            kind: entry.kind,
        });
    }
    let base = match (entry.base_url.trim(), entry.kind) {
        ("", P::Anthropic) => "https://api.anthropic.com/v1/",
        ("", P::Ollama) => "http://localhost:11434/v1/",
        (base, _) => base,
    };
    let invalid = || ProviderResolveError::InvalidEndpoint {
        name: entry.name.clone(),
    };
    let mut url = Url::parse(base).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() || url.fragment().is_some() {
        return Err(invalid());
    }
    let path = url.path().trim_end_matches('/');
    let local = matches!(entry.kind, P::Ollama | P::LlamaCpp | P::Vllm)
        || (entry.kind == P::OpenaiCompat && matches!(url.port(), Some(11434 | 1234)));
    let adapter = if local {
        A::OpenAI // Ollama's native adapter posts to /api/chat, not /v1/chat/completions.
    } else if entry.kind == P::Anthropic {
        A::Anthropic
    } else {
        match url.host_str() {
            Some("generativelanguage.googleapis.com")
                if !(path.ends_with("/openai") || path.ends_with("/openai/v1")) =>
            {
                A::Gemini
            }
            Some("api.deepseek.com") => A::DeepSeek,
            Some("api.groq.com") => A::Groq,
            Some("openrouter.ai") => A::OpenRouter,
            Some("api.x.ai") => A::Xai,
            Some("api.together.xyz") => A::Together,
            Some("api.fireworks.ai") => A::Fireworks,
            Some("api.mistral.ai") => A::Mistral,
            _ => A::OpenAI,
        }
    };
    // genai joins relative paths for OpenAI and concatenates for Anthropic/Gemini.
    // An explicit non-local prefix is the operator's API root, not necessarily /v1.
    let path = if path.is_empty() {
        match adapter {
            A::Gemini => "/v1beta/",
            A::Groq => "/openai/v1/",
            A::OpenRouter => "/api/v1/",
            A::Fireworks => "/inference/v1/",
            _ => "/v1/",
        }
        .to_owned()
    } else if local && !path.ends_with("/v1") {
        format!("{path}/v1/")
    } else {
        format!("{path}/")
    };
    url.set_path(&path);
    Ok((adapter, url.into()))
}
