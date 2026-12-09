import { apiFetch } from "./client";

export type MarketRegime = "trend" | "chop" | "crash" | "expansion";

export type TransitionPolicy =
  | "flatten_on_switch"
  | "gradual_rebalance"
  | "hold_existing";

export type RegimeFeatures = {
  adx: number | null;
  di_plus: number | null;
  di_minus: number | null;
  realized_vol: number | null;
  realized_vol_percentile: number | null;
  htf_slope: number | null;
  drawdown_from_peak_pct: number;
};

export type RegimeClassifierConfig = {
  adx_period: number;
  trend_adx_threshold: number;
  vol_window: number;
  vol_percentile_window: number;
  expansion_vol_percentile: number;
  crash_vol_percentile: number;
  crash_drawdown_pct: number;
  htf_aggregation_bars: number;
  htf_slope_lookback: number;
  trend_htf_slope_min: number;
  expansion_htf_slope_min: number;
  crash_htf_slope_max: number;
  min_dwell_bars: number;
};

export type RegimeRouteEntry = {
  regime: MarketRegime;
  strategy_id?: string | null;
  target_weight: number;
  enabled: boolean;
  notes: string;
};

export type CapitalAllocatorConfig = {
  max_total_allocation: number;
  cash_reserve_pct: number;
  crash_cash_floor_pct: number;
  transition_policy: TransitionPolicy;
};

export type RegimeRouterConfig = {
  enabled: boolean;
  classifier: RegimeClassifierConfig;
  routes: RegimeRouteEntry[];
  allocator: CapitalAllocatorConfig;
};

export type StrategyBrief = {
  id: string;
  display_name: string;
  decision_mode: string;
  regime_fit: string[];
};

export type RegimeRouterSnapshot = {
  feature_enabled: boolean;
  config: RegimeRouterConfig;
  available_strategies: StrategyBrief[];
};

export type RegimeClassification = {
  raw_regime: MarketRegime;
  active_regime: MarketRegime;
  reason: string;
  features: RegimeFeatures;
  dwell_bars: number;
};

export type AllocationDecision = {
  active_regime: MarketRegime;
  active_strategy_id?: string | null;
  target_weight: number;
  effective_weight: number;
  allocated_capital_usd: number;
  cash_reserve_usd: number;
  transition_policy: TransitionPolicy;
  reason: string;
};

export type RegimeBarCount = {
  regime: MarketRegime;
  bars: number;
  pct: number;
};

export type RegimeTransition = {
  bar_index: number;
  timestamp: string;
  from_regime: MarketRegime;
  to_regime: MarketRegime;
  from_strategy_id?: string | null;
  to_strategy_id?: string | null;
  reason: string;
  features: RegimeFeatures;
};

export type RegimeSimulationReport = {
  bars_evaluated: number;
  capital_usd: number;
  current: RegimeClassification;
  allocation: AllocationDecision;
  distribution: RegimeBarCount[];
  transitions: RegimeTransition[];
};

export type RegimeClassifyRequest = {
  scenario_id?: string;
  asset?: string;
  capital_usd?: number;
};

export const regimeRouterKeys = {
  all: ["regime-router"] as const,
};

export function getRegimeRouter(): Promise<RegimeRouterSnapshot> {
  return apiFetch<RegimeRouterSnapshot>("/api/regime-router");
}

export function updateRegimeRouter(
  config: RegimeRouterConfig,
): Promise<RegimeRouterSnapshot> {
  return apiFetch<RegimeRouterSnapshot>("/api/regime-router", {
    method: "PUT",
    body: JSON.stringify(config),
  });
}

export function evaluateRegimeRouter(
  body: RegimeClassifyRequest,
): Promise<RegimeSimulationReport> {
  return apiFetch<RegimeSimulationReport>("/api/regime-router/evaluate", {
    method: "POST",
    body: JSON.stringify(body),
  });
}
