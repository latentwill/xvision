//! `/api/settings/features` — Runtime feature flags (`[features]` in
//! `default.toml`, overridable via `XVN_FEATURE_*` environment variables).

use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::task;
use xvision_core::config::{
    load_runtime_lenient, FeatureFlagOverrides, FeatureFlagsConfig,
};

use crate::api::{
    audit::{self, Outcome},
    ApiContext, ApiError, ApiResult,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct FeatureFlagsSnapshot {
    /// Effective flags (config merged with `XVN_FEATURE_*` env overrides).
    pub flags: FeatureFlagsConfig,
    /// Configured flags on disk before env overrides.
    pub configured: FeatureFlagsConfig,
    /// Per-flag indicator of whether an `XVN_FEATURE_*` env var is active.
    pub env_overrides: FeatureFlagOverrides,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct UpdateFeatureFlagsRequest {
    #[serde(default)]
    pub regime_router: Option<bool>,
    #[serde(default)]
    pub decoupled_exit_engine: Option<bool>,
    #[serde(default)]
    pub execution_policy: Option<bool>,
}

fn load_configured_flags(config_path: &Path) -> ApiResult<FeatureFlagsConfig> {
    if !config_path.exists() {
        return Ok(FeatureFlagsConfig::default());
    }
    match load_runtime_lenient(config_path) {
        Ok((cfg, _)) => Ok(cfg.features),
        Err(_) => {
            // Fall back to parsing just `[features]` when a partial TOML file
            // is supplied in isolated tests.
            let raw = std::fs::read_to_string(config_path)
                .map_err(|e| ApiError::Internal(format!("read {}: {e}", config_path.display())))?;
            #[derive(Deserialize, Default)]
            struct PartialFeatures {
                #[serde(default)]
                features: FeatureFlagsConfig,
            }
            let partial: PartialFeatures = toml::from_str(&raw)
                .map_err(|e| ApiError::Validation(format!("parse {}: {e}", config_path.display())))?;
            Ok(partial.features)
        }
    }
}

fn build_snapshot(configured: FeatureFlagsConfig) -> FeatureFlagsSnapshot {
    let (flags, env_overrides) = configured.with_env_overrides();
    FeatureFlagsSnapshot {
        flags,
        configured,
        env_overrides,
    }
}

pub async fn get(ctx: &ApiContext, config_path: &Path) -> ApiResult<FeatureFlagsSnapshot> {
    let started = Instant::now();
    let path = config_path.to_path_buf();
    let result = task::spawn_blocking(move || load_configured_flags(&path).map(build_snapshot))
        .await
        .map_err(|e| ApiError::Internal(format!("spawn_blocking: {e}")))?;

    let outcome = match &result {
        Ok(_) => Outcome::Ok,
        Err(e) => Outcome::Error(e.to_string()),
    };
    let _ = audit::record(
        ctx,
        "settings",
        "features.get",
        None,
        None,
        outcome,
        started.elapsed().as_millis() as i64,
    )
    .await;
    result
}

pub async fn update(
    ctx: &ApiContext,
    config_path: &Path,
    req: UpdateFeatureFlagsRequest,
) -> ApiResult<FeatureFlagsSnapshot> {
    let started = Instant::now();
    let path = config_path.to_path_buf();
    let result = task::spawn_blocking(move || -> ApiResult<FeatureFlagsSnapshot> {
        use toml_edit::{value, DocumentMut, Item, Table};

        let mut next = load_configured_flags(&path)?;
        if let Some(v) = req.regime_router {
            next.regime_router = v;
        }
        if let Some(v) = req.decoupled_exit_engine {
            next.decoupled_exit_engine = v;
        }
        if let Some(v) = req.execution_policy {
            next.execution_policy = v;
        }

        let raw = if path.exists() {
            std::fs::read_to_string(&path)
                .map_err(|e| ApiError::Internal(format!("read {}: {e}", path.display())))?
        } else {
            String::new()
        };
        let mut doc: DocumentMut = raw
            .parse()
            .map_err(|e| ApiError::Internal(format!("parse {}: {e}", path.display())))?;

        let table = doc
            .entry("features")
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(|| ApiError::Validation("[features] is not a table".into()))?;
        table.insert("regime_router", value(next.regime_router));
        table.insert("decoupled_exit_engine", value(next.decoupled_exit_engine));
        table.insert("execution_policy", value(next.execution_policy));

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                ApiError::Internal(format!("create config dir {}: {e}", parent.display()))
            })?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, doc.to_string())
            .map_err(|e| ApiError::Internal(format!("write {}: {e}", tmp.display())))?;
        std::fs::rename(&tmp, &path)
            .map_err(|e| ApiError::Internal(format!("rename {}: {e}", path.display())))?;

        Ok(build_snapshot(next))
    })
    .await
    .map_err(|e| ApiError::Internal(format!("spawn_blocking: {e}")))?;

    let outcome = match &result {
        Ok(_) => Outcome::Ok,
        Err(e) => Outcome::Error(e.to_string()),
    };
    let _ = audit::record(
        ctx,
        "settings",
        "features.update",
        None,
        None,
        outcome,
        started.elapsed().as_millis() as i64,
    )
    .await;
    result
}
