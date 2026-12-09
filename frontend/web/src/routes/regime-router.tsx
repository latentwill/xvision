import { useEffect, useState } from "react";
import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Topbar } from "@/components/shell/Topbar";
import { Card } from "@/components/primitives/Card";
import { Pill } from "@/components/primitives/Pill";
import { ApiError } from "@/api/client";
import { listScenarios, scenarioKeys } from "@/api/scenarios";
import {
  evaluateRegimeRouter,
  getRegimeRouter,
  regimeRouterKeys,
  updateRegimeRouter,
  type MarketRegime,
  type RegimeRouterConfig,
  type RegimeRouterSnapshot,
  type RegimeSimulationReport,
  type TransitionPolicy,
} from "@/api/regime-router";

function errText(err: unknown): string {
  if (err instanceof ApiError) return err.message;
  if (err instanceof Error) return err.message;
  return String(err);
}

const REGIME_LABELS: Record<MarketRegime, { label: string; tone: "info" | "warn" | "danger" | "gold" }> = {
  trend: { label: "Trend", tone: "info" },
  chop: { label: "Chop", tone: "warn" },
  crash: { label: "Crash", tone: "danger" },
  expansion: { label: "Expansion", tone: "gold" },
};

export function RegimeRouterRoute() {
  const qc = useQueryClient();
  const routerQ = useQuery({
    queryKey: regimeRouterKeys.all,
    queryFn: getRegimeRouter,
  });
  const scenariosQ = useQuery({
    queryKey: scenarioKeys.list(),
    queryFn: () => listScenarios(),
  });

  const [draft, setDraft] = useState<RegimeRouterConfig | null>(null);
  const [savedNote, setSavedNote] = useState<string | null>(null);
  const [simScenarioId, setSimScenarioId] = useState("");
  const [simAsset, setSimAsset] = useState("BTC/USD");
  const [simCapital, setSimCapital] = useState(10000);
  const [simReport, setSimReport] = useState<RegimeSimulationReport | null>(null);

  useEffect(() => {
    if (routerQ.data) {
      setDraft(routerQ.data.config);
    }
  }, [routerQ.data]);

  useEffect(() => {
    if (!simScenarioId && scenariosQ.data && scenariosQ.data.length > 0) {
      setSimScenarioId(scenariosQ.data[0].id);
    }
  }, [scenariosQ.data, simScenarioId]);

  const saveMutation = useMutation({
    mutationFn: (cfg: RegimeRouterConfig) => updateRegimeRouter(cfg),
    onSuccess: (snap: RegimeRouterSnapshot) => {
      qc.setQueryData(regimeRouterKeys.all, snap);
      setDraft(snap.config);
      setSavedNote("Regime router configuration saved.");
      window.setTimeout(() => setSavedNote(null), 2000);
    },
  });

  const evalMutation = useMutation({
    mutationFn: () =>
      evaluateRegimeRouter({
        scenario_id: simScenarioId,
        asset: simAsset.trim() || "BTC/USD",
        capital_usd: simCapital,
      }),
    onSuccess: (report) => setSimReport(report),
  });

  if (routerQ.isLoading || !draft) {
    return (
      <>
        <Topbar
          title="Regime Router"
          sub="5-component deterministic portfolio classifier & strategy router"
        />
        <Card className="p-5">
          <p className="text-[13px] text-text-2">Loading regime router…</p>
        </Card>
      </>
    );
  }

  if (routerQ.isError || !routerQ.data) {
    return (
      <>
        <Topbar
          title="Regime Router"
          sub="5-component deterministic portfolio classifier & strategy router"
        />
        <Card className="p-5">
          <p role="alert" className="text-[13px] text-danger">
            Failed to load regime router: {errText(routerQ.error)}
          </p>
        </Card>
      </>
    );
  }

  const snap = routerQ.data;
  const dirty = JSON.stringify(draft) !== JSON.stringify(snap.config);

  return (
    <>
      <Topbar
        title="Regime Router"
        sub="5-component deterministic portfolio classifier & strategy router"
      />
      <div className="space-y-5">
        {!snap.feature_enabled ? (
          <Card className="p-4 border-warn">
            <div className="flex items-center justify-between gap-4">
              <div className="text-[13px] text-warn">
                The <code className="font-mono">regime_router</code> feature flag is currently disabled.
              </div>
              <Link
                to="/settings/features"
                className="text-[12px] text-gold hover:underline shrink-0"
              >
                Enable in Settings → Features
              </Link>
            </div>
          </Card>
        ) : null}

        {/* Save Header */}
        <Card className="p-5">
          <div className="flex items-center justify-between gap-4">
            <div className="space-y-1">
              <div className="flex items-center gap-2">
                <h2 className="m-0 font-sans font-medium text-[18px] text-text">
                  5-Component Portfolio Router
                </h2>
                <Pill tone={draft.enabled && snap.feature_enabled ? "info" : "warn"}>
                  {draft.enabled && snap.feature_enabled ? "active" : "inactive"}
                </Pill>
              </div>
              <p className="m-0 text-[12px] text-text-3">
                Classifies market regime causally via ADX, realized-volatility percentile, HTF slope,
                and drawdown, then routes capital across specialized Stage-A/B strategies.
              </p>
            </div>
            <div className="flex items-center gap-3 shrink-0">
              <label className="inline-flex items-center gap-2 text-[12px] text-text-2 cursor-pointer">
                <input
                  type="checkbox"
                  checked={draft.enabled}
                  onChange={(e) =>
                    setDraft((prev) => (prev ? { ...prev, enabled: e.target.checked } : prev))
                  }
                  className="h-4 w-4 accent-gold"
                />
                Router enabled
              </label>
              <button
                type="button"
                onClick={() => saveMutation.mutate(draft)}
                disabled={!dirty || saveMutation.isPending}
                className="px-3 py-1.5 rounded text-[13px] font-medium border border-gold text-gold hover:bg-gold/10 disabled:opacity-50 disabled:cursor-not-allowed"
              >
                {saveMutation.isPending ? "Saving…" : "Save router"}
              </button>
            </div>
          </div>
          {savedNote ? <p className="m-0 mt-2 text-[12px] text-success">{savedNote}</p> : null}
          {saveMutation.isError ? (
            <p role="alert" className="m-0 mt-2 text-[12px] text-danger font-mono">
              {errText(saveMutation.error)}
            </p>
          ) : null}
        </Card>

        {/* Components 1 & 2: Feature Extractor + Deterministic Classifier */}
        <Card className="p-5">
          <h3 className="m-0 mb-1 font-sans font-medium text-[16px] text-text">
            Components 1 & 2 · Feature Extractor & Deterministic Classifier
          </h3>
          <p className="m-0 mb-4 text-[12px] text-text-3">
            ADX, realized volatility percentile, causal HTF normalized slope, and drawdown thresholds.
          </p>
          <div className="grid grid-cols-2 sm:grid-cols-3 gap-3 text-[12px]">
            <NumField
              label="ADX period"
              value={draft.classifier.adx_period}
              step={1}
              onChange={(v) =>
                setDraft((p) =>
                  p ? { ...p, classifier: { ...p.classifier, adx_period: Math.max(2, Math.round(v)) } } : p,
                )
              }
            />
            <NumField
              label="Trend ADX min"
              value={draft.classifier.trend_adx_threshold}
              step={0.5}
              onChange={(v) =>
                setDraft((p) =>
                  p ? { ...p, classifier: { ...p.classifier, trend_adx_threshold: v } } : p,
                )
              }
            />
            <NumField
              label="Vol window (bars)"
              value={draft.classifier.vol_window}
              step={1}
              onChange={(v) =>
                setDraft((p) =>
                  p ? { ...p, classifier: { ...p.classifier, vol_window: Math.max(2, Math.round(v)) } } : p,
                )
              }
            />
            <NumField
              label="Vol percentile lookback"
              value={draft.classifier.vol_percentile_window}
              step={5}
              onChange={(v) =>
                setDraft((p) =>
                  p
                    ? {
                        ...p,
                        classifier: { ...p.classifier, vol_percentile_window: Math.max(2, Math.round(v)) },
                      }
                    : p,
                )
              }
            />
            <NumField
              label="Expansion vol pct"
              value={draft.classifier.expansion_vol_percentile}
              step={1}
              onChange={(v) =>
                setDraft((p) =>
                  p ? { ...p, classifier: { ...p.classifier, expansion_vol_percentile: v } } : p,
                )
              }
            />
            <NumField
              label="Crash vol pct"
              value={draft.classifier.crash_vol_percentile}
              step={1}
              onChange={(v) =>
                setDraft((p) =>
                  p ? { ...p, classifier: { ...p.classifier, crash_vol_percentile: v } } : p,
                )
              }
            />
            <NumField
              label="Crash drawdown (%)"
              value={draft.classifier.crash_drawdown_pct}
              step={0.5}
              onChange={(v) =>
                setDraft((p) =>
                  p ? { ...p, classifier: { ...p.classifier, crash_drawdown_pct: v } } : p,
                )
              }
            />
            <NumField
              label="HTF agg (bars)"
              value={draft.classifier.htf_aggregation_bars}
              step={1}
              onChange={(v) =>
                setDraft((p) =>
                  p
                    ? {
                        ...p,
                        classifier: { ...p.classifier, htf_aggregation_bars: Math.max(1, Math.round(v)) },
                      }
                    : p,
                )
              }
            />
            <NumField
              label="Min dwell (bars)"
              value={draft.classifier.min_dwell_bars}
              step={1}
              onChange={(v) =>
                setDraft((p) =>
                  p
                    ? { ...p, classifier: { ...p.classifier, min_dwell_bars: Math.max(1, Math.round(v)) } }
                    : p,
                )
              }
            />
          </div>
        </Card>

        {/* Component 3: Regime Route Table */}
        <Card className="p-5">
          <h3 className="m-0 mb-1 font-sans font-medium text-[16px] text-text">
            Component 3 · Regime Route Table
          </h3>
          <p className="m-0 mb-4 text-[12px] text-text-3">
            Map each regime to a specialized Stage-A/B strategy or leave unassigned to stay in cash.
          </p>
          <div className="space-y-3">
            {draft.routes.map((route, idx) => {
              const meta = REGIME_LABELS[route.regime];
              return (
                <div
                  key={route.regime}
                  className="p-3.5 rounded border border-border-soft bg-surface-elev grid grid-cols-1 sm:grid-cols-12 gap-3 items-center"
                >
                  <div className="sm:col-span-2 flex items-center gap-2">
                    <Pill tone={meta.tone}>{meta.label}</Pill>
                  </div>
                  <div className="sm:col-span-5">
                    <label className="block text-[11px] text-text-3 mb-1">
                      Assigned strategy
                    </label>
                    <select
                      aria-label={`Strategy for ${route.regime}`}
                      value={route.strategy_id ?? ""}
                      onChange={(e) => {
                        const val = e.target.value || null;
                        setDraft((p) => {
                          if (!p) return p;
                          const next = [...p.routes];
                          next[idx] = { ...next[idx], strategy_id: val };
                          return { ...p, routes: next };
                        });
                      }}
                      className="w-full px-2.5 py-1.5 bg-bg border border-border rounded text-text text-[12px]"
                    >
                      <option value="">Cash / Defensive flat</option>
                      {snap.available_strategies.map((s) => (
                        <option key={s.id} value={s.id}>
                          {s.display_name} ({s.decision_mode})
                        </option>
                      ))}
                    </select>
                  </div>
                  <div className="sm:col-span-3">
                    <label className="block text-[11px] text-text-3 mb-1">
                      Target weight ({Math.round(route.target_weight * 100)}%)
                    </label>
                    <input
                      type="number"
                      min={0}
                      max={1}
                      step={0.05}
                      value={route.target_weight}
                      onChange={(e) => {
                        const val = Number(e.target.value);
                        if (!Number.isFinite(val)) return;
                        setDraft((p) => {
                          if (!p) return p;
                          const next = [...p.routes];
                          next[idx] = { ...next[idx], target_weight: Math.min(1, Math.max(0, val)) };
                          return { ...p, routes: next };
                        });
                      }}
                      className="w-full px-2.5 py-1.5 bg-bg border border-border rounded text-text text-[12px] font-mono"
                    />
                  </div>
                  <div className="sm:col-span-2 flex items-center justify-end gap-2 pt-3 sm:pt-0">
                    <label className="inline-flex items-center gap-1.5 text-[12px] text-text-2 cursor-pointer">
                      <input
                        type="checkbox"
                        checked={route.enabled}
                        onChange={(e) => {
                          const checked = e.target.checked;
                          setDraft((p) => {
                            if (!p) return p;
                            const next = [...p.routes];
                            next[idx] = { ...next[idx], enabled: checked };
                            return { ...p, routes: next };
                          });
                        }}
                        className="h-4 w-4 accent-gold"
                      />
                      Enabled
                    </label>
                  </div>
                </div>
              );
            })}
          </div>
        </Card>

        {/* Component 4: Capital Allocator */}
        <Card className="p-5">
          <h3 className="m-0 mb-1 font-sans font-medium text-[16px] text-text">
            Component 4 · Capital Allocator
          </h3>
          <p className="m-0 mb-4 text-[12px] text-text-3">
            Portfolio-wide capital caps, crash cash floor, and regime switch transition policy.
          </p>
          <div className="grid grid-cols-1 sm:grid-cols-4 gap-3 text-[12px]">
            <NumField
              label="Max total allocation (0..1)"
              value={draft.allocator.max_total_allocation}
              step={0.05}
              onChange={(v) =>
                setDraft((p) =>
                  p ? { ...p, allocator: { ...p.allocator, max_total_allocation: v } } : p,
                )
              }
            />
            <NumField
              label="Cash reserve (0..1)"
              value={draft.allocator.cash_reserve_pct}
              step={0.05}
              onChange={(v) =>
                setDraft((p) =>
                  p ? { ...p, allocator: { ...p.allocator, cash_reserve_pct: v } } : p,
                )
              }
            />
            <NumField
              label="Crash cash floor (0..1)"
              value={draft.allocator.crash_cash_floor_pct}
              step={0.05}
              onChange={(v) =>
                setDraft((p) =>
                  p ? { ...p, allocator: { ...p.allocator, crash_cash_floor_pct: v } } : p,
                )
              }
            />
            <div>
              <label className="block text-[11px] text-text-3 mb-1">
                Transition policy
              </label>
              <select
                value={draft.allocator.transition_policy}
                onChange={(e) =>
                  setDraft((p) =>
                    p
                      ? {
                          ...p,
                          allocator: {
                            ...p.allocator,
                            transition_policy: e.target.value as TransitionPolicy,
                          },
                        }
                      : p,
                  )
                }
                className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text text-[12px]"
              >
                <option value="flatten_on_switch">Flatten on switch</option>
                <option value="gradual_rebalance">Gradual rebalance</option>
                <option value="hold_existing">Hold existing</option>
              </select>
            </div>
          </div>
        </Card>

        {/* Component 5: Portfolio Router Engine Evaluator */}
        <Card className="p-5">
          <h3 className="m-0 mb-1 font-sans font-medium text-[16px] text-text">
            Component 5 · Portfolio Router Simulator
          </h3>
          <p className="m-0 mb-4 text-[12px] text-text-3">
            Run the causal 5-component classifier and capital allocator against a cached scenario.
          </p>
          <div className="flex flex-wrap items-end gap-3 mb-4">
            <div className="flex-1 min-w-[200px]">
              <label className="block text-[11px] text-text-3 mb-1">Scenario</label>
              <select
                value={simScenarioId}
                onChange={(e) => setSimScenarioId(e.target.value)}
                className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text text-[12px]"
              >
                {(scenariosQ.data ?? []).map((sc) => (
                  <option key={sc.id} value={sc.id}>
                    {sc.display_name} ({sc.id})
                  </option>
                ))}
              </select>
            </div>
            <div className="w-32">
              <label className="block text-[11px] text-text-3 mb-1">Asset</label>
              <input
                type="text"
                value={simAsset}
                onChange={(e) => setSimAsset(e.target.value)}
                className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text text-[12px] font-mono"
              />
            </div>
            <div className="w-36">
              <label className="block text-[11px] text-text-3 mb-1">Capital (USD)</label>
              <input
                type="number"
                value={simCapital}
                onChange={(e) => setSimCapital(Number(e.target.value) || 10000)}
                className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text text-[12px] font-mono"
              />
            </div>
            <button
              type="button"
              onClick={() => evalMutation.mutate()}
              disabled={!simScenarioId || !snap.feature_enabled || evalMutation.isPending}
              className="px-3 py-1.5 rounded text-[13px] font-medium border border-gold text-gold hover:bg-gold/10 disabled:opacity-50 disabled:cursor-not-allowed"
            >
              {evalMutation.isPending ? "Evaluating…" : "Evaluate regime"}
            </button>
          </div>

          {evalMutation.isError ? (
            <p role="alert" className="m-0 mb-3 text-[12px] text-danger font-mono">
              {errText(evalMutation.error)}
            </p>
          ) : null}

          {simReport ? (
            <div className="space-y-4 pt-2 border-t border-border-soft">
              <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
                <div className="p-3 rounded bg-surface-elev border border-border-soft">
                  <div className="text-[11px] text-text-3">Active Regime</div>
                  <div className="mt-1 flex items-center gap-2">
                    <Pill tone={REGIME_LABELS[simReport.current.active_regime].tone}>
                      {REGIME_LABELS[simReport.current.active_regime].label}
                    </Pill>
                    <span className="text-[11px] font-mono text-text-2">
                      dwell {simReport.current.dwell_bars} bars
                    </span>
                  </div>
                  <div className="mt-1 text-[11px] text-text-3">
                    {simReport.current.reason}
                  </div>
                </div>

                <div className="p-3 rounded bg-surface-elev border border-border-soft">
                  <div className="text-[11px] text-text-3">Capital Allocation</div>
                  <div className="mt-1 text-[14px] font-mono text-text">
                    ${simReport.allocation.allocated_capital_usd.toFixed(2)} allocated
                  </div>
                  <div className="text-[11px] text-text-2 font-mono">
                    ${simReport.allocation.cash_reserve_usd.toFixed(2)} cash ·{" "}
                    {simReport.allocation.active_strategy_id ?? "cash"}
                  </div>
                </div>

                <div className="p-3 rounded bg-surface-elev border border-border-soft">
                  <div className="text-[11px] text-text-3">Classifier Features</div>
                  <div className="mt-1 text-[12px] font-mono text-text-2 space-y-0.5">
                    <div>
                      ADX: {simReport.current.features.adx?.toFixed(1) ?? "—"} · Vol Pct:{" "}
                      {simReport.current.features.realized_vol_percentile?.toFixed(1) ?? "—"}
                    </div>
                    <div>
                      HTF slope:{" "}
                      {simReport.current.features.htf_slope?.toFixed(5) ?? "—"} · DD:{" "}
                      {simReport.current.features.drawdown_from_peak_pct.toFixed(2)}%
                    </div>
                  </div>
                </div>
              </div>

              <div>
                <div className="text-[12px] text-text-2 mb-2">
                  Regime Distribution ({simReport.bars_evaluated} bars · {simReport.transitions.length} transitions)
                </div>
                <div className="grid grid-cols-4 gap-2">
                  {simReport.distribution.map((d) => (
                    <div
                      key={d.regime}
                      className="p-2.5 rounded bg-surface-elev border border-border-soft text-[12px]"
                    >
                      <div className="flex items-center justify-between">
                        <span className="text-text-2 capitalize">{d.regime}</span>
                        <span className="font-mono text-text">{d.pct.toFixed(1)}%</span>
                      </div>
                      <div className="text-[11px] font-mono text-text-3">
                        {d.bars} bars
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            </div>
          ) : null}
        </Card>
      </div>
    </>
  );
}

function NumField({
  label,
  value,
  step,
  onChange,
}: {
  label: string;
  value: number;
  step: number;
  onChange: (v: number) => void;
}) {
  return (
    <div>
      <label className="block text-[11px] text-text-3 mb-1">{label}</label>
      <input
        type="number"
        step={step}
        value={value}
        onChange={(e) => {
          const v = Number(e.target.value);
          if (Number.isFinite(v)) onChange(v);
        }}
        className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text text-[12px] font-mono"
      />
    </div>
  );
}
