import { Link } from "react-router-dom";
import { useQuery } from "@tanstack/react-query";
import {
  getRegimeRouter,
  regimeRouterKeys,
} from "@/api/regime-router";
import type { Strategy } from "@/api/strategies";
import { Pill } from "@/components/primitives/Pill";

type StageNode = {
  key: string;
  step: string;
  title: string;
  subtitle: string;
  active: boolean;
  tone: "emerald" | "cyan" | "violet" | "amber" | "muted";
  targetId: string;
};

const TONE_CLASSES: Record<StageNode["tone"], string> = {
  emerald:
    "border-gold/50 bg-gold/[0.08] text-text shadow-[0_0_16px_rgba(0,230,118,0.12)]",
  cyan: "border-info/45 bg-info/[0.08] text-text shadow-[0_0_16px_rgba(95,168,255,0.10)]",
  violet:
    "border-[#a78bfa]/45 bg-[#a78bfa]/[0.08] text-text shadow-[0_0_16px_rgba(167,139,250,0.10)]",
  amber: "border-warn/45 bg-warn/[0.08] text-text",
  muted: "border-border-soft bg-surface-elev/60 text-text-2",
};

export function StrategyPipelineStrip({ strategy }: { strategy: Strategy }) {
  const id = strategy.manifest.id;
  const routerQ = useQuery({
    queryKey: regimeRouterKeys.all,
    queryFn: getRegimeRouter,
    staleTime: 60_000,
    retry: false,
  });

  const boundRegimes = (routerQ.data?.config.routes ?? [])
    .filter((r) => r.strategy_id === id && r.enabled)
    .map((r) => r.regime);

  const isMechanistic = strategy.decision_mode === "mechanistic";
  const vetoBackend = strategy.mechanistic_config?.veto_backend ?? null;
  const hasOnnxVeto =
    vetoBackend?.kind === "onnx_meta_model" && vetoBackend.enabled;
  const hasLlmVeto =
    (vetoBackend?.kind === "llm_slot" && vetoBackend.enabled) ||
    Boolean(strategy.mechanistic_config?.veto_slot?.enabled);
  const execEnabled = Boolean(strategy.execution_policy?.enabled);
  const exitEnabled = Boolean(strategy.exit_policy?.enabled);

  const rawStages: StageNode[] = [
    ...(boundRegimes.length > 0
      ? [
          {
            key: "regime",
            step: "01",
            title: "Regime Binding",
            subtitle: boundRegimes.join(" · "),
            active: true,
            tone: "violet" as const,
            targetId: "strategy-manifest",
          },
        ]
      : []),
    {
      key: "stage_a",
      step: "01",
      title: "Entry Signal",
      subtitle: isMechanistic
        ? `${strategy.mechanistic_config?.entry_rules.length ?? 0} mechanistic rules`
        : strategy.filter
          ? "Filter-gated agent"
          : "Every-bar agent",
      active: true,
      tone: isMechanistic ? "emerald" : "cyan",
      targetId: isMechanistic ? "strategy-mechanistic" : "strategy-filter",
    },
    ...(hasOnnxVeto || hasLlmVeto
      ? [
          {
            key: "stage_b",
            step: "02",
            title: "Veto Gate",
            subtitle: hasOnnxVeto ? "ONNX meta (<1ms)" : "LLM veto",
            active: true,
            tone: hasOnnxVeto ? ("emerald" as const) : ("amber" as const),
            targetId: isMechanistic ? "strategy-mechanistic" : "strategy-agents",
          },
        ]
      : []),
    {
      key: "exec",
      step: "03",
      title: "Execution Policy",
      subtitle: execEnabled
        ? `${strategy.execution_policy?.mode ?? "auto"}${strategy.execution_policy?.post_only ? " · post-only" : ""}`
        : "Default taker market",
      active: execEnabled,
      tone: execEnabled ? "cyan" : "muted",
      targetId: "strategy-execution-policy",
    },
    {
      key: "exit",
      step: "04",
      title: "Exit Policy",
      subtitle: exitEnabled
        ? `${strategy.exit_policy?.partial_tp_legs.length ?? 0} TP legs${strategy.exit_policy?.atr_trailing_stop?.enabled ? " + ATR trail" : ""}`
        : "Strategy-inline exits",
      active: exitEnabled,
      tone: exitEnabled ? "emerald" : "muted",
      targetId: "strategy-exit-policy",
    },
  ];
  const stages: StageNode[] = rawStages.map((stage, i) => ({
    ...stage,
    step: String(i + 1).padStart(2, "0"),
  }));

  function scrollTo(targetId: string) {
    const el = document.getElementById(targetId);
    el?.scrollIntoView({ behavior: "smooth", block: "start" });
  }

  return (
    <div
      data-testid="strategy-pipeline-strip"
      className="rounded-card border border-border bg-surface-card p-4 space-y-3"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-mono text-[10.5px] uppercase tracking-[0.14em] text-text-3">
            Execution Pipeline
          </span>
          {boundRegimes.length > 0 ? (
            <Link
              to="/regime-router"
              className="inline-flex items-center gap-1 hover:opacity-80"
            >
              <Pill tone="info">
                Regime: {boundRegimes.join(", ")}
              </Pill>
            </Link>
          ) : null}
        </div>

        <Link
          to={`/optimizer?strategy=${encodeURIComponent(id)}`}
          className="inline-flex items-center gap-1.5 rounded border border-gold/40 bg-gold/[0.08] px-2.5 py-1 text-[11.5px] font-medium text-gold hover:bg-gold/[0.15] transition-colors"
        >
          Optimize this strategy →
        </Link>
      </div>

      <div
        className={`grid grid-cols-1 sm:grid-cols-2 ${
          stages.length >= 5
            ? "lg:grid-cols-5"
            : stages.length === 4
              ? "lg:grid-cols-4"
              : "lg:grid-cols-3"
        } gap-2`}
      >
        {stages.map((stage, idx) => (
          <button
            key={stage.key}
            type="button"
            onClick={() => scrollTo(stage.targetId)}
            className={`group relative text-left rounded border px-3 py-2 transition-all hover:brightness-110 ${TONE_CLASSES[stage.tone]}`}
          >
            <div className="flex items-center justify-between gap-2">
              <span className="font-mono text-[10px] tracking-[0.12em] text-text-3">
                STAGE {stage.step}
              </span>
              <span
                className={`h-1.5 w-1.5 rounded-full ${
                  stage.active ? "bg-gold" : "bg-text-3/40"
                }`}
              />
            </div>
            <div className="mt-1 text-[12.5px] font-medium text-text truncate">
              {stage.title}
            </div>
            <div className="mt-0.5 font-mono text-[11px] text-text-2 truncate">
              {stage.subtitle}
            </div>
            {idx < stages.length - 1 ? (
              <span
                aria-hidden="true"
                className="hidden lg:block absolute -right-2 top-1/2 -translate-y-1/2 z-10 text-[11px] text-text-3 font-mono bg-surface-card px-0.5"
              >
                ›
              </span>
            ) : null}
          </button>
        ))}
      </div>
    </div>
  );
}
