import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Card } from "@/components/primitives/Card";
import { Pill } from "@/components/primitives/Pill";
import { ApiError } from "@/api/client";
import { featureKeys, getFeatureFlags } from "@/api/features";
import {
  clearExitPolicy,
  setExitPolicy,
  strategyKeys,
  type ExitPolicyConfig,
  type PartialTpLeg,
  type Strategy,
} from "@/api/strategies";

const DEFAULT_EXIT_POLICY: ExitPolicyConfig = {
  enabled: true,
  atr_trailing_stop: {
    enabled: true,
    atr_period: 14,
    atr_multiplier: 2.5,
    activation_profit_pct: null,
    use_current_atr: true,
  },
  vol_adjusted_time_exit: {
    enabled: true,
    base_bars: 24,
    min_bars: 6,
    max_bars: 72,
    reference_vol_pct: 1.0,
    vol_scale_strength: 0.75,
  },
  partial_tp_legs: [
    {
      label: "TP1",
      target_pct: null,
      target_atr_mult: 1.5,
      close_fraction: 0.5,
      move_sl_to_breakeven: true,
    },
    {
      label: "TP2",
      target_pct: null,
      target_atr_mult: 3.0,
      close_fraction: 0.5,
      move_sl_to_breakeven: false,
    },
  ],
  hard_stop_loss_pct: 2.5,
  hard_stop_loss_atr_mult: 2.0,
  opportunity_cost_min_progress_pct: null,
  opportunity_cost_check_bars: null,
};

export function ExitPolicyCard({ strategy }: { strategy: Strategy }) {
  const qc = useQueryClient();
  const id = strategy.manifest.id;
  const featuresQ = useQuery({
    queryKey: featureKeys.all,
    queryFn: getFeatureFlags,
  });

  const [draft, setDraft] = useState<ExitPolicyConfig>(
    () => strategy.exit_policy ?? DEFAULT_EXIT_POLICY,
  );
  const [savedFlash, setSavedFlash] = useState<string | null>(null);

  useEffect(() => {
    setDraft(strategy.exit_policy ?? DEFAULT_EXIT_POLICY);
  }, [strategy.exit_policy]);

  const saveMut = useMutation({
    mutationFn: () => setExitPolicy(id, draft),
    onSuccess: (updated) => {
      qc.setQueryData(strategyKeys.detail(id), updated);
      setSavedFlash("Exit policy saved.");
      window.setTimeout(() => setSavedFlash(null), 1800);
    },
  });

  const clearMut = useMutation({
    mutationFn: () => clearExitPolicy(id),
    onSuccess: (updated) => {
      qc.setQueryData(strategyKeys.detail(id), updated);
      setSavedFlash("Exit policy cleared.");
      window.setTimeout(() => setSavedFlash(null), 1800);
    },
  });

  const featureDisabled = featuresQ.data && !featuresQ.data.flags.decoupled_exit_engine;
  const trail = draft.atr_trailing_stop ?? DEFAULT_EXIT_POLICY.atr_trailing_stop!;
  const te = draft.vol_adjusted_time_exit ?? DEFAULT_EXIT_POLICY.vol_adjusted_time_exit!;

  const updateLeg = (idx: number, patch: Partial<PartialTpLeg>) => {
    setDraft((prev) => {
      const nextLegs = [...prev.partial_tp_legs];
      nextLegs[idx] = { ...nextLegs[idx], ...patch };
      return { ...prev, partial_tp_legs: nextLegs };
    });
  };

  return (
    <Card id="strategy-exit-policy" className="p-5">
      <div className="flex items-start justify-between gap-4 mb-3">
        <div>
          <div className="flex items-center gap-2 flex-wrap">
            <h3 className="m-0 font-sans font-medium text-[18px] text-text">
              Decoupled Exit Engine
            </h3>
            <Pill tone={strategy.exit_policy?.enabled ? "info" : "default"}>
              {strategy.exit_policy?.enabled ? "configured" : "default / off"}
            </Pill>
            {featureDisabled ? (
              <Pill tone="warn">feature flag disabled</Pill>
            ) : null}
          </div>
          <p className="m-0 mt-1 text-[12px] text-text-3">
            ATR-scaled trailing stops, volatility-adjusted time exits, and multi-leg partial take-profits
            decoupled from entry signal logic.
          </p>
        </div>

        <label className="inline-flex items-center gap-2 text-[12px] text-text-2 cursor-pointer shrink-0">
          <input
            type="checkbox"
            checked={draft.enabled}
            onChange={(e) =>
              setDraft((p) => ({ ...p, enabled: e.target.checked }))
            }
            className="h-4 w-4 accent-gold"
          />
          Enable exit engine
        </label>
      </div>

      {/* ATR Trailing Stop */}
      <div className="p-3.5 rounded border border-border-soft bg-surface-elev mb-3 space-y-2.5">
        <div className="flex items-center justify-between">
          <span className="text-[13px] font-medium text-text">
            ATR-Scaled Trailing Stop
          </span>
          <label className="inline-flex items-center gap-1.5 text-[12px] text-text-2 cursor-pointer">
            <input
              type="checkbox"
              checked={trail.enabled}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  atr_trailing_stop: { ...trail, enabled: e.target.checked },
                }))
              }
              className="h-4 w-4 accent-gold"
            />
            Active
          </label>
        </div>
        <div className="grid grid-cols-2 sm:grid-cols-4 gap-3 text-[12px]">
          <div>
            <label className="block text-[11px] text-text-3 mb-1">ATR period</label>
            <input
              type="number"
              min={2}
              value={trail.atr_period}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  atr_trailing_stop: {
                    ...trail,
                    atr_period: Math.max(2, Number(e.target.value) || 14),
                  },
                }))
              }
              className="w-full px-2 py-1 bg-bg border border-border rounded text-text font-mono"
            />
          </div>
          <div>
            <label className="block text-[11px] text-text-3 mb-1">ATR multiplier</label>
            <input
              type="number"
              step={0.1}
              min={0.1}
              value={trail.atr_multiplier}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  atr_trailing_stop: {
                    ...trail,
                    atr_multiplier: Number(e.target.value) || 2.5,
                  },
                }))
              }
              className="w-full px-2 py-1 bg-bg border border-border rounded text-text font-mono"
            />
          </div>
          <div>
            <label className="block text-[11px] text-text-3 mb-1">Hard SL (%)</label>
            <input
              type="number"
              step={0.1}
              value={draft.hard_stop_loss_pct ?? ""}
              placeholder="none"
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  hard_stop_loss_pct: e.target.value === "" ? null : Number(e.target.value),
                }))
              }
              className="w-full px-2 py-1 bg-bg border border-border rounded text-text font-mono"
            />
          </div>
          <div>
            <label className="block text-[11px] text-text-3 mb-1">Hard SL (ATR ×)</label>
            <input
              type="number"
              step={0.1}
              value={draft.hard_stop_loss_atr_mult ?? ""}
              placeholder="none"
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  hard_stop_loss_atr_mult: e.target.value === "" ? null : Number(e.target.value),
                }))
              }
              className="w-full px-2 py-1 bg-bg border border-border rounded text-text font-mono"
            />
          </div>
        </div>
      </div>

      {/* Volatility-Adjusted Time Exit */}
      <div className="p-3.5 rounded border border-border-soft bg-surface-elev mb-3 space-y-2.5">
        <div className="flex items-center justify-between">
          <span className="text-[13px] font-medium text-text">
            Volatility-Adjusted Time Exit
          </span>
          <label className="inline-flex items-center gap-1.5 text-[12px] text-text-2 cursor-pointer">
            <input
              type="checkbox"
              checked={te.enabled}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  vol_adjusted_time_exit: { ...te, enabled: e.target.checked },
                }))
              }
              className="h-4 w-4 accent-gold"
            />
            Active
          </label>
        </div>
        <div className="grid grid-cols-2 sm:grid-cols-5 gap-3 text-[12px]">
          <div>
            <label className="block text-[11px] text-text-3 mb-1">Base bars</label>
            <input
              type="number"
              min={1}
              value={te.base_bars}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  vol_adjusted_time_exit: { ...te, base_bars: Math.max(1, Number(e.target.value) || 24) },
                }))
              }
              className="w-full px-2 py-1 bg-bg border border-border rounded text-text font-mono"
            />
          </div>
          <div>
            <label className="block text-[11px] text-text-3 mb-1">Min bars</label>
            <input
              type="number"
              min={1}
              value={te.min_bars}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  vol_adjusted_time_exit: { ...te, min_bars: Math.max(1, Number(e.target.value) || 6) },
                }))
              }
              className="w-full px-2 py-1 bg-bg border border-border rounded text-text font-mono"
            />
          </div>
          <div>
            <label className="block text-[11px] text-text-3 mb-1">Max bars</label>
            <input
              type="number"
              min={1}
              value={te.max_bars}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  vol_adjusted_time_exit: { ...te, max_bars: Math.max(1, Number(e.target.value) || 72) },
                }))
              }
              className="w-full px-2 py-1 bg-bg border border-border rounded text-text font-mono"
            />
          </div>
          <div>
            <label className="block text-[11px] text-text-3 mb-1">Ref vol (%)</label>
            <input
              type="number"
              step={0.1}
              value={te.reference_vol_pct}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  vol_adjusted_time_exit: {
                    ...te,
                    reference_vol_pct: Number(e.target.value) || 1.0,
                  },
                }))
              }
              className="w-full px-2 py-1 bg-bg border border-border rounded text-text font-mono"
            />
          </div>
          <div>
            <label className="block text-[11px] text-text-3 mb-1">Vol scale</label>
            <input
              type="number"
              step={0.05}
              value={te.vol_scale_strength}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  vol_adjusted_time_exit: {
                    ...te,
                    vol_scale_strength: Number(e.target.value) || 0,
                  },
                }))
              }
              className="w-full px-2 py-1 bg-bg border border-border rounded text-text font-mono"
            />
          </div>
        </div>
      </div>

      {/* Partial TP Legs */}
      <div className="p-3.5 rounded border border-border-soft bg-surface-elev mb-4 space-y-2.5">
        <div className="flex items-center justify-between">
          <span className="text-[13px] font-medium text-text">Partial TP Legs</span>
          <button
            type="button"
            onClick={() =>
              setDraft((p) => ({
                ...p,
                partial_tp_legs: [
                  ...p.partial_tp_legs,
                  {
                    label: `TP${p.partial_tp_legs.length + 1}`,
                    target_pct: 2.0,
                    target_atr_mult: null,
                    close_fraction: 0.25,
                    move_sl_to_breakeven: false,
                  },
                ],
              }))
            }
            className="text-[12px] text-gold hover:underline"
          >
            + Add TP leg
          </button>
        </div>

        {draft.partial_tp_legs.length === 0 ? (
          <p className="m-0 text-[12px] text-text-3">No partial take-profit legs configured.</p>
        ) : (
          <div className="space-y-2">
            {draft.partial_tp_legs.map((leg, idx) => (
              <div
                key={idx}
                className="grid grid-cols-2 sm:grid-cols-6 gap-2 items-center text-[12px]"
              >
                <input
                  type="text"
                  value={leg.label}
                  onChange={(e) => updateLeg(idx, { label: e.target.value })}
                  placeholder="Label"
                  className="px-2 py-1 bg-bg border border-border rounded text-text font-mono"
                />
                <input
                  type="number"
                  step={0.1}
                  value={leg.target_atr_mult ?? ""}
                  onChange={(e) =>
                    updateLeg(idx, {
                      target_atr_mult: e.target.value === "" ? null : Number(e.target.value),
                    })
                  }
                  placeholder="ATR ×"
                  className="px-2 py-1 bg-bg border border-border rounded text-text font-mono"
                />
                <input
                  type="number"
                  step={0.1}
                  value={leg.target_pct ?? ""}
                  onChange={(e) =>
                    updateLeg(idx, {
                      target_pct: e.target.value === "" ? null : Number(e.target.value),
                    })
                  }
                  placeholder="Target %"
                  className="px-2 py-1 bg-bg border border-border rounded text-text font-mono"
                />
                <input
                  type="number"
                  step={0.05}
                  min={0.05}
                  max={1}
                  value={leg.close_fraction}
                  onChange={(e) =>
                    updateLeg(idx, { close_fraction: Number(e.target.value) || 0.5 })
                  }
                  placeholder="Fraction"
                  className="px-2 py-1 bg-bg border border-border rounded text-text font-mono"
                />
                <label className="inline-flex items-center gap-1 text-[11px] text-text-2 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={leg.move_sl_to_breakeven}
                    onChange={(e) =>
                      updateLeg(idx, { move_sl_to_breakeven: e.target.checked })
                    }
                    className="h-3.5 w-3.5 accent-gold"
                  />
                  Move SL→BE
                </label>
                <button
                  type="button"
                  onClick={() =>
                    setDraft((p) => ({
                      ...p,
                      partial_tp_legs: p.partial_tp_legs.filter((_, i) => i !== idx),
                    }))
                  }
                  className="text-[11px] text-danger hover:underline text-right"
                >
                  Remove
                </button>
              </div>
            ))}
          </div>
        )}
      </div>

      {saveMut.isError ? (
        <p role="alert" className="m-0 mb-2 text-[12px] text-danger font-mono">
          {saveMut.error instanceof ApiError ? saveMut.error.message : String(saveMut.error)}
        </p>
      ) : null}
      {savedFlash ? <p className="m-0 mb-2 text-[12px] text-success">{savedFlash}</p> : null}

      <div className="flex items-center gap-2">
        <button
          type="button"
          onClick={() => saveMut.mutate()}
          disabled={saveMut.isPending}
          className="px-3 py-1.5 rounded text-[13px] font-medium border border-gold text-gold hover:bg-gold/10 disabled:opacity-50"
        >
          {saveMut.isPending ? "Saving…" : "Save exit policy"}
        </button>
        {strategy.exit_policy ? (
          <button
            type="button"
            onClick={() => clearMut.mutate()}
            disabled={clearMut.isPending}
            className="px-3 py-1.5 rounded text-[12px] text-text-2 hover:text-danger"
          >
            Clear
          </button>
        ) : null}
      </div>
    </Card>
  );
}
