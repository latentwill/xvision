import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { RegimeRouterRoute } from "./regime-router";
import type { RegimeRouterSnapshot, RegimeSimulationReport } from "@/api/regime-router";

vi.mock("@/api/regime-router", async () => {
  const actual = await vi.importActual<typeof import("@/api/regime-router")>(
    "@/api/regime-router",
  );
  return {
    ...actual,
    getRegimeRouter: vi.fn(),
    updateRegimeRouter: vi.fn(),
    evaluateRegimeRouter: vi.fn(),
  };
});

vi.mock("@/api/scenarios", async () => {
  const actual = await vi.importActual<typeof import("@/api/scenarios")>("@/api/scenarios");
  return {
    ...actual,
    listScenarios: vi.fn().mockResolvedValue([
      { id: "scen-btc-1", display_name: "BTC Sample" },
    ]),
  };
});

const routerApi = await import("@/api/regime-router");

function makeSnap(): RegimeRouterSnapshot {
  return {
    feature_enabled: true,
    config: {
      enabled: true,
      classifier: {
        adx_period: 14,
        trend_adx_threshold: 22,
        vol_window: 20,
        vol_percentile_window: 100,
        expansion_vol_percentile: 70,
        crash_vol_percentile: 90,
        crash_drawdown_pct: 10,
        htf_aggregation_bars: 4,
        htf_slope_lookback: 8,
        trend_htf_slope_min: 0.0003,
        expansion_htf_slope_min: 0.0005,
        crash_htf_slope_max: -0.001,
        min_dwell_bars: 3,
      },
      routes: [
        { regime: "trend", strategy_id: null, target_weight: 0.85, enabled: true, notes: "" },
        { regime: "chop", strategy_id: null, target_weight: 0.5, enabled: true, notes: "" },
        { regime: "crash", strategy_id: null, target_weight: 0.2, enabled: true, notes: "" },
        { regime: "expansion", strategy_id: null, target_weight: 0.95, enabled: true, notes: "" },
      ],
      allocator: {
        max_total_allocation: 1.0,
        cash_reserve_pct: 0.05,
        crash_cash_floor_pct: 0.5,
        transition_policy: "flatten_on_switch",
      },
    },
    available_strategies: [
      {
        id: "strat-donchian",
        display_name: "Donchian DI Trend",
        decision_mode: "mechanistic",
        regime_fit: ["TrendingBull"],
      },
    ],
  };
}

function renderWithClient() {
  const qc = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <MemoryRouter>
      <QueryClientProvider client={qc}>
        <RegimeRouterRoute />
      </QueryClientProvider>
    </MemoryRouter>,
  );
}

describe("RegimeRouterRoute", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });
  afterEach(() => {
    cleanup();
  });

  it("assigns a strategy to trend regime, saves, and runs evaluation", async () => {
    const snap = makeSnap();
    vi.mocked(routerApi.getRegimeRouter).mockResolvedValue(snap);
    vi.mocked(routerApi.updateRegimeRouter).mockResolvedValue(snap);
    const report: RegimeSimulationReport = {
      bars_evaluated: 120,
      capital_usd: 10000,
      current: {
        raw_regime: "trend",
        active_regime: "trend",
        reason: "adx 28.0 >= 22.0",
        features: {
          adx: 28.0,
          di_plus: 30.0,
          di_minus: 12.0,
          realized_vol: 0.012,
          realized_vol_percentile: 55.0,
          htf_slope: 0.001,
          drawdown_from_peak_pct: 1.5,
        },
        dwell_bars: 5,
      },
      allocation: {
        active_regime: "trend",
        active_strategy_id: "strat-donchian",
        target_weight: 0.85,
        effective_weight: 0.85,
        allocated_capital_usd: 8500,
        cash_reserve_usd: 1500,
        transition_policy: "flatten_on_switch",
        reason: "routed trend -> strat-donchian",
      },
      distribution: [
        { regime: "trend", bars: 80, pct: 66.7 },
        { regime: "chop", bars: 40, pct: 33.3 },
        { regime: "crash", bars: 0, pct: 0 },
        { regime: "expansion", bars: 0, pct: 0 },
      ],
      transitions: [],
    };
    vi.mocked(routerApi.evaluateRegimeRouter).mockResolvedValue(report);

    renderWithClient();

    const select = await screen.findByLabelText("Strategy for trend");
    fireEvent.change(select, { target: { value: "strat-donchian" } });

    const saveBtn = screen.getByRole("button", { name: "Save router" });
    fireEvent.click(saveBtn);
    await waitFor(() => expect(routerApi.updateRegimeRouter).toHaveBeenCalled());

    const evalBtn = screen.getByRole("button", { name: "Evaluate regime" });
    fireEvent.click(evalBtn);
    expect(await screen.findByText(/8500\.00 allocated/)).toBeTruthy();
  });
});
