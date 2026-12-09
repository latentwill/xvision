//! `/api/settings/decision-models` — configuration, local Vertex AI cloud-credit
//! auth status + live probe, and in-process ONNX meta-model discovery.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::task;
use xvision_core::config::{
    load_runtime_lenient, DecisionModelBackendKind, DecisionModelsConfig, RuntimeConfig,
    VertexAiDecisionConfig,
};

use crate::agent::llm::{LlmDispatch, LlmRequest, Message, OpenaiCompatDispatch};
use crate::api::{
    audit::{self, Outcome},
    ApiContext, ApiError, ApiResult,
};
use crate::autooptimizer::onnx_meta::{list_onnx_meta_models, OnnxMetaModelInfo};
use crate::providers::{
    check_vertex_adc_status, detect_gcloud_defaults, is_vertex_ai_endpoint,
    resolve_vertex_access_token, VertexAuthStatus,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct DecisionModelsSnapshot {
    pub config: DecisionModelsConfig,
    pub vertex_auth: VertexAuthStatus,
    pub vertex_provider_registered: bool,
    pub onnx_models: Vec<OnnxMetaModelInfo>,
    pub onnx_models_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct UpdateDecisionModelsRequest {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub default_backend: Option<DecisionModelBackendKind>,
    #[serde(default)]
    pub default_threshold: Option<f64>,
    #[serde(default)]
    pub default_sizing_curve: Option<String>,
    #[serde(default)]
    pub onnx_models_dir: Option<String>,
    #[serde(default)]
    pub vertex_ai: Option<VertexAiDecisionConfig>,
    /// When `true` and `vertex_ai.gcp_project` is non-empty, upsert a `vertex-ai`
    /// `[[providers]]` entry so Vertex AI is immediately selectable across all
    /// strategy and chat model pickers.
    #[serde(default)]
    pub register_vertex_provider: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct TestVertexDecisionModelRequest {
    #[serde(default)]
    pub gcp_project: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub gcp_account: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct TestVertexDecisionModelReport {
    pub ok: bool,
    pub model: String,
    pub endpoint: String,
    pub latency_ms: u64,
    pub auth_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct TestOnnxRequest {
    pub path: String,
    #[serde(default)]
    pub threshold: Option<f64>,
    #[serde(default)]
    pub direction: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct TestOnnxResult {
    pub ok: bool,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p_win: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub latency_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub feature_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_mult: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub error: Option<String>,
}

fn load_runtime_or_default(config_path: &Path) -> ApiResult<RuntimeConfig> {
    if !config_path.exists() {
        return Err(ApiError::NotFound(format!(
            "config file not found: {}",
            config_path.display()
        )));
    }
    load_runtime_lenient(config_path)
        .map(|(cfg, _)| cfg)
        .map_err(|e| ApiError::Validation(format!("load config {}: {e}", config_path.display())))
}

pub fn resolve_models_dir(xvn_home: &Path, cfg: &DecisionModelsConfig) -> PathBuf {
    if let Some(raw) = cfg.onnx_models_dir.as_deref() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            return if p.is_absolute() { p } else { xvn_home.join(p) };
        }
    }
    let xvn_models = xvn_home.join("models").join("meta");
    if xvn_models.is_dir() {
        return xvn_models;
    }
    let cwd_models = PathBuf::from("models").join("meta");
    if cwd_models.is_dir() {
        return cwd_models;
    }
    xvn_models
}

fn build_snapshot(xvn_home: &Path, runtime: &RuntimeConfig) -> DecisionModelsSnapshot {
    let mut config = runtime.decision_models.clone();
    let (det_project, det_account) = detect_gcloud_defaults();
    if config.vertex_ai.gcp_project.trim().is_empty() {
        if let Some(p) = det_project {
            config.vertex_ai.gcp_project = p;
        }
    }
    if config.vertex_ai.gcp_account.is_none() {
        config.vertex_ai.gcp_account = det_account;
    }

    let vertex_auth = check_vertex_adc_status(config.vertex_ai.gcp_account.as_deref());
    let vertex_provider_registered = runtime
        .providers
        .iter()
        .any(|p| p.name == "vertex-ai" || is_vertex_ai_endpoint(&p.base_url));
    let models_dir = resolve_models_dir(xvn_home, &config);
    let onnx_models = list_onnx_meta_models(&models_dir);

    DecisionModelsSnapshot {
        config,
        vertex_auth,
        vertex_provider_registered,
        onnx_models,
        onnx_models_dir: models_dir.to_string_lossy().to_string(),
    }
}

pub async fn get(ctx: &ApiContext, config_path: &Path) -> ApiResult<DecisionModelsSnapshot> {
    let started = Instant::now();
    let result: ApiResult<DecisionModelsSnapshot> = async {
        let runtime = load_runtime_or_default(config_path)?;
        Ok(build_snapshot(&ctx.xvn_home, &runtime))
    }
    .await;
    let outcome = match &result {
        Ok(_) => Outcome::Ok,
        Err(e) => Outcome::Error(e.to_string()),
    };
    let _ = audit::record(
        ctx,
        "settings",
        "decision_models.get",
        None,
        None,
        outcome,
        started.elapsed().as_millis() as i64,
    )
    .await;
    result
}

fn validate_threshold(threshold: f64) -> ApiResult<()> {
    if !threshold.is_finite() || !(0.01..=0.99).contains(&threshold) {
        return Err(ApiError::Validation(format!(
            "default_threshold must be in [0.01, 0.99], got {threshold}"
        )));
    }
    Ok(())
}

fn validate_sizing_curve_name(name: &str) -> ApiResult<()> {
    match name.trim() {
        "quarter_kelly" | "linear" | "step" => Ok(()),
        other => Err(ApiError::Validation(format!(
            "invalid default_sizing_curve `{other}`; must be quarter_kelly | linear | step"
        ))),
    }
}

pub async fn update(
    ctx: &ApiContext,
    config_path: &Path,
    req: UpdateDecisionModelsRequest,
) -> ApiResult<DecisionModelsSnapshot> {
    let started = Instant::now();
    let result = update_inner(&ctx.xvn_home, config_path, req).await;
    let outcome = match &result {
        Ok(_) => Outcome::Ok,
        Err(e) => Outcome::Error(e.to_string()),
    };
    let _ = audit::record(
        ctx,
        "settings",
        "decision_models.update",
        None,
        None,
        outcome,
        started.elapsed().as_millis() as i64,
    )
    .await;
    result
}

async fn update_inner(
    xvn_home: &Path,
    config_path: &Path,
    req: UpdateDecisionModelsRequest,
) -> ApiResult<DecisionModelsSnapshot> {
    let runtime = load_runtime_or_default(config_path)?;
    let mut next = runtime.decision_models.clone();

    if let Some(enabled) = req.enabled {
        next.enabled = enabled;
    }
    if let Some(backend) = req.default_backend {
        next.default_backend = backend;
    }
    if let Some(threshold) = req.default_threshold {
        validate_threshold(threshold)?;
        next.default_threshold = threshold;
    }
    if let Some(curve) = req.default_sizing_curve {
        validate_sizing_curve_name(&curve)?;
        next.default_sizing_curve = curve.trim().to_string();
    }
    if let Some(dir) = req.onnx_models_dir {
        let trimmed = dir.trim();
        next.onnx_models_dir = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(vertex) = req.vertex_ai {
        next.vertex_ai = vertex;
    }

    let register_provider = req.register_vertex_provider.unwrap_or(false);
    let path = config_path.to_path_buf();
    let next_clone = next.clone();

    task::spawn_blocking(move || -> ApiResult<()> {
        use toml_edit::{value, Array, ArrayOfTables, DocumentMut, Item, Table};

        let raw = std::fs::read_to_string(&path)
            .map_err(|e| ApiError::Internal(format!("read {}: {e}", path.display())))?;
        let mut doc: DocumentMut = raw
            .parse()
            .map_err(|e| ApiError::Internal(format!("parse {}: {e}", path.display())))?;

        let dm_table = doc
            .entry("decision_models")
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(|| ApiError::Validation("[decision_models] is not a table".into()))?;
        let backend_str = match next_clone.default_backend {
            DecisionModelBackendKind::OnnxMetaModel => "onnx_meta_model",
            DecisionModelBackendKind::VertexAi => "vertex_ai",
            DecisionModelBackendKind::DspyLlm => "dspy_llm",
        };
        dm_table.insert("enabled", value(next_clone.enabled));
        dm_table.insert("default_backend", value(backend_str));
        dm_table.insert("default_threshold", value(next_clone.default_threshold));
        dm_table.insert(
            "default_sizing_curve",
            value(next_clone.default_sizing_curve.as_str()),
        );
        match next_clone.onnx_models_dir.as_deref() {
            Some(dir) => {
                dm_table.insert("onnx_models_dir", value(dir));
            }
            None => {
                dm_table.remove("onnx_models_dir");
            }
        }

        let v_table = dm_table
            .entry("vertex_ai")
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(|| {
                ApiError::Validation("[decision_models.vertex_ai] is not a table".into())
            })?;
        v_table.insert("enabled", value(next_clone.vertex_ai.enabled));
        v_table.insert(
            "gcp_project",
            value(next_clone.vertex_ai.gcp_project.trim()),
        );
        let loc = if next_clone.vertex_ai.location.trim().is_empty() {
            "global"
        } else {
            next_clone.vertex_ai.location.trim()
        };
        v_table.insert("location", value(loc));
        match next_clone
            .vertex_ai
            .gcp_account
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(acct) => {
                v_table.insert("gcp_account", value(acct));
            }
            None => {
                v_table.remove("gcp_account");
            }
        }
        let model = if next_clone.vertex_ai.model.trim().is_empty() {
            "google/gemini-3.8-flash"
        } else {
            next_clone.vertex_ai.model.trim()
        };
        v_table.insert("model", value(model));
        v_table.insert(
            "use_cloud_credits_adc",
            value(next_clone.vertex_ai.use_cloud_credits_adc),
        );

        if register_provider {
            let base_url = next_clone
                .vertex_ai
                .openai_compat_base_url()
                .ok_or_else(|| {
                    ApiError::Validation(
                        "gcp_project must be non-empty before registering the vertex-ai provider"
                            .into(),
                    )
                })?;
            let providers = doc
                .entry("providers")
                .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
                .as_array_of_tables_mut()
                .ok_or_else(|| ApiError::Validation("[[providers]] is not an array".into()))?;
            let mut existing_idx = None;
            for (idx, tbl) in providers.iter().enumerate() {
                if tbl.get("name").and_then(|v| v.as_str()) == Some("vertex-ai") {
                    existing_idx = Some(idx);
                    break;
                }
            }
            if let Some(idx) = existing_idx {
                let tbl = providers.get_mut(idx).expect("index exists");
                tbl.insert("kind", value("openai-compat"));
                tbl.insert("base_url", value(base_url));
                tbl.insert("api_key_env", value(""));
                let has_models = tbl
                    .get("enabled_models")
                    .and_then(|v| v.as_array())
                    .is_some_and(|a| !a.is_empty());
                if !has_models {
                    let mut arr = Array::new();
                    arr.push(model);
                    tbl.insert("enabled_models", value(arr));
                }
            } else {
                let mut tbl = Table::new();
                tbl.insert("name", value("vertex-ai"));
                tbl.insert("kind", value("openai-compat"));
                tbl.insert("base_url", value(base_url));
                tbl.insert("api_key_env", value(""));
                let mut arr = Array::new();
                arr.push(model);
                tbl.insert("enabled_models", value(arr));
                providers.push(tbl);
            }
        }

        std::fs::write(&path, doc.to_string())
            .map_err(|e| ApiError::Internal(format!("write {}: {e}", path.display())))?;
        Ok(())
    })
    .await
    .map_err(|e| ApiError::Internal(format!("join config write task: {e}")))??;

    let updated = load_runtime_or_default(config_path)?;
    Ok(build_snapshot(xvn_home, &updated))
}

pub async fn test_vertex(
    ctx: &ApiContext,
    config_path: &Path,
    req: TestVertexDecisionModelRequest,
) -> ApiResult<TestVertexDecisionModelReport> {
    let started = Instant::now();
    let runtime = load_runtime_or_default(config_path)?;
    let (det_project, det_account) = detect_gcloud_defaults();

    let project = req
        .gcp_project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let p = runtime.decision_models.vertex_ai.gcp_project.trim();
            (!p.is_empty()).then(|| p.to_string())
        })
        .or(det_project)
        .unwrap_or_default();

    let location = req
        .location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let l = runtime.decision_models.vertex_ai.location.trim();
            if l.is_empty() {
                "global".to_string()
            } else {
                l.to_string()
            }
        });

    let account = req
        .gcp_account
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| runtime.decision_models.vertex_ai.gcp_account.clone())
        .or(det_account);

    let model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| runtime.decision_models.vertex_ai.model.clone());

    let cfg = VertexAiDecisionConfig {
        enabled: true,
        gcp_project: project,
        location,
        gcp_account: account.clone(),
        model: model.clone(),
        use_cloud_credits_adc: true,
    };

    let auth_status = check_vertex_adc_status(account.as_deref());
    let Some(base_url) = cfg.openai_compat_base_url() else {
        return Ok(TestVertexDecisionModelReport {
            ok: false,
            model,
            endpoint: String::new(),
            latency_ms: started.elapsed().as_millis() as u64,
            auth_source: auth_status.source,
            response_preview: None,
            error: Some(
                "GCP project is required (set gcp_project or run `gcloud config set project <id>`)"
                    .into(),
            ),
        });
    };

    let report = match resolve_vertex_access_token(account.as_deref(), false).await {
        Err(err) => TestVertexDecisionModelReport {
            ok: false,
            model,
            endpoint: base_url,
            latency_ms: started.elapsed().as_millis() as u64,
            auth_source: auth_status.source,
            response_preview: None,
            error: Some(err.to_string()),
        },
        Ok(token) => {
            let dispatch =
                OpenaiCompatDispatch::with_timeout(base_url.clone(), token, Duration::from_secs(20));
            let ping = LlmRequest {
                model: model.clone(),
                system_prompt: "Respond ONLY with JSON: {\"status\":\"ok\"}".to_string(),
                messages: vec![Message::user_text("ping".to_string())],
                max_tokens: Some(32),
                tools: Vec::new(),
                temperature: Some(0.0),
                response_schema: None,
                cache_control: None,
                force_json: true,
            };
            match dispatch.complete(ping).await {
                Ok(resp) => TestVertexDecisionModelReport {
                    ok: true,
                    model,
                    endpoint: base_url,
                    latency_ms: started.elapsed().as_millis() as u64,
                    auth_source: auth_status.source,
                    response_preview: Some(resp.text().chars().take(120).collect()),
                    error: None,
                },
                Err(err) => TestVertexDecisionModelReport {
                    ok: false,
                    model,
                    endpoint: base_url,
                    latency_ms: started.elapsed().as_millis() as u64,
                    auth_source: auth_status.source,
                    response_preview: None,
                    error: Some(err.to_string()),
                },
            }
        }
    };

    let outcome = if report.ok {
        Outcome::Ok
    } else {
        Outcome::Error(report.error.clone().unwrap_or_default())
    };
    let _ = audit::record(
        ctx,
        "settings",
        "decision_models.test_vertex",
        Some(&report.model),
        None,
        outcome,
        report.latency_ms as i64,
    )
    .await;

    Ok(report)
}

/// Run a synthetic dry-run ONNX meta-model inference to verify the model file loads and scores sub-10ms.
pub async fn test_onnx(
    ctx: &ApiContext,
    config_path: &Path,
    req: TestOnnxRequest,
) -> ApiResult<TestOnnxResult> {
    let raw_path = req.path.trim();
    if raw_path.is_empty() {
        return Err(ApiError::Validation("path is required".into()));
    }

    let runtime = load_runtime_or_default(config_path)?;
    let models_dir = resolve_models_dir(&ctx.xvn_home, &runtime.decision_models);
    let candidate = Path::new(raw_path);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        models_dir.join(candidate)
    };
    if !resolved.is_file() {
        return Ok(TestOnnxResult {
            ok: false,
            path: resolved.to_string_lossy().to_string(),
            p_win: None,
            latency_us: None,
            feature_count: None,
            action: None,
            size_mult: None,
            error: Some(format!("ONNX model file not found: {}", resolved.display())),
        });
    }

    let threshold = req
        .threshold
        .unwrap_or(runtime.decision_models.default_threshold)
        .clamp(0.01, 0.99);
    let direction = req.direction.as_deref().unwrap_or("long");

    let discovered = list_onnx_meta_models(&models_dir);
    let meta = discovered
        .into_iter()
        .find(|m| Path::new(&m.path) == resolved);
    let feature_count = meta.as_ref().map(|m| m.feature_count);

    // Synthetic neutral causal bar features (all safe causal keys, unknown features fall back to NaN).
    let features = serde_json::json!({
        "close": 100.0,
        "rsi_14": 50.0,
        "adx_14": 22.0,
        "atr_pct_14": 1.2,
        "ema_21_dist_pct": 0.0,
        "volume_zscore": 0.0,
        "ret_1": 0.0,
        "ret_4": 0.0,
        "ret_16": 0.0
    });

    let curve = crate::strategies::mechanistic::SizingCurve::default();
    match crate::autooptimizer::onnx_meta::evaluate_onnx_meta_model_detailed(
        &resolved,
        threshold,
        &curve,
        None,
        direction,
        &features,
    ) {
        Ok(outcome) => {
            let latency_us = u64::try_from(outcome.latency_us).ok();
            let _ = audit::record(
                ctx,
                "settings",
                "decision_models.test_onnx",
                Some(raw_path),
                None,
                Outcome::Ok,
                latency_us.map(|u| (u / 1000) as i64).unwrap_or(0),
            )
            .await;
            Ok(TestOnnxResult {
                ok: true,
                path: resolved.to_string_lossy().to_string(),
                p_win: Some(outcome.p_win),
                latency_us,
                feature_count,
                action: Some(outcome.decision.action),
                size_mult: Some(outcome.decision.size_mult),
                error: None,
            })
        }
        Err(err) => Ok(TestOnnxResult {
            ok: false,
            path: resolved.to_string_lossy().to_string(),
            p_win: None,
            latency_us: None,
            feature_count,
            action: None,
            size_mult: None,
            error: Some(err.to_string()),
        }),
    }
}
