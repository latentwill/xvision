//! `/api/regime-router` — 5-Component Portfolio Regime Router routes.

use axum::{extract::State, Json};
use xvision_engine::api::regime_router::{
    self, RegimeClassifyRequest, RegimeRouterSnapshot,
};
use xvision_engine::portfolio::{RegimeRouterConfig, RegimeSimulationReport};

use crate::error::DashboardError;
use crate::routes::settings::features::resolve_config_path;
use crate::state::AppState;

pub async fn get(
    State(state): State<AppState>,
) -> Result<Json<RegimeRouterSnapshot>, DashboardError> {
    let ctx = state.api_context();
    let cfg_path = resolve_config_path(&ctx.xvn_home);
    let snap = regime_router::get(&ctx, Some(&cfg_path)).await?;
    Ok(Json(snap))
}

pub async fn put(
    State(state): State<AppState>,
    Json(config): Json<RegimeRouterConfig>,
) -> Result<Json<RegimeRouterSnapshot>, DashboardError> {
    let ctx = state.api_context();
    let cfg_path = resolve_config_path(&ctx.xvn_home);
    let snap = regime_router::update(&ctx, Some(&cfg_path), config).await?;
    Ok(Json(snap))
}

pub async fn evaluate(
    State(state): State<AppState>,
    Json(req): Json<RegimeClassifyRequest>,
) -> Result<Json<RegimeSimulationReport>, DashboardError> {
    let ctx = state.api_context();
    let cfg_path = resolve_config_path(&ctx.xvn_home);
    let report = regime_router::classify_scenario(&ctx, Some(&cfg_path), req).await?;
    Ok(Json(report))
}
