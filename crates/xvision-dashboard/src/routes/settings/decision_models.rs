//! `/api/settings/decision-models` — Fast decision models (ONNX meta-labeling +
//! local Google Vertex AI cloud-credit configuration and probe).

use axum::{extract::State, Json};
use std::path::PathBuf;

use xvision_engine::api::settings::decision_models::{
    self, DecisionModelsSnapshot, TestOnnxRequest, TestOnnxResult, TestVertexDecisionModelReport,
    TestVertexDecisionModelRequest, UpdateDecisionModelsRequest,
};

use crate::error::DashboardError;
use crate::state::AppState;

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

pub async fn get(
    State(state): State<AppState>,
) -> Result<Json<DecisionModelsSnapshot>, DashboardError> {
    let snapshot = decision_models::get(&state.api_context(), &config_path()).await?;
    Ok(Json(snapshot))
}

pub async fn put(
    State(state): State<AppState>,
    Json(req): Json<UpdateDecisionModelsRequest>,
) -> Result<Json<DecisionModelsSnapshot>, DashboardError> {
    let snapshot = decision_models::update(&state.api_context(), &config_path(), req).await?;
    Ok(Json(snapshot))
}

pub async fn test_vertex(
    State(state): State<AppState>,
    Json(req): Json<TestVertexDecisionModelRequest>,
) -> Result<Json<TestVertexDecisionModelReport>, DashboardError> {
    let report = decision_models::test_vertex(&state.api_context(), &config_path(), req).await?;
    Ok(Json(report))
}

pub async fn test_onnx(
    State(state): State<AppState>,
    Json(req): Json<TestOnnxRequest>,
) -> Result<Json<TestOnnxResult>, DashboardError> {
    let report = decision_models::test_onnx(&state.api_context(), &config_path(), req).await?;
    Ok(Json(report))
}
