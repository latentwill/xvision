import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Card } from "@/components/primitives/Card";
import { Pill } from "@/components/primitives/Pill";
import { ApiError } from "@/api/client";
import { featureKeys, getFeatureFlags } from "@/api/features";
import {
  clearExecutionPolicy,
  setExecutionPolicy,
  strategyKeys,
  type ExecutionPolicyConfig,
  type ExecutionPolicyMode,
  type OrderUrgency,
  type Strategy,
} from "@/api/strategies";

const DEFAULT_EXECUTION_POLICY: ExecutionPolicyConfig = {
  enabled: true,
  mode: "auto",
  max_spread_bps_for_taker: 6.0,
  min_spread_bps_for_maker: 3.0,
  maker_price_offset_bps: 1.5,
  maker_timeout_secs: 15,
  fallback_to_taker: true,
  post_only: true,
  entry_urgency: "normal",
  tp_urgency: "low",
  sl_urgency: "high",
};

export function ExecutionPolicyCard({ strategy }: { strategy: Strategy }) {
  const qc = useQueryClient();
  const id = strategy.manifest.id;
  const featuresQ = useQuery({
    queryKey: featureKeys.all,
    queryFn: getFeatureFlags,
  });

  const [draft, setDraft] = useState<ExecutionPolicyConfig>(
    () => strategy.execution_policy ?? DEFAULT_EXECUTION_POLICY,
  );
  const [savedFlash, setSavedFlash] = useState<string | null>(null);

  useEffect(() => {
    setDraft(strategy.execution_policy ?? DEFAULT_EXECUTION_POLICY);
  }, [strategy.execution_policy]);

  const saveMut = useMutation({
    mutationFn: () => setExecutionPolicy(id, draft),
    onSuccess: (updated) => {
      qc.setQueryData(strategyKeys.detail(id), updated);
      setSavedFlash("Execution policy saved.");
      window.setTimeout(() => setSavedFlash(null), 1800);
    },
  });

  const clearMut = useMutation({
    mutationFn: () => clearExecutionPolicy(id),
    onSuccess: (updated) => {
      qc.setQueryData(strategyKeys.detail(id), updated);
      setSavedFlash("Execution policy cleared.");
      window.setTimeout(() => setSavedFlash(null), 1800);
    },
  });

  const featureDisabled = featuresQ.data && !featuresQ.data.flags.execution_policy;

  return (
    <Card id="strategy-execution-policy" className="p-5">
      <div className="flex items-start justify-between gap-4 mb-3">
        <div>
          <div className="flex items-center gap-2 flex-wrap">
            <h3 className="m-0 font-sans font-medium text-[18px] text-text">
              Execution Policy (Maker vs. Taker)
            </h3>
            <Pill tone={strategy.execution_policy?.enabled ? "info" : "default"}>
              {strategy.execution_policy?.enabled ? draft.mode : "default taker"}
            </Pill>
            {featureDisabled ? (
              <Pill tone="warn">feature flag disabled</Pill>
            ) : null}
          </div>
          <p className="m-0 mt-1 text-[12px] text-text-3">
            Selects passive maker limit orders (Aster GTX / Orderly POST_ONLY) vs. taker market fills
            based on spread (bps) and order urgency to cut perp fee drag.
          </p>
        </div>
        <label className="inline-flex items-center gap-2 text-[12px] text-text-2 cursor-pointer shrink-0">
          <input
            type="checkbox"
            checked={draft.enabled}
            onChange={(e) => setDraft((p) => ({ ...p, enabled: e.target.checked }))}
            className="h-4 w-4 accent-gold"
          />
          Enable execution policy
        </label>
      </div>

      <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 mb-3 text-[12px]">
        <div>
          <label className="block text-[11px] text-text-3 mb-1">Routing mode</label>
          <select
            aria-label="Execution routing mode"
            value={draft.mode}
            onChange={(e) =>
              setDraft((p) => ({ ...p, mode: e.target.value as ExecutionPolicyMode }))
            }
            className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text"
          >
            <option value="auto">Auto (spread + urgency)</option>
            <option value="maker_preferred">Maker preferred</option>
            <option value="maker_only">Maker only (post-only)</option>
            <option value="taker_always">Taker always (market)</option>
          </select>
        </div>

        <div>
          <label className="block text-[11px] text-text-3 mb-1">
            Min spread for maker (bps)
          </label>
          <input
            type="number"
            step={0.5}
            min={0}
            value={draft.min_spread_bps_for_maker}
            onChange={(e) =>
              setDraft((p) => ({
                ...p,
                min_spread_bps_for_maker: Number(e.target.value) || 0,
              }))
            }
            className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text font-mono"
          />
        </div>

        <div>
          <label className="block text-[11px] text-text-3 mb-1">
            Max spread for taker (bps)
          </label>
          <input
            type="number"
            step={0.5}
            min={0}
            value={draft.max_spread_bps_for_taker}
            onChange={(e) =>
              setDraft((p) => ({
                ...p,
                max_spread_bps_for_taker: Number(e.target.value) || 0,
              }))
            }
            className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text font-mono"
          />
        </div>

        <div>
          <label className="block text-[11px] text-text-3 mb-1">
            Maker passive offset (bps)
          </label>
          <input
            type="number"
            step={0.25}
            min={0}
            value={draft.maker_price_offset_bps}
            onChange={(e) =>
              setDraft((p) => ({
                ...p,
                maker_price_offset_bps: Number(e.target.value) || 0,
              }))
            }
            className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text font-mono"
          />
        </div>

        <div>
          <label className="block text-[11px] text-text-3 mb-1">
            Maker timeout (secs)
          </label>
          <input
            type="number"
            min={1}
            value={draft.maker_timeout_secs}
            onChange={(e) =>
              setDraft((p) => ({
                ...p,
                maker_timeout_secs: Math.max(1, Number(e.target.value) || 15),
              }))
            }
            className="w-full px-2.5 py-1.5 bg-surface-elev border border-border rounded text-text font-mono"
          />
        </div>

        <div className="flex items-center gap-4 pt-4">
          <label className="inline-flex items-center gap-1.5 text-[12px] text-text-2 cursor-pointer">
            <input
              type="checkbox"
              checked={draft.post_only}
              onChange={(e) => setDraft((p) => ({ ...p, post_only: e.target.checked }))}
              className="h-4 w-4 accent-gold"
            />
            Post-only (GTX)
          </label>
          <label className="inline-flex items-center gap-1.5 text-[12px] text-text-2 cursor-pointer">
            <input
              type="checkbox"
              checked={draft.fallback_to_taker}
              onChange={(e) =>
                setDraft((p) => ({ ...p, fallback_to_taker: e.target.checked }))
              }
              className="h-4 w-4 accent-gold"
            />
            Fallback taker
          </label>
        </div>
      </div>

      <div className="grid grid-cols-3 gap-3 mb-4 text-[12px]">
        {(
          [
            ["entry_urgency", "Entry urgency"],
            ["tp_urgency", "TP exit urgency"],
            ["sl_urgency", "SL exit urgency"],
          ] as const
        ).map(([field, label]) => (
          <div key={field}>
            <label className="block text-[11px] text-text-3 mb-1">{label}</label>
            <select
              value={draft[field]}
              onChange={(e) =>
                setDraft((p) => ({ ...p, [field]: e.target.value as OrderUrgency }))
              }
              className="w-full px-2 py-1 bg-surface-elev border border-border rounded text-text"
            >
              <option value="low">Low</option>
              <option value="normal">Normal</option>
              <option value="high">High</option>
              <option value="emergency">Emergency</option>
            </select>
          </div>
        ))}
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
          {saveMut.isPending ? "Saving…" : "Save execution policy"}
        </button>
        {strategy.execution_policy ? (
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
