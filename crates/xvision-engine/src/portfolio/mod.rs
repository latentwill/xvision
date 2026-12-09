//! Portfolio-layer routing and capital allocation across specialized strategies.

pub mod regime_router;

pub use regime_router::{
    default_routes, load_regime_router_config, save_regime_router_config, validate_regime_router_config,
    AllocationDecision, CapitalAllocatorConfig, MarketRegime, RegimeBarCount, RegimeClassification,
    RegimeClassifierConfig, RegimeFeatureExtractor, RegimeFeatures, RegimeRouteEntry,
    RegimeRouterConfig, RegimeRouterEngine, RegimeSimulationReport, RegimeTransition,
    TransitionPolicy,
};
