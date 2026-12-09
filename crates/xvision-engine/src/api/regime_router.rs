//! Engine API for the 5-Component Regime Router (Portfolio Layer).

use std::time::Instant;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use xvision_core::config::load_effective_features;
use xvision_data::alpaca::{BarGranularity, MarketBar};

use crate::api::{
    audit::{self, Outcome},
    scenario as scenario_api, strategy as strategy_api, ApiContext, ApiError, ApiResult,
};
use crate::portfolio::{
    load_regime_router_config, save_regime_router_config, validate_regime_router_config,
    RegimeRouterConfig, RegimeRouterEngine, RegimeSimulationReport,
};
use crate::strategies::store::{strategy_store_dir, FilesystemStore, StrategyStore};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct StrategyBrief {
    pub id: String,
    pub display_name: String,
    pub decision_mode: String,
    pub regime_fit: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeRouterSnapshot {
    pub feature_enabled: bool,
    pub config: RegimeRouterConfig,
    pub available_strategies: Vec<StrategyBrief>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct InlineRegimeBar {
    #[cfg_attr(feature = "ts-export", ts(type = "string"))]
    pub timestamp: DateTime<Utc>,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    #[serde(default)]
    pub volume: f64,
}

impl From<InlineRegimeBar> for MarketBar {
    fn from(b: InlineRegimeBar) -> Self {
        MarketBar {
            timestamp: b.timestamp,
            open: b.open,
            high: b.high,
            low: b.low,
            close: b.close,
            volume: b.volume,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct RegimeClassifyRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario_id: Option<String>,
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(default)]
    pub capital_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bars: Option<Vec<InlineRegimeBar>>,
}

async fn list_strategy_briefs(ctx: &ApiContext) -> Vec<StrategyBrief> {
    let Ok(items) = strategy_api::list(ctx).await else {
        return Vec::new();
    };
    let store = FilesystemStore::new(strategy_store_dir(&ctx.xvn_home));
    let mut briefs = Vec::with_capacity(items.len());
    for item in items {
        let mut decision_mode = "agentic".to_string();
        let mut regime_fit = Vec::new();
        if let Ok(full) = store.load(&item.agent_id).await {
            decision_mode = format!("{:?}", full.decision_mode).to_ascii_lowercase();
            regime_fit = full
                .manifest
                .regime_fit
                .iter()
                .map(|rf| format!("{rf:?}"))
                .collect();
        }
        briefs.push(StrategyBrief {
            id: item.agent_id,
            display_name: item.display_name,
            decision_mode,
            regime_fit,
        });
    }
    briefs
}

pub async fn get(
    ctx: &ApiContext,
    config_path: Option<&std::path::Path>,
) -> ApiResult<RegimeRouterSnapshot> {
    let started = Instant::now();
    let features = load_effective_features(config_path);
    let config = load_regime_router_config(&ctx.xvn_home)?;
    let available_strategies = list_strategy_briefs(ctx).await;
    let snap = RegimeRouterSnapshot {
        feature_enabled: features.regime_router,
        config,
        available_strategies,
    };

    let _ = audit::record(
        ctx,
        "portfolio",
        "regime_router.get",
        None,
        None,
        Outcome::Ok,
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(snap)
}

pub async fn update(
    ctx: &ApiContext,
    config_path: Option<&std::path::Path>,
    config: RegimeRouterConfig,
) -> ApiResult<RegimeRouterSnapshot> {
    let started = Instant::now();
    let result: ApiResult<RegimeRouterConfig> = async {
        validate_regime_router_config(&config)?;
        save_regime_router_config(&ctx.xvn_home, &config)?;
        Ok(config)
    }
    .await;

    let outcome = match &result {
        Ok(_) => Outcome::Ok,
        Err(e) => Outcome::Error(e.to_string()),
    };
    let _ = audit::record(
        ctx,
        "portfolio",
        "regime_router.update",
        None,
        None,
        outcome,
        started.elapsed().as_millis() as i64,
    )
    .await;

    let config = result?;
    let features = load_effective_features(config_path);
    let available_strategies = list_strategy_briefs(ctx).await;
    Ok(RegimeRouterSnapshot {
        feature_enabled: features.regime_router,
        config,
        available_strategies,
    })
}

pub async fn classify_scenario(
    ctx: &ApiContext,
    config_path: Option<&std::path::Path>,
    req: RegimeClassifyRequest,
) -> ApiResult<RegimeSimulationReport> {
    let started = Instant::now();
    let features = load_effective_features(config_path);
    if !features.regime_router {
        return Err(ApiError::Conflict(
            "regime_router feature flag is disabled; enable it in Settings -> Features or via `xvn features set regime_router true`".into(),
        ));
    }

    let router_cfg = load_regime_router_config(&ctx.xvn_home)?;
    let capital_usd = req.capital_usd.unwrap_or(10_000.0);
    if !capital_usd.is_finite() || capital_usd <= 0.0 {
        return Err(ApiError::Validation("capital_usd must be finite and > 0".into()));
    }

    let bars: Vec<MarketBar> = if let Some(inline_bars) = req.bars {
        inline_bars.into_iter().map(Into::into).collect()
    } else {
        let scenario_id = req
            .scenario_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::Validation("either scenario_id or inline bars must be supplied".into())
            })?;
        let s = scenario_api::get(ctx, scenario_id).await?;
        let asset_pair = req
            .asset
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .unwrap_or("BTC/USD")
            .to_string();
        let granularity = BarGranularity::Hour1;
        let cache_key = crate::eval::bars::compute_cache_key(
            &asset_pair,
            granularity,
            s.time_window.start,
            s.time_window.end,
            s.data_source.historical_tag(),
        );
        crate::eval::bars::load_bars(
            ctx,
            &crate::eval::bars::BarCacheArgs {
                cache_key,
                asset_pair,
                granularity,
                start: s.time_window.start,
                end: s.time_window.end,
                data_source_tag: s.data_source.historical_tag().into(),
            },
        )
        .await?
    };

    let result = RegimeRouterEngine::evaluate_bars(&router_cfg, &bars, capital_usd);
    let outcome = match &result {
        Ok(_) => Outcome::Ok,
        Err(e) => Outcome::Error(e.to_string()),
    };
    let _ = audit::record(
        ctx,
        "portfolio",
        "regime_router.evaluate",
        None,
        None,
        outcome,
        started.elapsed().as_millis() as i64,
    )
    .await;
    result
}
