import { useEffect, useState } from "react";
import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Card } from "@/components/primitives/Card";
import { Pill } from "@/components/primitives/Pill";
import { ApiError } from "@/api/client";
import { regimeRouterKeys } from "@/api/regime-router";
import {
  featureKeys,
  getFeatureFlags,
  updateFeatureFlags,
  type FeatureFlags,
  type FeatureFlagsSnapshot,
} from "@/api/features";

function errText(err: unknown): string {
  if (err instanceof ApiError) return err.message;
  if (err instanceof Error) return err.message;
  return String(err);
}

const FLAG_META: Array<{
  key: keyof FeatureFlags;
  title: string;
  envVar: string;
  description: string;
  linkTo: string;
  linkLabel: string;
}> = [
  {
    key: "regime_router",
    title: "5-Component Regime Router (Portfolio Layer)",
    envVar: "XVN_FEATURE_REGIME_ROUTER",
    description:
      "Deterministic Regime Classifier (trend / chop / crash / expansion using ADX, realized vol percentiles, and HTF slope) routing capital across specialized Stage-A/B strategies.",
    linkTo: "/regime-router",
    linkLabel: "Open Regime Router →",
  },
  {
    key: "decoupled_exit_engine",
    title: "Decoupled Exit Engine",
    envVar: "XVN_FEATURE_DECOUPLED_EXIT_ENGINE",
    description:
      "Separates Entry from dedicated ATR-scaled trailing stops, volatility-adjusted time exits, and multi-leg partial take-profits configured on each strategy.",
    linkTo: "/strategies",
    linkLabel: "Configure on Strategies →",
  },
  {
    key: "execution_policy",
    title: "Execution Policy Layer (Maker vs. Taker)",
    envVar: "XVN_FEATURE_EXECUTION_POLICY",
    description:
      "Routes orders between passive post-only maker limits (Aster GTX / Orderly POST_ONLY) and taker market fills based on spread and urgency to cut perp fee drag.",
    linkTo: "/strategies",
    linkLabel: "Configure on Strategies →",
  },
];

export function SettingsFeaturesRoute() {
  const qc = useQueryClient();
  const q = useQuery({
    queryKey: featureKeys.all,
    queryFn: getFeatureFlags,
  });

  const [draft, setDraft] = useState<FeatureFlags>({
    regime_router: true,
    decoupled_exit_engine: true,
    execution_policy: true,
  });
  const [savedNote, setSavedNote] = useState<string | null>(null);

  useEffect(() => {
    if (q.data) {
      setDraft(q.data.configured);
    }
  }, [q.data]);

  const saveMutation = useMutation({
    mutationFn: () => updateFeatureFlags(draft),
    onSuccess: (snap: FeatureFlagsSnapshot) => {
      qc.setQueryData(featureKeys.all, snap);
      qc.invalidateQueries({ queryKey: regimeRouterKeys.all });
      setDraft(snap.configured);
      setSavedNote("Feature flags saved.");
      window.setTimeout(() => setSavedNote(null), 2000);
    },
  });

  if (q.isLoading) {
    return (
      <Card className="p-5">
        <p className="text-[13px] text-text-2">Loading feature flags…</p>
      </Card>
    );
  }

  if (q.isError || !q.data) {
    return (
      <Card className="p-5">
        <p role="alert" className="text-[13px] text-danger">
          Failed to load feature flags: {errText(q.error)}
        </p>
      </Card>
    );
  }

  const snap = q.data;
  const dirty =
    draft.regime_router !== snap.configured.regime_router ||
    draft.decoupled_exit_engine !== snap.configured.decoupled_exit_engine ||
    draft.execution_policy !== snap.configured.execution_policy;

  return (
    <div className="space-y-4">
      <Card className="p-5">
        <div className="flex items-start justify-between gap-4 mb-4">
          <div>
            <h2 className="m-0 font-sans font-medium text-[20px] tracking-tight text-text">
              Runtime Feature Flags
            </h2>
            <p className="m-0 mt-1 text-[12px] text-text-3">
              Persisted in <code className="font-mono text-text-2">[features]</code> in{" "}
              <code className="font-mono text-text-2">default.toml</code> and overridable via{" "}
              <code className="font-mono text-text-2">XVN_FEATURE_*</code> environment variables or{" "}
              <code className="font-mono text-text-2">xvn features set</code>.
            </p>
          </div>
          <button
            type="button"
            onClick={() => saveMutation.mutate()}
            disabled={!dirty || saveMutation.isPending}
            className="shrink-0 px-3 py-1.5 rounded text-[13px] font-medium border border-gold text-gold hover:bg-gold/10 disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {saveMutation.isPending ? "Saving…" : "Save flags"}
          </button>
        </div>

        {savedNote ? (
          <p className="m-0 mb-3 text-[12px] text-success">{savedNote}</p>
        ) : null}
        {saveMutation.isError ? (
          <p role="alert" className="m-0 mb-3 text-[12px] text-danger font-mono">
            {errText(saveMutation.error)}
          </p>
        ) : null}

        <div className="space-y-3">
          {FLAG_META.map((item) => {
            const effective = snap.flags[item.key];
            const isOverridden = snap.env_overrides[item.key];
            const checked = draft[item.key];
            return (
              <div
                key={item.key}
                className="flex items-start justify-between gap-4 p-3.5 rounded border border-border-soft bg-surface-elev"
              >
                <div className="space-y-1">
                  <div className="flex items-center gap-2 flex-wrap">
                    <span className="text-[14px] font-medium text-text">
                      {item.title}
                    </span>
                    <Pill tone={effective ? "info" : "warn"}>
                      {effective ? "enabled" : "disabled"}
                    </Pill>
                    {isOverridden ? (
                      <Pill tone="gold">env override: {item.envVar}</Pill>
                    ) : null}
                  </div>
                  <p className="m-0 text-[12px] text-text-3 leading-snug">
                    {item.description}
                  </p>
                  <div className="flex flex-wrap items-center gap-3 text-[11px] font-mono text-text-3">
                    <span>
                      key: features.{item.key} · env: {item.envVar}
                    </span>
                    <Link to={item.linkTo} className="text-info hover:underline">
                      {item.linkLabel}
                    </Link>
                  </div>
                  {isOverridden ? (
                    <div className="text-[11px] text-warn">
                      Overridden at runtime by <code className="font-mono">{item.envVar}</code>. Unset the environment variable to control this flag from the dashboard.
                    </div>
                  ) : null}
                </div>

                <label
                  className={[
                    "inline-flex items-center gap-2 shrink-0 select-none pt-0.5",
                    isOverridden ? "cursor-not-allowed opacity-60" : "cursor-pointer",
                  ].join(" ")}
                >
                  <input
                    type="checkbox"
                    aria-label={item.title}
                    checked={isOverridden ? effective : checked}
                    disabled={isOverridden}
                    onChange={(e) =>
                      setDraft((prev) => ({
                        ...prev,
                        [item.key]: e.target.checked,
                      }))
                    }
                    className="h-4 w-4 accent-gold"
                  />
                  <span className="text-[12px] text-text-2">
                    {(isOverridden ? effective : checked) ? "On" : "Off"}
                  </span>
                </label>
              </div>
            );
          })}
        </div>
      </Card>
    </div>
  );
}
