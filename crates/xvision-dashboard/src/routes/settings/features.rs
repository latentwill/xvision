//! `/api/settings/features` — Runtime feature flags.

use axum::{extract::State, Json};
use std::path::{Path, PathBuf};

use xvision_engine::api::settings::features::{
    self, FeatureFlagsSnapshot, UpdateFeatureFlagsRequest,
};

use crate::error::DashboardError;
use crate::state::AppState;

pub(crate) fn resolve_config_path(xvn_home: &Path) -> PathBuf {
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
    let home_cfg = xvn_home.join("config").join("default.toml");
    if home_cfg.is_file() {
        return home_cfg;
    }
    let cwd_cfg = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("config/default.toml");
    if cwd_cfg.is_file() {
        return cwd_cfg;
    }
    home_cfg
}

pub async fn get(State(state): State<AppState>) -> Result<Json<FeatureFlagsSnapshot>, DashboardError> {
    let ctx = state.api_context();
    let cfg_path = resolve_config_path(&ctx.xvn_home);
    let snapshot = features::get(&ctx, &cfg_path).await?;
    Ok(Json(snapshot))
}

pub async fn put(
    State(state): State<AppState>,
    Json(req): Json<UpdateFeatureFlagsRequest>,
) -> Result<Json<FeatureFlagsSnapshot>, DashboardError> {
    let ctx = state.api_context();
    let cfg_path = resolve_config_path(&ctx.xvn_home);
    let snapshot = features::update(&ctx, &cfg_path, req).await?;
    Ok(Json(snapshot))
}
