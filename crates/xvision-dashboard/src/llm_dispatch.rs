//! Provider-aware LLM dispatch resolution for the chat-rail / wizard
//! SSE routes. Loads `RuntimeConfig`, finds the explicitly requested
//! provider, reads its API key from env, and hands back a boxed
//! `LlmDispatch` of the right wire kind.
//!
//! Failure surfaces as a typed `DashboardError` so the HTTP handlers
//! can render a meaningful 4xx/5xx body instead of bubbling up a raw
//! anyhow chain.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use xvision_core::config::{ProviderKind, RuntimeConfig};
use xvision_engine::agent::llm::{AnthropicDispatch, LlmDispatch, OpenaiCompatDispatch};

use crate::error::DashboardError;

/// Resolution of the model + provider that a chat request should use.
pub struct ResolvedDispatch {
    pub dispatch: Arc<dyn LlmDispatch>,
    pub model: String,
    pub provider_name: String,
}

/// Resolve a `(provider, model)` selection from a chat request body.
///
/// Both fields are required. The UI has provider/model pickers for the
/// chat rail and wizard; silently falling back to a workspace default is
/// too broad because strategy agents and chat sessions may need different
/// models.
pub async fn resolve(
    provider: Option<&str>,
    model: Option<&str>,
    _default_model: &str,
) -> Result<ResolvedDispatch, DashboardError> {
    let path = config_path();
    let cfg = load_cfg(&path).await?;

    let provider_name = provider
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| DashboardError::Validation {
            field: "provider".into(),
            msg: "choose a provider in the model picker before sending chat".into(),
        })?
        .to_string();

    let entry = cfg
        .providers
        .iter()
        .find(|p| p.name == provider_name)
        .ok_or_else(|| {
            DashboardError::NotFound(format!(
                "provider `{provider_name}` is not configured — add it in Settings → Providers"
            ))
        })?;

    let is_vertex = xvision_engine::providers::is_vertex_ai_endpoint(&entry.base_url);
    let api_key = if entry.api_key_env.is_empty() {
        if is_vertex {
            xvision_engine::providers::resolve_vertex_access_token(None, false)
                .await
                .map_err(|e| DashboardError::Validation {
                    field: "provider".into(),
                    msg: e.to_string(),
                })?
        } else {
            String::new()
        }
    } else if let Ok(v) = std::env::var(&entry.api_key_env) {
        v
    } else if is_vertex {
        xvision_engine::providers::resolve_vertex_access_token(None, false)
            .await
            .map_err(|e| DashboardError::Validation {
                field: "provider".into(),
                msg: e.to_string(),
            })?
    } else {
        return Err(DashboardError::Validation {
            field: "provider".into(),
            msg: format!(
                "no API key for provider `{}` (env var {} is unset). \
                 Paste a key in Settings → Providers or export {} in your shell.",
                entry.name, entry.api_key_env, entry.api_key_env
            ),
        });
    };

    if api_key.is_empty()
        && !matches!(
            entry.kind,
            ProviderKind::LocalCandle | ProviderKind::Ollama | ProviderKind::LlamaCpp | ProviderKind::Vllm
        )
    {
        return Err(DashboardError::Validation {
            field: "provider".into(),
            msg: format!(
                "provider `{}` has no API key set. Paste one in Settings → Providers.",
                entry.name
            ),
        });
    }

    let model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| DashboardError::Validation {
            field: "model".into(),
            msg: "choose a model in the picker before sending chat".into(),
        })?
        .to_string();

    if !entry.enabled_models.iter().any(|m| m == &model) {
        return Err(DashboardError::Validation {
            field: "model".into(),
            msg: format!(
                "model `{model}` is not enabled for provider `{}`. Enable it in Settings → Providers before chatting.",
                entry.name
            ),
        });
    }

    let dispatch: Arc<dyn LlmDispatch> = match entry.kind {
        ProviderKind::Anthropic => Arc::new(AnthropicDispatch::new(api_key)),
        ProviderKind::OpenaiCompat | ProviderKind::LlamaCpp | ProviderKind::Vllm => {
            Arc::new(OpenaiCompatDispatch::new(entry.base_url.clone(), api_key))
        }
        ProviderKind::Ollama => {
            let base = entry.base_url.trim_end_matches('/');
            let url = if base.ends_with("/v1") {
                base.to_string()
            } else {
                format!("{base}/v1")
            };
            Arc::new(OpenaiCompatDispatch::new(url, api_key))
        }
        ProviderKind::LocalCandle => {
            return Err(DashboardError::Validation {
                field: "provider".into(),
                msg:
                    "local-candle providers are not yet wired into the chat surface — use anthropic or openai-compat"
                        .into(),
            });
        }
    };

    tracing::info!(
        target: "xvision::dashboard::chat",
        provider = %entry.name,
        kind = ?entry.kind,
        base_url = %entry.base_url,
        model = %model,
        "resolved chat dispatch"
    );

    Ok(ResolvedDispatch {
        dispatch,
        model,
        provider_name: entry.name.clone(),
    })
}

/// Reuse the same config-path override / `<cwd>/config/default.toml`
/// resolution that the providers CRUD route uses.
fn config_path() -> PathBuf {
    for env_name in [
        xvision_core::config::XVN_CONFIG_PATH_ENV,
        xvision_core::config::XVN_CONFIG_ENV,
    ] {
        if let Ok(path) = std::env::var(env_name) {
            if !path.is_empty() {
                return PathBuf::from(path);
            }
        }
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("config/default.toml")
}

async fn load_cfg(path: &Path) -> Result<RuntimeConfig, DashboardError> {
    let p = path.to_path_buf();
    tokio::task::spawn_blocking(move || xvision_core::config::load_runtime(&p))
        .await
        .map_err(|e| DashboardError::Internal(anyhow::anyhow!("spawn_blocking: {e}")))?
        .map_err(|e| DashboardError::Internal(anyhow::anyhow!("load config: {e}")))
}
