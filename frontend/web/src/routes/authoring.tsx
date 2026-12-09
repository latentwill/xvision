import { useEffect, useMemo, useState } from "react";
import { Link, Navigate, useNavigate, useParams, useSearchParams } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Topbar } from "@/components/shell/Topbar";
import { Card } from "@/components/primitives/Card";
import { Icon } from "@/components/primitives/Icon";
import { SignalSearchableSelectMenu, SignalSelectMenu } from "@/components/primitives/SignalMenu";
import { ApiError } from "@/api/client";
import { toVenuePair } from "@/lib/assets";
import { useAlpacaAssets } from "@/api/assets";
import {
  addStrategyAgent,
  cloneStrategy,
  deleteStrategy,
  getStrategy,
  getStrategyMarketplace,
  getStrategyRequirements,
  patchStrategyMetadata,
  renameStrategyAgentRole,
  removeStrategyAgent,
  setMechanisticConfig,
  setRiskConfig,
  setStrategyPipeline,
  strategyKeys,
  useSetAgentCheckpoint,
  validateDraft,
  type AgentRef,
  type ClosePolicy,
  type EntryDirection,
  type EntryRule,
  type PipelineDef,
  type MarketplaceProvenance,
  type PipelineKind,
  type RiskConfig,
  type Strategy,
  type StrategyRequirements,
  type VetoBackend,
} from "@/api/strategies";
import { createAgent, listAgents, type Agent } from "@/api/agents";
// `FiringSection` is still exported from `@/components/strategy` for the
// deferred per-agent filter composer; re-add it to this import when
// un-deferring (see authoring.tsx FilterCard wiring below).
import { FilterCard, RouteBuilderCard, StrategyRequirementChip } from "@/components/strategy";
import { ExitPolicyCard } from "@/components/strategy/ExitPolicyCard";
import { ExecutionPolicyCard } from "@/components/strategy/ExecutionPolicyCard";
import { SizingCurvePreview } from "@/components/strategy/SizingCurvePreview";
import { StrategyPipelineStrip } from "@/components/strategy/StrategyPipelineStrip";
import {
  getDecisionModels,
  getProfile,
  listProviders,
  settingsKeys,
  type OnnxMetaModelInfo,
} from "@/api/settings";
import { getStrategyChart, strategyChartKeys } from "@/api/chart";
import { StrategyHistoryChartV2 } from "@/components/chart/v2/surfaces/StrategyHistoryChartV2";
import { ModelPicker } from "@/components/ModelPicker";
import { TimeframeSelect } from "@/components/TimeframeSelect";
import type { ProviderRow } from "@/api/types.gen";
import { safeStorageGet, safeStorageSet } from "@/lib/storage";
import { NanochatSlotCard } from "@/features/autooptimizer/ui/NanochatSlotCard";

const AGENT_COLLAPSE_KEY_PREFIX = "xvn:authoring:agent-collapsed";

function agentCollapseKey(strategyId: string, role: string): string {
  return `${AGENT_COLLAPSE_KEY_PREFIX}:${strategyId}:${role}`;
}

export function AuthoringRoute() {
  const params = useParams<{ id?: string }>();

  if (!params.id) {
    return <Navigate to="/strategies" replace />;
  }

  return <InspectorPage id={params.id} />;
}

function InspectorPage({ id }: { id: string }) {
  const [searchParams, setSearchParams] = useSearchParams();
  const showRawJson = searchParams.get("tab") === "json";
  const strategyQ = useQuery({
    queryKey: strategyKeys.detail(id),
    queryFn: () => getStrategy(id),
  });
  // #12 / QA #8: marketplace provenance lives in a backend sidecar (not on the
  // Strategy artifact), so it's fetched separately. `null` for non-marketplace
  // strategies → no strip.
  const marketplaceQ = useQuery({
    queryKey: strategyKeys.marketplace(id),
    queryFn: () => getStrategyMarketplace(id),
  });

  function setTabJson(next: boolean) {
    setSearchParams(
      (prev) => {
        const nextParams = new URLSearchParams(prev);
        if (next) nextParams.set("tab", "json");
        else nextParams.delete("tab");
        return nextParams;
      },
      { replace: true },
    );
  }

  return (
    <>
      <Topbar
        title={strategyQ.data?.manifest.display_name || "Strategy"}
        back={{ to: "/strategies", label: "Back to strategies" }}
        sub={
          strategyQ.data ? (
            <>
              <span>Strategy inspector</span>
              <span className="mx-1.5 text-text-3">·</span>
              <span>Strategy ID:</span>
              <span className="ml-1 break-all font-mono text-[12px] text-text-3">
                {id}
              </span>
            </>
          ) : (
            <span className="break-all font-mono text-[12px] text-text-3">
              {id}
            </span>
          )
        }
      />

      <div className="mb-3 flex flex-wrap items-center justify-between gap-3">
        <div
          role="tablist"
          aria-label="Strategy inspector view"
          className="inline-flex rounded border border-border overflow-hidden"
        >
          <button
            type="button"
            role="tab"
            aria-selected={!showRawJson}
            onClick={() => setTabJson(false)}
            className={[
              "px-3 py-1 text-[12px] font-medium transition-colors",
              !showRawJson
                ? "bg-surface-elev text-text"
                : "text-text-3 hover:text-text-2",
            ].join(" ")}
          >
            Inspector
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={showRawJson}
            onClick={() => setTabJson(true)}
            className={[
              "px-3 py-1 text-[12px] font-medium transition-colors",
              showRawJson
                ? "bg-surface-elev text-text"
                : "text-text-3 hover:text-text-2",
            ].join(" ")}
          >
            Raw JSON
          </button>
        </div>
        <InspectorActions strategyId={id} strategy={strategyQ.data ?? null} />
      </div>

      {marketplaceQ.data ? (
        <MarketplaceProvenanceStrip provenance={marketplaceQ.data} />
      ) : null}

      <div className="space-y-5">
        <div className="space-y-5">
          {strategyQ.isPending ? (
            <Card>
              <LoadingSkeleton />
            </Card>
          ) : strategyQ.isError ? (
            <Card>
              <ErrorState
                err={strategyQ.error}
                onRetry={() => strategyQ.refetch()}
              />
            </Card>
          ) : strategyQ.data ? (
            showRawJson ? (
              <Card>
                <SectionHeader
                  label="Raw Strategy JSON"
                  hint="Exact persisted strategy document returned by GET /api/strategy/:id."
                />
                <pre className="m-0 px-5 py-4 text-[11.5px] font-mono text-text-2 overflow-x-auto xvn-scroll whitespace-pre-wrap break-all">
                  {JSON.stringify(strategyQ.data, null, 2)}
                </pre>
              </Card>
            ) : (
              <>
                <StrategyQuickPerformanceCard strategyId={id} />
                <StrategyEditor strategy={strategyQ.data} />
              </>
            )
          ) : null}
        </div>
      </div>
    </>
  );
}

function StrategyQuickPerformanceCard({ strategyId }: { strategyId: string }) {
  const chart = useQuery({
    queryKey: strategyChartKeys.strategy(strategyId),
    queryFn: () => getStrategyChart(strategyId),
  });
  const chartPayload = chart.data
    ? {
        strategy_id: chart.data.strategy_id ?? strategyId,
        scenarios: chart.data.scenarios ?? [],
        run_series: Array.isArray(chart.data.run_series) ? chart.data.run_series : [],
      }
    : null;
  const summary = chartPayload
    ? summarizeStrategyRuns(chartPayload.run_series)
    : null;

  return (
    <Card>
      <SectionHeader
        label="Quick performance"
        hint="Completed eval history for this strategy, before setup details."
      />
      <div className="px-5 pt-4 pb-5">
        {chart.isPending && (
          <div className="text-text-3 text-[13px] py-4">Loading history…</div>
        )}
        {chart.isError && (
          <div className="text-danger text-[13px] py-4">
            Could not load chart.
          </div>
        )}
        {chartPayload && summary && (
          <div className="space-y-4">
            <div className="grid grid-cols-2 lg:grid-cols-4 gap-2">
              <QuickMetric
                label="Completed evals"
                value={formatEvalCount(summary.evalCount)}
              />
              <QuickMetric label="Best PnL" value={fmtPnlUsd(summary.bestPnl)} />
              <QuickMetric label="Best Sharpe" value={fmtMetric(summary.bestSharpe)} />
              <QuickMetric
                label="Max drawdown"
                value={fmtSignedPct(summary.maxDrawdown)}
              />
            </div>
            <StrategyHistoryChartV2 payload={chartPayload} />
          </div>
        )}
      </div>
    </Card>
  );
}

function QuickMetric({ label, value }: { label: string; value: string }) {
  return (
    <div className="rounded border border-border-soft bg-surface-elev px-3 py-2">
      <div className="text-[11px] uppercase tracking-wide text-text-3">
        {label}
      </div>
      <div className="mt-1 font-mono text-[16px] text-text">{value}</div>
    </div>
  );
}

type StrategyRunSummary = {
  evalCount: number;
  bestPnl: number | null;
  bestSharpe: number | null;
  maxDrawdown: number | null;
};

function summarizeStrategyRuns(
  runs: Array<{
    final_pnl_usd?: number | null;
    sharpe?: number | null;
    max_drawdown_pct?: number | null;
  }>,
): StrategyRunSummary {
  return {
    evalCount: runs.length,
    bestPnl: maxFinite(runs.map((run) => run.final_pnl_usd)),
    bestSharpe: maxFinite(runs.map((run) => run.sharpe)),
    maxDrawdown: minFinite(runs.map((run) => run.max_drawdown_pct)),
  };
}

function maxFinite(values: Array<number | null | undefined>): number | null {
  const finite = values.filter((value): value is number => Number.isFinite(value));
  return finite.length > 0 ? Math.max(...finite) : null;
}

function minFinite(values: Array<number | null | undefined>): number | null {
  const finite = values.filter((value): value is number => Number.isFinite(value));
  return finite.length > 0 ? Math.min(...finite) : null;
}

function formatEvalCount(count: number): string {
  return `${count} ${count === 1 ? "eval" : "evals"}`;
}

function fmtMetric(value: number | null): string {
  return value === null ? "—" : value.toFixed(2);
}

function fmtPnlUsd(value: number | null): string {
  if (value === null) return "—";
  const abs = `$${Math.abs(value).toLocaleString("en-US", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  })}`;
  if (value > 0) return `+${abs}`;
  if (value < 0) return `−${abs}`;
  return abs;
}

function fmtSignedPct(value: number | null): string {
  if (value === null) return "—";
  const abs = `${Math.abs(value).toFixed(2)}%`;
  if (value > 0) return `+${abs}`;
  if (value < 0) return `−${abs}`;
  return abs;
}

function StrategyEditor({ strategy }: { strategy: Strategy }) {
  const isMechanistic = strategy.decision_mode === "mechanistic";
  return (
    <>
      <StrategyPipelineStrip strategy={strategy} />
      <ManifestCard strategy={strategy} />
      <RequirementsCard strategyId={strategy.manifest.id} />
      <FilterCard strategy={strategy} />
      {isMechanistic ? (
        <MechanisticConfigCard strategy={strategy} />
      ) : (
        <AgentsCard strategy={strategy} />
      )}
      <RiskCard strategy={strategy} />
      <ExitPolicyCard strategy={strategy} />
      <ExecutionPolicyCard strategy={strategy} />
      <ValidationCard strategy={strategy} />
    </>
  );
}

// QA #4 + Q1: a purchased strategy may reference models/skills the buyer
// hasn't configured locally. This full-width inline card (no right sidebar —
// chat-rail rule) lists each requirement as satisfied (✓) or missing (⚠) with
// a Configure CTA. Missing MODEL requirements gate the eval/go-live action in
// `InspectorActions`; skills warn and tools are informational.
function configureTargetFor(kind: string): string {
  // Models live under Settings → Providers; everything else (skills, tools)
  // routes to the Settings root.
  return kind === "model" ? "/settings/providers" : "/settings";
}

function RequirementsCard({ strategyId }: { strategyId: string }) {
  const requirementsQ = useQuery({
    queryKey: strategyKeys.requirements(strategyId),
    queryFn: () => getStrategyRequirements(strategyId),
    staleTime: 30_000,
  });

  if (requirementsQ.isPending) {
    return (
      <Card>
        <SectionHeader
          label="Requirements"
          hint="Checking the models and skills this strategy needs on your machine..."
        />
        <div className="px-5 pt-4 pb-5 text-[13px] text-text-3">Loading…</div>
      </Card>
    );
  }
  if (requirementsQ.isError) {
    return (
      <Card>
        <SectionHeader
          label="Requirements"
          hint="Could not load this strategy's requirements."
        />
        <div className="px-5 pt-4 pb-5 text-[13px] text-danger">
          {errorMessage(requirementsQ.error)}
        </div>
      </Card>
    );
  }

  const data = requirementsQ.data;
  const requirements = data.requirements ?? [];
  if (requirements.length === 0) {
    return (
      <Card>
        <SectionHeader
          label="Requirements"
          hint="This strategy declares no model, skill, or tool requirements."
        />
      </Card>
    );
  }

  const missing = requirements.filter((r) => !r.satisfied);
  const hint = data.all_models_satisfied
    ? "All required models are configured on this machine."
    : "Some required models are not configured — configure them before running eval.";

  return (
    <Card>
      <SectionHeader label="Requirements" hint={hint} />
      <div className="px-5 pt-4 pb-5 space-y-3">
        <div className="flex flex-wrap items-center gap-2">
          {requirements.map((requirement) => (
            <StrategyRequirementChip
              key={`${requirement.kind}:${requirement.name}`}
              requirement={requirement}
            />
          ))}
        </div>
        {missing.length > 0 ? (
          <ul className="space-y-1.5">
            {missing.map((requirement) => (
              <li
                key={`missing:${requirement.kind}:${requirement.name}`}
                className="flex flex-wrap items-center gap-2 text-[12px] text-text-2"
              >
                <span className="font-mono text-text">{requirement.name}</span>
                {requirement.hint ? (
                  <span className="text-text-3">— {requirement.hint}</span>
                ) : null}
                <Link
                  to={configureTargetFor(requirement.kind)}
                  className="inline-flex items-center gap-1 rounded border border-border px-2 py-0.5 text-[12px] font-medium text-text hover:border-text-3"
                >
                  Configure
                </Link>
              </li>
            ))}
          </ul>
        ) : null}
      </div>
    </Card>
  );
}

// L2 of `docs/superpowers/specs/2026-05-22-agent-firing-filter-operator-surface.md`:
// the strategy editor surfaces the engine's soft warnings (today, the
// no-Filter warning) alongside errors so an operator sees the same
// signal whether they're using the CLI or the SPA. Renders nothing
// while validation is loading or when there are no
// errors/warnings to report.
function ValidationCard({ strategy }: { strategy: Strategy }) {
  const validation = useQuery({
    queryKey: strategyKeys.validate(strategy.manifest.id),
    queryFn: () => validateDraft(strategy.manifest.id),
    enabled: false,
    // The engine path is cheap (in-memory shape check + filesystem
    // load); a 30-second staleTime avoids refetching on every keystroke
    // while still picking up changes after an authoring mutation
    // invalidates the cache key.
    staleTime: 30_000,
  });

  if (!validation.isFetched) {
    return (
      <Card>
        <SectionHeader
          label="Eval readiness"
          hint="Run validation when you are ready to launch or check the strategy."
        />
        <div className="px-5 pt-4 pb-5">
          <button
            type="button"
            onClick={() => validation.refetch()}
            disabled={validation.isFetching}
            className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium border border-border text-text hover:border-text-3 disabled:opacity-50"
          >
            {validation.isFetching ? "Checking..." : "Check eval readiness"}
          </button>
        </div>
      </Card>
    );
  }
  if (validation.isPending) return null;
  if (validation.isError) {
    return (
      <Card>
        <SectionHeader label="Eval readiness" hint="Validation request failed." />
        <div className="px-5 pt-4 pb-5 text-[13px] text-danger">
          {errorMessage(validation.error)}
        </div>
      </Card>
    );
  }
  const { errors = [], warnings = [] } = validation.data ?? {};
  if (errors.length === 0 && warnings.length === 0) {
    return (
      <Card>
        <SectionHeader label="Eval readiness" hint="No blocking validation issues." />
        <div className="px-5 pt-4 pb-5">
          <button
            type="button"
            onClick={() => validation.refetch()}
            disabled={validation.isFetching}
            className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium border border-border text-text hover:border-text-3 disabled:opacity-50"
          >
            {validation.isFetching ? "Checking..." : "Recheck"}
          </button>
        </div>
      </Card>
    );
  }

  return (
    <Card>
      <SectionHeader
        label="Validation"
        hint={
          errors.length > 0
            ? "Resolve before launching an eval."
            : "Soft signals — the strategy is still saveable."
        }
      />
      <div className="px-5 pt-4 pb-5">
        <ul className="space-y-2">
          {errors.map((message, i) => (
            <ValidationItem key={`err-${i}`} severity="error" message={message} />
          ))}
          {warnings.map((message, i) => (
            <ValidationItem
              key={`warn-${i}`}
              severity="warning"
              message={message}
            />
          ))}
        </ul>
      </div>
    </Card>
  );
}

function ValidationItem({
  severity,
  message,
}: {
  severity: "error" | "warning";
  message: string;
}) {
  const tone =
    severity === "error"
      ? "bg-danger/10 text-danger border-danger/30"
      : "bg-warn/10 text-warn border-warn/30";
  const label = severity === "error" ? "Error" : "Warning";
  return (
    <li className="flex items-start gap-2.5 text-[13px]">
      <span
        className={`inline-flex items-center px-1.5 py-0.5 text-[10px] uppercase tracking-wide rounded-sm border mt-0.5 ${tone}`}
      >
        {label}
      </span>
      <div className="flex-1 text-text leading-relaxed">{message}</div>
    </li>
  );
}

function AgentsCard({ strategy }: { strategy: Strategy }) {
  const qc = useQueryClient();
  // Pass `scope=<strategy_id>` so agents scoped to this strategy
  // (the "Save as reusable agent" toggle = OFF flow) merge into the
  // picker alongside workspace-visible agents. Strategy-detail
  // endpoints are the documented home for the merged view per
  // `team/contracts/agent-firing-filter-strategy-composer.md`.
  const agentPool = useQuery({
    queryKey: ["agents", "pool", strategy.manifest.id],
    queryFn: () =>
      listAgents({
        include_archived: false,
        limit: 200,
        scope: strategy.manifest.id,
      }),
  });
  const providers = useQuery({
    queryKey: settingsKeys.providers(),
    queryFn: listProviders,
  });
  const [newAgentId, setNewAgentId] = useState("");
  const [newAgentName, setNewAgentName] = useState("");
  const [newAgentProvider, setNewAgentProvider] = useState<string | null>(null);
  const [newAgentModel, setNewAgentModel] = useState("");
  const [newAgentPrompt, setNewAgentPrompt] = useState("");
  const [renameRoleFrom, setRenameRoleFrom] = useState<string | null>(null);
  const [renameRoleTo, setRenameRoleTo] = useState("");

  // Nanochat slot state — keyed by AgentRef role so multi-slot strategies
  // each get independent checkpoint + veto selections. Hydrated from the
  // AgentRef.checkpoint / AgentRef.veto fields on the strategy (persisted
  // values from the server). onChange calls the mutation to persist immediately.
  const [nanochatCheckpoints, setNanochatCheckpoints] = useState<
    Record<string, string | null>
  >(() => {
    const init: Record<string, string | null> = {};
    for (const ref of strategy.agents ?? []) {
      if (ref.checkpoint) init[ref.role] = ref.checkpoint.model_id;
    }
    return init;
  });
  const [nanochatVetos, setNanochatVetos] = useState<Record<string, boolean>>(
    () => {
      const init: Record<string, boolean> = {};
      for (const ref of strategy.agents ?? []) {
        if (ref.checkpoint) init[ref.role] = ref.veto ?? true;
      }
      return init;
    },
  );
  const setCheckpointMut = useSetAgentCheckpoint(strategy.manifest.id);

  // ?attach_checkpoint=<model_id> — when present, the first filter-capable
  // AgentRef is the target slot. We read the param here (AgentsCard is the
  // section that owns slot rendering) so NanochatSlotCard can consume it.
  const [searchParams] = useSearchParams();
  const attachCheckpointParam = searchParams.get("attach_checkpoint");

  const attached = strategy.agents ?? [];
  const pipeline = strategy.pipeline ?? { kind: "single" as const, edges: [] };
  const agentById = useMemo(() => {
    return new Map(
      (agentPool.data ?? []).map((agent) => [agent.agent_id, agent]),
    );
  }, [agentPool.data]);
  const available = (agentPool.data ?? []).filter(
    (a) => !attached.some((r) => r.agent_id === a.agent_id),
  );
  const filterCandidates = (agentPool.data ?? []).filter(agentSupportsFilter);
  const graphEdges = pipeline.edges ?? [];

  function invalidateStrategy() {
    qc.invalidateQueries({ queryKey: strategyKeys.detail(strategy.manifest.id) });
    qc.invalidateQueries({
      queryKey: strategyKeys.validate(strategy.manifest.id),
    });
  }

  const addMut = useMutation({
    mutationFn: (payload: { agent_id: string; role: string }) =>
      addStrategyAgent(strategy.manifest.id, payload),
    onSuccess: () => {
      setNewAgentId("");
      invalidateStrategy();
    },
  });

  const createAttachMut = useMutation({
    mutationFn: async () => {
      if (!newAgentProvider || !newAgentModel) {
        throw new Error("Pick a provider/model for the new agent.");
      }
      const agent = await createAgent({
        name: newAgentName.trim(),
        description: "",
        tags: [],
        slots: [
          {
            name: "main",
            provider: newAgentProvider,
            model: newAgentModel,
            system_prompt: newAgentPrompt.trim(),
            skill_ids: [],
    allowed_tools: [],
            max_tokens: null,
          },
        ],
      });
      const derivedRole = nameToRole(newAgentName);
      await addStrategyAgent(strategy.manifest.id, {
        agent_id: agent.agent_id,
        role: isReservedAgentRole(derivedRole) ? `${derivedRole}-1` : derivedRole,
      });
      return agent;
    },
    onSuccess: async () => {
      setNewAgentName("");
      setNewAgentProvider(null);
      setNewAgentModel("");
      setNewAgentPrompt("");
      await qc.invalidateQueries({ queryKey: ["agents", "pool"] });
      invalidateStrategy();
    },
  });

  const removeMut = useMutation({
    mutationFn: (role: string) => removeStrategyAgent(strategy.manifest.id, role),
    onSuccess: () => {
      invalidateStrategy();
    },
  });

  const renameMut = useMutation({
    mutationFn: (payload: { role: string; newRole: string }) =>
      renameStrategyAgentRole(strategy.manifest.id, payload.role, payload.newRole),
    onSuccess: () => {
      invalidateStrategy();
    },
  });

  const pipelineMut = useMutation({
    mutationFn: (kind: PipelineKind) =>
      setStrategyPipeline(strategy.manifest.id, { kind, edges: [] }),
    onSuccess: invalidateStrategy,
  });

  function renameRole() {
    if (!renameRoleFrom || !renameRoleTo.trim()) return;
    renameMut.mutate({
      role: renameRoleFrom,
      newRole: renameRoleTo.trim(),
    });
    setRenameRoleFrom(null);
    setRenameRoleTo("");
  }

  function onPipelineChange(kind: PipelineKind) {
    if (kind === pipeline.kind || kind === "graph") return;
    pipelineMut.mutate(kind);
  }

  return (
    <Card id="strategy-agents">
      <SectionHeader
        label="Strategy agents"
        hint="Attach reusable AgentRefs and define the pipeline that executes them."
      />
      <div className="px-5 pt-4 pb-5 space-y-4">
        <div className="grid grid-cols-1 md:grid-cols-[220px_1fr] gap-3 items-start border border-border-soft rounded p-3">
          <Field
            label="Pipeline kind"
            hint={
              pipeline.kind === "graph"
                ? "Technical compatibility metadata. Use guided route authoring below for supported routes."
                : "Technical compatibility metadata. Filter-gated agent uses one trader AgentRef; sequential runs refs in order."
            }
          >
            <SignalSelectMenu
              ariaLabel="Pipeline kind"
              value={pipeline.kind}
              options={[
                {
                  value: "single",
                  label: "filter-gated agent",
                  disabled: attached.length > 1,
                },
                { value: "sequential", label: "sequential" },
                { value: "graph", label: "graph", disabled: true },
              ]}
              onChange={(next) => onPipelineChange(next as PipelineKind)}
              disabled={pipeline.kind === "graph" || pipelineMut.isPending}
              className="w-full justify-between bg-surface-elev font-mono"
              minWidth={200}
            />
          </Field>
          <div className="text-[12px] text-text-2 leading-snug">
            <div>
              Current:{" "}
              <span className="font-mono text-text">{pipeline.kind}</span>
              {pipelineMut.isPending ? " (saving...)" : ""}
            </div>
            <div className="mt-1">
              {attached.length === 0
                ? strategy.activation_mode === "compiled_rules"
                  ? "No agents attached. OK: rules-only mechanical mode does not call a trader agent."
                  : "No agents attached. This strategy is not eval-ready until a complete trader agent is attached."
                : pipeline.kind === "single"
                  ? "The first AgentRef is the gated trader."
                  : pipeline.kind === "sequential"
                    ? "Execution order follows the AgentRef list from top to bottom."
                    : "Graph route metadata is preserved; guided route authoring handles supported forward conditioned routes."}
            </div>
            {pipelineMut.isError ? (
              <div className="mt-2 text-danger">
                {errorMessage(pipelineMut.error)}
              </div>
            ) : null}
          </div>
        </div>

        <RouteBuilderCard
          strategyId={strategy.manifest.id}
          attached={attached}
          pipeline={pipeline}
          agentById={agentById}
        />

        {attached.length === 0 ? (
          <p className="m-0 text-[13px] text-text-3">
            {strategy.activation_mode === "compiled_rules"
              ? "No agents attached. OK for rules-only mechanical mode."
              : "No agents attached yet. Agent-backed modes need a trader agent before eval launch."}
          </p>
        ) : (
          <div className="space-y-2">
            {attached.map((a, idx) => {
              // Show the nanochat slot card when:
              //   (a) the AgentRef already carries a checkpoint from the server, OR
              //   (b) the ?attach_checkpoint param is present and this is a filter slot.
              const showNanochat =
                !!a.checkpoint ||
                (attachCheckpointParam != null && a.activates === "filter");
              return (
                <div key={`${a.agent_id}:${a.role}`} className="space-y-2">
                  <AttachedAgentRow
                    strategyId={strategy.manifest.id}
                    agentRef={a}
                    index={idx + 1}
                    agent={agentById.get(a.agent_id)}
                    onRenameRole={() => {
                      setRenameRoleFrom(a.role);
                      setRenameRoleTo(a.role);
                    }}
                    onRemove={() => removeMut.mutate(a.role)}
                    allRefs={attached}
                    pipeline={pipeline}
                    filterCandidates={filterCandidates}
                    providers={providers.data?.providers ?? []}
                    onFiringChanged={async () => {
                      await qc.invalidateQueries({ queryKey: ["agents", "pool"] });
                      invalidateStrategy();
                    }}
                  />
                  {showNanochat && (
                    <NanochatSlotCard
                      strategyId={strategy.manifest.id}
                      agentRefRole={a.role}
                      availableIndicators={strategy.briefing_indicators ?? []}
                      checkpointModelId={nanochatCheckpoints[a.role] ?? null}
                      veto={nanochatVetos[a.role] ?? true}
                      onCheckpointChange={(modelId) => {
                        setNanochatCheckpoints((prev) => ({
                          ...prev,
                          [a.role]: modelId,
                        }));
                        setCheckpointMut.mutate({
                          role: a.role,
                          body: {
                            checkpoint: modelId
                              ? { model_id: modelId }
                              : null,
                            veto: nanochatVetos[a.role] ?? true,
                          },
                        });
                      }}
                      onVetoChange={(v) => {
                        setNanochatVetos((prev) => ({ ...prev, [a.role]: v }));
                        setCheckpointMut.mutate({
                          role: a.role,
                          body: {
                            checkpoint: nanochatCheckpoints[a.role]
                              ? { model_id: nanochatCheckpoints[a.role]! }
                              : null,
                            veto: v,
                          },
                        });
                      }}
                    />
                  )}
                </div>
              );
            })}
          </div>
        )}

        {pipeline.kind === "graph" && graphEdges.length > 0 ? (
          <div className="border border-border-soft rounded p-3">
            <div className="text-[12px] text-text-2 mb-2">Graph edges</div>
            <div className="flex flex-wrap gap-2">
              {graphEdges.map((edge) => (
                <span
                  key={`${edge.from_role}:${edge.to_role}`}
                  className="px-2 py-1 rounded border border-border-soft bg-surface-elev text-[12px] font-mono text-text-2"
                >
                  {edge.from_role} → {edge.to_role}
                </span>
              ))}
            </div>
          </div>
        ) : null}

        {renameRoleFrom && (
          <div className="border border-border-soft rounded p-3 space-y-2">
            <div className="text-[12px] text-text-2">
              Renaming role <code className="break-all">{renameRoleFrom}</code>
            </div>
            <input
              className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text font-mono"
              value={renameRoleTo}
              onChange={(e) => setRenameRoleTo(e.target.value)}
            />
            <div className="flex gap-2">
              <button
                onClick={renameRole}
                className="px-3 py-1.5 rounded text-[12px] border border-border"
              >
                Save role
              </button>
              <button
                onClick={() => setRenameRoleFrom(null)}
                className="px-3 py-1.5 rounded text-[12px] border border-border-soft text-text-2"
              >
                Cancel
              </button>
            </div>
          </div>
        )}

        {/* Merged attach surface. Per qa-strategy-popup-to-accordion: one
            inline box with a Pick existing / Create new toggle, no separate
            "Attach existing" + "Create and attach" cards. */}
        <AddAgentAccordion
          available={available}
          providers={providers}
          newAgentId={newAgentId}
          setNewAgentId={setNewAgentId}
          newAgentName={newAgentName}
          setNewAgentName={setNewAgentName}
          newAgentProvider={newAgentProvider}
          setNewAgentProvider={setNewAgentProvider}
          newAgentModel={newAgentModel}
          setNewAgentModel={setNewAgentModel}
          newAgentPrompt={newAgentPrompt}
          setNewAgentPrompt={setNewAgentPrompt}
          onAttachExisting={() => {
            const agent = (agentPool.data ?? []).find((a) => a.agent_id === newAgentId);
            const derivedRole = agent ? nameToRole(agent.name) : "agent";
            addMut.mutate({
              agent_id: newAgentId,
              role: isReservedAgentRole(derivedRole) ? `${derivedRole}-1` : derivedRole,
            });
          }}
          attachExistingPending={addMut.isPending}
          onCreateAndAttach={() => createAttachMut.mutate()}
          createPending={createAttachMut.isPending}
          createError={createAttachMut.isError ? createAttachMut.error : null}
        />
      </div>
    </Card>
  );
}

type AddAgentAccordionProps = {
  available: Agent[];
  providers: { data: { providers: ProviderRow[] } | undefined; isPending: boolean };
  newAgentId: string;
  setNewAgentId: (v: string) => void;
  newAgentName: string;
  setNewAgentName: (v: string) => void;
  newAgentProvider: string | null;
  setNewAgentProvider: (v: string | null) => void;
  newAgentModel: string;
  setNewAgentModel: (v: string) => void;
  newAgentPrompt: string;
  setNewAgentPrompt: (v: string) => void;
  onAttachExisting: () => void;
  attachExistingPending: boolean;
  onCreateAndAttach: () => void;
  createPending: boolean;
  createError: unknown;
};

/**
 * Single inline accordion for adding an agent to the strategy. Replaces the
 * previous two-card layout ("Attach existing" + "Create and attach") with a
 * mode toggle. No overlay / popup — the create form expands in place.
 */
function AddAgentAccordion(props: AddAgentAccordionProps) {
  const [mode, setMode] = useState<"existing" | "create">("existing");
  const [open, setOpen] = useState(true);

  return (
    <div
      data-testid="add-agent-accordion"
      className="border border-border-soft rounded"
    >
      <div className="flex items-center justify-between gap-2 px-3 py-2">
        <button
          type="button"
          aria-expanded={open}
          aria-controls="add-agent-accordion-panel"
          onClick={() => setOpen((v) => !v)}
          className="inline-flex items-center gap-2 text-[12px] text-text-2 hover:text-text"
        >
          <span className="inline-flex items-center justify-center w-5 h-5 rounded text-[11px] border border-transparent">
            {open ? "▼" : "▶"}
          </span>
          <span>Add agent</span>
        </button>
        {open ? (
          <div
            className="flex items-center gap-1"
            role="group"
            aria-label="Add agent mode"
          >
            <button
              type="button"
              aria-pressed={mode === "existing"}
              onClick={() => setMode("existing")}
              className={`px-2 py-1 text-[11px] rounded border ${
                mode === "existing"
                  ? "border-border text-text bg-surface-elev"
                  : "border-transparent text-text-3 hover:text-text"
              }`}
            >
              Pick existing
            </button>
            <button
              type="button"
              aria-pressed={mode === "create"}
              onClick={() => setMode("create")}
              className={`px-2 py-1 text-[11px] rounded border ${
                mode === "create"
                  ? "border-border text-text bg-surface-elev"
                  : "border-transparent text-text-3 hover:text-text"
              }`}
            >
              Create new
            </button>
          </div>
        ) : null}
      </div>

      {open ? (
        <div id="add-agent-accordion-panel" className="border-t border-border-soft px-3 py-3 space-y-3">
          {mode === "existing" ? (
            <div className="space-y-2">
              <div>
                <div className="text-[12px] text-text-2 mb-1 block">Existing agent</div>
                <SignalSearchableSelectMenu
                  ariaLabel="Existing agent"
                  value={props.newAgentId}
                  onChange={props.setNewAgentId}
                  placeholder="Select agent…"
                  searchPlaceholder="Search existing agents…"
                  emptyHint="No agents match"
                  className="w-full justify-between"
                  options={props.available.map((agent) => ({
                    value: agent.agent_id,
                    label: agent.name,
                    meta: agent.agent_id,
                    searchText: `${agent.name} ${agent.agent_id}`,
                  }))}
                />
              </div>
              <button
                type="button"
                onClick={props.onAttachExisting}
                disabled={
                  !props.newAgentId ||
                  props.attachExistingPending
                }
                className="px-3 py-1.5 rounded text-[12px] border border-border disabled:opacity-50"
              >
                {props.attachExistingPending ? "Adding..." : "Add Agent"}
              </button>
            </div>
          ) : (
            <div className="space-y-3">
              <Field label="New agent name">
                <input
                  className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text"
                  value={props.newAgentName}
                  onChange={(e) => props.setNewAgentName(e.target.value)}
                  placeholder="DeepSeek trader"
                />
              </Field>
              <Field label="New agent model">
                <ModelPicker
                  rows={props.providers.data?.providers ?? []}
                  loading={props.providers.isPending}
                  provider={props.newAgentProvider}
                  model={props.newAgentModel}
                  onChange={(provider, model) => {
                    props.setNewAgentProvider(provider);
                    props.setNewAgentModel(model);
                  }}
                  className="w-full"
                  ariaLabel="New agent model"
                  emptyHint="No enabled models for agent creation"
                />
              </Field>
              <Field label="New agent system prompt">
                <textarea
                  className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text font-mono leading-relaxed"
                  value={props.newAgentPrompt}
                  onChange={(e) => props.setNewAgentPrompt(e.target.value)}
                  rows={3}
                  placeholder="Trade with discipline."
                />
              </Field>
              <button
                type="button"
                onClick={props.onCreateAndAttach}
                disabled={
                  !props.newAgentName.trim() ||
                  !props.newAgentProvider ||
                  !props.newAgentModel ||
                  props.createPending
                }
                className="px-3 py-1.5 rounded text-[12px] border border-border text-text disabled:opacity-50"
              >
                {props.createPending ? "Creating..." : "Create and attach agent"}
              </button>
              {props.createError ? (
                <div className="text-[12px] text-danger">
                  {errorMessage(props.createError)}
                </div>
              ) : null}
            </div>
          )}
        </div>
      ) : null}
    </div>
  );
}

export type AttachedAgentRowProps = {
  strategyId: string;
  agentRef: AgentRef;
  index: number;
  agent: Agent | undefined;
  onRenameRole: () => void;
  onRemove: () => void;
  /// All AgentRefs on the strategy — needed by `FiringSection` so it
  /// can resolve the upstream Filter ref for any incoming gating
  /// edge. Pass-through prop: parents that don't render the firing
  /// section can leave it undefined.
  allRefs?: AgentRef[];
  /// Current pipeline. Same rationale as `allRefs`.
  pipeline?: PipelineDef;
  /// Workspace + strategy-scoped Filter-capable agents the inline
  /// composer can pick from.
  filterCandidates?: Agent[];
  /// Available providers for the inline author-new-agent flow.
  providers?: import("@/api/types.gen/ProviderRow").ProviderRow[];
  /// Strategy mutated — parent should invalidate strategy + agents
  /// queries. Called after a filter add/remove succeeds.
  onFiringChanged?: () => void;
};

export function AttachedAgentRow({
  strategyId,
  agentRef,
  index,
  agent,
  onRenameRole,
  onRemove,
}: AttachedAgentRowProps) {
  const storageKey = agentCollapseKey(strategyId, agentRef.role);
  const [collapsed, setCollapsed] = useState<boolean>(() => {
    return safeStorageGet(storageKey) === "1";
  });

  // The React key for each row is `${agent_id}:${role}` — stable across
  // strategies that attach the same agent under the same role. When the
  // user navigates between such strategies, the same component instance
  // is reused, so we must resync `collapsed` from the new strategy-scoped
  // storage key rather than relying on the lazy `useState` initializer.
  useEffect(() => {
    setCollapsed(safeStorageGet(storageKey) === "1");
  }, [storageKey]);
  const primarySlot = agent?.slots[0];
  const modelLabel = primarySlot
    ? `${primarySlot.provider} / ${primarySlot.model}`
    : null;

  function toggleCollapsed() {
    setCollapsed((prev) => {
      const next = !prev;
      safeStorageSet(storageKey, next ? "1" : "0");
      return next;
    });
  }

  return (
    <div
      data-testid={`attached-agent-row-${agentRef.role}`}
      className="border border-border-soft rounded"
    >
      <div className="flex items-center justify-between gap-2 px-3 py-2">
        <div className="flex items-center gap-3 text-[13px] min-w-0">
          <button
            type="button"
            aria-label={collapsed ? "Expand agent" : "Collapse agent"}
            aria-expanded={!collapsed}
            onClick={toggleCollapsed}
            className="inline-flex items-center justify-center w-5 h-5 rounded text-text-2 hover:text-text border border-transparent hover:border-border-soft text-[11px]"
          >
            {collapsed ? "▶" : "▼"}
          </button>
          <span className="inline-flex items-center justify-center w-6 h-6 rounded-full border border-border-soft text-[12px] text-text-2 font-mono shrink-0">
            {index}
          </span>
          <div className="min-w-0">
            <div className="truncate">
              <span className="font-mono text-text">
                {agent ? agent.name : agentRef.agent_id}
              </span>
              {modelLabel ? (
                <span className="ml-2 inline-flex items-center rounded-sm border border-gold/30 bg-gold/[0.1] px-1.5 py-0.5 align-middle font-mono text-[11px] leading-none text-gold">
                  {modelLabel}
                </span>
              ) : null}
            </div>
          </div>
        </div>
      </div>

      {!collapsed ? (
        // Inline detail panel — replaces the previous fullscreen "Open in
        // window" dialog (qa-strategy-popup-to-accordion, 2026-05-17).
        // Per dashboard no-popups rule (CLAUDE.md adopted 2026-05-17),
        // detail expansion happens in place, not as an overlay.
        <div className="border-t border-border-soft px-3 py-3 space-y-3 text-[12px] text-text-2">
          <div>
            <div className="text-[11px] uppercase tracking-wide text-text-3">
              Agent id
            </div>
            <div className="break-all font-mono text-text-2">{agentRef.agent_id}</div>
          </div>
          {modelLabel ? (
            <div>
              <div className="text-[11px] uppercase tracking-wide text-text-3">
                Model
              </div>
              <div className="mt-1">
                <span className="inline-flex items-center rounded-sm border border-gold/30 bg-gold/[0.1] px-2 py-0.5 font-mono text-[12px] leading-none text-gold">
                  {modelLabel}
                </span>
              </div>
            </div>
          ) : null}
          {primarySlot?.system_prompt ? (
            <div>
              <div className="text-[11px] uppercase tracking-wide text-text-3">
                System prompt
              </div>
              <pre className="whitespace-pre-wrap font-mono text-[12px] text-text-2 bg-surface-elev border border-border-soft rounded p-2 max-h-[40vh] overflow-y-auto">
                {primarySlot.system_prompt}
              </pre>
            </div>
          ) : null}
          {/* Per-agent filter composer deferred — see docs/superpowers/specs/2026-05-22-agent-firing-filter-operator-surface.md L4. Filter is now per-strategy via FilterCard. */}
          {null}
          <div className="flex items-center gap-3 pt-1">
            <button
              type="button"
              className="text-[12px] text-text-2 hover:text-text"
              onClick={onRenameRole}
            >
              Rename role
            </button>
            <Link
              className="text-[12px] text-text-2 hover:text-text"
              to={`/agents/${encodeURIComponent(agentRef.agent_id)}`}
            >
              Edit agent
            </Link>
            <button
              type="button"
              className="text-[12px] text-danger"
              onClick={onRemove}
            >
              Remove
            </button>
          </div>
        </div>
      ) : null}
    </div>
  );
}

function EntryRulesEditor({
  rules,
  onChange,
}: {
  rules: EntryRule[];
  onChange: (r: EntryRule[]) => void;
}) {
  function addRule() {
    onChange([...rules, { signal_name: "", direction: "long" }]);
  }
  function removeRule(i: number) {
    onChange(rules.filter((_, idx) => idx !== i));
  }
  function updateRule(i: number, patch: Partial<EntryRule>) {
    onChange(rules.map((r, idx) => (idx === i ? { ...r, ...patch } : r)));
  }
  return (
    <div className="space-y-2">
      <div className="text-[12px] text-text-2 font-medium">Entry rules</div>
      {rules.length === 0 && (
        <p className="text-[12px] text-text-3">No entry rules configured.</p>
      )}
      {rules.map((rule, i) => (
        <div
          key={i}
          className="space-y-2 border border-border-soft rounded px-3 py-2"
        >
          <div className="flex items-center gap-2">
            <input
              className="flex-1 bg-surface-elev border border-border rounded px-2 py-1 text-[12px] text-text font-mono"
              value={rule.signal_name}
              onChange={(e) => updateRule(i, { signal_name: e.target.value })}
              placeholder="signal_name"
              aria-label={`Entry rule ${i + 1} signal name`}
            />
            <SignalSelectMenu
              ariaLabel={`Entry rule ${i + 1} direction`}
              value={rule.direction}
              options={[
                { value: "long", label: "Long" },
                { value: "short", label: "Short" },
              ]}
              onChange={(next) => updateRule(i, { direction: next as EntryDirection })}
              className="bg-surface-elev font-mono"
              minWidth={96}
            />
            {rule.conditions ? (
              <span className="rounded border border-info/40 bg-info/[0.08] px-1.5 py-0.5 font-mono text-[10px] text-info">
                tree
              </span>
            ) : null}
            <button
              type="button"
              onClick={() => removeRule(i)}
              aria-label={`Remove entry rule ${i + 1}`}
              className="text-[12px] text-danger hover:opacity-70"
            >
              ×
            </button>
          </div>
          {rule.conditions != null ? (
            <details className="text-[11px] font-mono text-text-3">
              <summary className="cursor-pointer hover:text-text-2">
                Condition AST JSON
              </summary>
              <textarea
                spellCheck={false}
                rows={3}
                defaultValue={JSON.stringify(rule.conditions, null, 2)}
                onBlur={(e) => {
                  const raw = e.target.value.trim();
                  if (!raw) {
                    updateRule(i, { conditions: null });
                    return;
                  }
                  try {
                    updateRule(i, { conditions: JSON.parse(raw) });
                  } catch {
                    // keep previous valid tree on syntax typo
                  }
                }}
                className="mt-1 w-full rounded border border-border bg-bg p-2 text-[11px] font-mono text-text"
              />
            </details>
          ) : null}
        </div>
      ))}
      <button
        type="button"
        onClick={addRule}
        className="px-3 py-1 rounded text-[12px] border border-border text-text-2 hover:border-text-3"
      >
        + Add rule
      </button>
    </div>
  );
}

function policyValue(p: ClosePolicy): number {
  if (p.kind === "time_exit") return p.bars;
  if (p.kind === "target_pnl") return p.usd;
  if (p.kind === "signal_exit") return 0;
  return p.pct;
}

const POLICY_DEFAULTS: Record<ClosePolicy["kind"], ClosePolicy> = {
  stop_loss: { kind: "stop_loss", pct: 2.0 },
  take_profit: { kind: "take_profit", pct: 5.0 },
  trailing_stop: { kind: "trailing_stop", pct: 1.5 },
  time_exit: { kind: "time_exit", bars: 20 },
  target_pnl: { kind: "target_pnl", usd: 100 },
  signal_exit: { kind: "signal_exit", direction: null, conditions: null },
};

function policyWithValue(p: ClosePolicy, n: number): ClosePolicy {
  if (p.kind === "time_exit") return { kind: "time_exit", bars: Math.round(n) };
  if (p.kind === "target_pnl") return { kind: "target_pnl", usd: n };
  if (p.kind === "stop_loss") return { kind: "stop_loss", pct: n };
  if (p.kind === "take_profit") return { kind: "take_profit", pct: n };
  if (p.kind === "signal_exit") return p;
  return { kind: "trailing_stop", pct: n };
}

function ClosePoliciesEditor({
  policies,
  onChange,
}: {
  policies: ClosePolicy[];
  onChange: (p: ClosePolicy[]) => void;
}) {
  function addPolicy() {
    onChange([...policies, { kind: "stop_loss", pct: 2.0 }]);
  }
  function removePolicy(i: number) {
    onChange(policies.filter((_, idx) => idx !== i));
  }
  function updateKind(i: number, kind: ClosePolicy["kind"]) {
    onChange(policies.map((p, idx) => (idx === i ? POLICY_DEFAULTS[kind] : p)));
  }
  function updateValue(i: number, raw: string) {
    const p = policies[i];
    if (!p) return;
    const n = Number(raw);
    if (!Number.isFinite(n) || n < 0) return;
    onChange(policies.map((x, idx) => (idx === i ? policyWithValue(p, n) : x)));
  }
  return (
    <div className="space-y-2">
      <div className="text-[12px] text-text-2 font-medium">Close policies</div>
      {policies.length === 0 && (
        <p className="text-[12px] text-text-3">No close policies configured.</p>
      )}
      {policies.map((p, i) => (
        <div
          key={i}
          className="flex items-center gap-2 border border-border-soft rounded px-3 py-2"
        >
          <SignalSelectMenu
            ariaLabel={`Close policy ${i + 1} kind`}
            value={p.kind}
            options={[
              { value: "stop_loss", label: "Stop Loss (%)" },
              { value: "take_profit", label: "Take Profit (%)" },
              { value: "trailing_stop", label: "Trailing Stop (%)" },
              { value: "time_exit", label: "Time Exit (bars)" },
              { value: "target_pnl", label: "Target PnL ($)" },
              { value: "signal_exit", label: "Signal Exit (condition tree)" },
            ]}
            onChange={(next) => updateKind(i, next as ClosePolicy["kind"])}
            className="bg-surface-elev font-mono"
            minWidth={170}
          />
          {p.kind === "signal_exit" ? (
            <div className="flex flex-1 flex-wrap items-center gap-2">
              <SignalSelectMenu
                ariaLabel={`Signal exit ${i + 1} direction`}
                value={p.direction ?? "both"}
                options={[
                  { value: "both", label: "Any direction" },
                  { value: "long", label: "Long only" },
                  { value: "short", label: "Short only" },
                ]}
                onChange={(next) =>
                  onChange(
                    policies.map((x, idx) =>
                      idx === i
                        ? {
                            kind: "signal_exit",
                            direction:
                              next === "both"
                                ? null
                                : (next as EntryDirection),
                            conditions: x.kind === "signal_exit" ? x.conditions : null,
                          }
                        : x,
                    ),
                  )
                }
                className="bg-surface-elev font-mono"
                minWidth={130}
              />
              <span className="text-[11px] font-mono text-text-3">
                {p.conditions ? "condition tree set" : "filter signal tree"}
              </span>
            </div>
          ) : (
            <input
              type="number"
              className="w-24 bg-surface-elev border border-border rounded px-2 py-1 text-[12px] text-text font-mono"
              value={policyValue(p)}
              onChange={(e) => updateValue(i, e.target.value)}
              min={0}
              step={p.kind === "time_exit" ? 1 : 0.1}
              aria-label={`Close policy ${i + 1} value`}
            />
          )}
          <button
            type="button"
            onClick={() => removePolicy(i)}
            aria-label={`Remove close policy ${i + 1}`}
            className="text-[12px] text-danger hover:opacity-70"
          >
            ×
          </button>
        </div>
      ))}
      <button
        type="button"
        onClick={addPolicy}
        className="px-3 py-1 rounded text-[12px] border border-border text-text-2 hover:border-text-3"
      >
        + Add policy
      </button>
    </div>
  );
}

function StageBVetoEditor({
  backend,
  onChange,
}: {
  backend: VetoBackend | null | undefined;
  onChange: (next: VetoBackend | null) => void;
}) {
  const modelsQ = useQuery({
    queryKey: settingsKeys.decisionModels(),
    queryFn: getDecisionModels,
    staleTime: 60_000,
    retry: false,
  });
  const discovered: OnnxMetaModelInfo[] = modelsQ.data?.onnx_models ?? [];

  const mode = backend == null ? "none" : backend.kind;

  const setMode = (nextMode: "none" | "onnx_meta_model" | "llm_slot") => {
    if (nextMode === "none") {
      onChange(null);
    } else if (nextMode === "onnx_meta_model") {
      onChange({
        kind: "onnx_meta_model",
        enabled: true,
        path: discovered[0]?.path ?? "models/meta/model.onnx",
        threshold: modelsQ.data?.config.default_threshold ?? 0.52,
        sizing_curve: {
          kind: "quarter_kelly",
          p_max: 0.8,
          min_size_mult: 0.25,
          max_size_mult: 1.0,
        },
        feature_names: null,
      });
    } else {
      onChange({
        kind: "llm_slot",
        enabled: true,
        provider: "vertex-ai",
        model: modelsQ.data?.config.vertex_ai.model ?? "google/gemini-3.8-flash",
        instruction:
          "Evaluate closed-bar features and return take or veto with causal rationale.",
        demos: [],
        max_size_mult: 1.0,
      });
    }
  };

  return (
    <div className="space-y-3 pt-2 border-t border-border-soft">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <span className="text-[12px] font-medium text-text">
            Stage-B decision / veto model
          </span>
          <p className="text-[11px] text-text-2">
            Optional fast ONNX meta-labeling (&lt;1ms) or LLM veto overlay on
            flat entries.
          </p>
        </div>
        <select
          aria-label="Stage-B veto backend"
          value={mode}
          onChange={(e) =>
            setMode(e.target.value as "none" | "onnx_meta_model" | "llm_slot")
          }
          className="rounded border border-border bg-surface-elev px-2.5 py-1 text-[12px] text-text focus:outline-none focus:border-text-3"
        >
          <option value="none">None (pure mechanistic)</option>
          <option value="onnx_meta_model">
            ONNX Meta-Labeling (&lt;1ms Rust)
          </option>
          <option value="llm_slot">LLM Veto Slot (Vertex AI / DSPy)</option>
        </select>
      </div>

      {backend?.kind === "onnx_meta_model" ? (
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 rounded border border-border-soft bg-surface-elev p-3">
          <label className="flex items-center gap-2 text-[12px] text-text sm:col-span-2">
            <input
              type="checkbox"
              checked={backend.enabled}
              onChange={(e) =>
                onChange({ ...backend, enabled: e.target.checked })
              }
            />
            Enabled
          </label>

          <div className="flex flex-col gap-1 sm:col-span-2">
            <span className="text-[11px] text-text-2">ONNX model path</span>
            <input
              type="text"
              value={backend.path}
              onChange={(e) => onChange({ ...backend, path: e.target.value })}
              placeholder="models/meta/strategy.onnx"
              className="rounded border border-border bg-bg px-2 py-1 text-[12px] font-mono text-text"
            />
            {discovered.length > 0 ? (
              <select
                aria-label="Pick discovered ONNX model"
                value=""
                onChange={(e) => {
                  const chosen = discovered.find(
                    (m) => m.path === e.target.value,
                  );
                  if (!chosen) return;
                  onChange({
                    ...backend,
                    path: chosen.path,
                    threshold:
                      chosen.recommended_threshold ?? backend.threshold,
                  });
                }}
                className="mt-1 rounded border border-border bg-bg px-2 py-1 text-[11px] text-text-2"
              >
                <option value="">Select discovered ONNX model…</option>
                {discovered.map((m) => (
                  <option key={m.path} value={m.path}>
                    {m.name} ({m.model_type}, {m.embargo_hours}h embargo
                    {m.oof_auc != null ? `, AUC ${m.oof_auc.toFixed(3)}` : ""})
                  </option>
                ))}
              </select>
            ) : null}
          </div>

          <div className="flex flex-col gap-1">
            <span className="text-[11px] text-text-2">
              Skip threshold P(win)
            </span>
            <input
              type="number"
              min={0.01}
              max={0.99}
              step={0.01}
              value={backend.threshold}
              onChange={(e) =>
                onChange({
                  ...backend,
                  threshold: parseFloat(e.target.value) || 0.52,
                })
              }
              className="rounded border border-border bg-bg px-2 py-1 text-[12px] text-text"
            />
          </div>

          <div className="flex flex-col gap-1">
            <span className="text-[11px] text-text-2">Sizing curve</span>
            <select
              value={backend.sizing_curve.kind}
              onChange={(e) => {
                const k = e.target.value;
                if (k === "quarter_kelly") {
                  onChange({
                    ...backend,
                    sizing_curve: {
                      kind: "quarter_kelly",
                      p_max: 0.8,
                      min_size_mult: 0.25,
                      max_size_mult: 1.0,
                    },
                  });
                } else if (k === "linear") {
                  onChange({
                    ...backend,
                    sizing_curve: { kind: "linear", max_size_mult: 1.0 },
                  });
                } else {
                  onChange({
                    ...backend,
                    sizing_curve: { kind: "step", size_mult: 1.0 },
                  });
                }
              }}
              className="rounded border border-border bg-bg px-2 py-1 text-[12px] text-text"
            >
              <option value="quarter_kelly">Quarter-Kelly</option>
              <option value="linear">Linear ramp</option>
              <option value="step">Step</option>
            </select>
          </div>

          {backend.sizing_curve.kind === "quarter_kelly" ? (
            <div className="grid grid-cols-3 gap-2 sm:col-span-2">
              <div className="flex flex-col gap-1">
                <span className="text-[10.5px] text-text-3">p_max</span>
                <input
                  type="number"
                  min={0.5}
                  max={0.99}
                  step={0.01}
                  value={backend.sizing_curve.p_max}
                  onChange={(e) =>
                    onChange({
                      ...backend,
                      sizing_curve: {
                        ...backend.sizing_curve,
                        kind: "quarter_kelly",
                        p_max: parseFloat(e.target.value) || 0.8,
                        min_size_mult:
                          backend.sizing_curve.kind === "quarter_kelly"
                            ? backend.sizing_curve.min_size_mult
                            : 0.25,
                        max_size_mult:
                          backend.sizing_curve.kind === "quarter_kelly"
                            ? backend.sizing_curve.max_size_mult
                            : 1.0,
                      },
                    })
                  }
                  className="rounded border border-border bg-bg px-2 py-1 text-[12px] font-mono text-text"
                />
              </div>
              <div className="flex flex-col gap-1">
                <span className="text-[10.5px] text-text-3">min_size_mult</span>
                <input
                  type="number"
                  min={0.05}
                  max={2}
                  step={0.05}
                  value={backend.sizing_curve.min_size_mult}
                  onChange={(e) =>
                    onChange({
                      ...backend,
                      sizing_curve: {
                        kind: "quarter_kelly",
                        p_max:
                          backend.sizing_curve.kind === "quarter_kelly"
                            ? backend.sizing_curve.p_max
                            : 0.8,
                        min_size_mult: parseFloat(e.target.value) || 0.25,
                        max_size_mult:
                          backend.sizing_curve.kind === "quarter_kelly"
                            ? backend.sizing_curve.max_size_mult
                            : 1.0,
                      },
                    })
                  }
                  className="rounded border border-border bg-bg px-2 py-1 text-[12px] font-mono text-text"
                />
              </div>
              <div className="flex flex-col gap-1">
                <span className="text-[10.5px] text-text-3">max_size_mult</span>
                <input
                  type="number"
                  min={0.1}
                  max={3}
                  step={0.05}
                  value={backend.sizing_curve.max_size_mult}
                  onChange={(e) =>
                    onChange({
                      ...backend,
                      sizing_curve: {
                        kind: "quarter_kelly",
                        p_max:
                          backend.sizing_curve.kind === "quarter_kelly"
                            ? backend.sizing_curve.p_max
                            : 0.8,
                        min_size_mult:
                          backend.sizing_curve.kind === "quarter_kelly"
                            ? backend.sizing_curve.min_size_mult
                            : 0.25,
                        max_size_mult: parseFloat(e.target.value) || 1.0,
                      },
                    })
                  }
                  className="rounded border border-border bg-bg px-2 py-1 text-[12px] font-mono text-text"
                />
              </div>
            </div>
          ) : backend.sizing_curve.kind === "linear" ? (
            <div className="flex flex-col gap-1 sm:col-span-2">
              <span className="text-[10.5px] text-text-3">max_size_mult</span>
              <input
                type="number"
                min={0.1}
                max={3}
                step={0.05}
                value={backend.sizing_curve.max_size_mult}
                onChange={(e) =>
                  onChange({
                    ...backend,
                    sizing_curve: {
                      kind: "linear",
                      max_size_mult: parseFloat(e.target.value) || 1.0,
                    },
                  })
                }
                className="w-36 rounded border border-border bg-bg px-2 py-1 text-[12px] font-mono text-text"
              />
            </div>
          ) : (
            <div className="flex flex-col gap-1 sm:col-span-2">
              <span className="text-[10.5px] text-text-3">step size_mult</span>
              <input
                type="number"
                min={0.1}
                max={3}
                step={0.05}
                value={backend.sizing_curve.size_mult}
                onChange={(e) =>
                  onChange({
                    ...backend,
                    sizing_curve: {
                      kind: "step",
                      size_mult: parseFloat(e.target.value) || 1.0,
                    },
                  })
                }
                className="w-36 rounded border border-border bg-bg px-2 py-1 text-[12px] font-mono text-text"
              />
            </div>
          )}

          <SizingCurvePreview
            threshold={backend.threshold}
            curve={backend.sizing_curve}
          />
        </div>
      ) : null}

      {backend?.kind === "llm_slot" ? (
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 rounded border border-border-soft bg-surface-elev p-3">
          <label className="flex items-center gap-2 text-[12px] text-text sm:col-span-2">
            <input
              type="checkbox"
              checked={backend.enabled}
              onChange={(e) =>
                onChange({ ...backend, enabled: e.target.checked })
              }
            />
            Enabled
          </label>
          <div className="flex flex-col gap-1">
            <span className="text-[11px] text-text-2">Provider</span>
            <input
              type="text"
              value={backend.provider}
              onChange={(e) =>
                onChange({ ...backend, provider: e.target.value })
              }
              className="rounded border border-border bg-bg px-2 py-1 text-[12px] text-text"
            />
          </div>
          <div className="flex flex-col gap-1">
            <span className="text-[11px] text-text-2">Model</span>
            <input
              type="text"
              value={backend.model}
              onChange={(e) => onChange({ ...backend, model: e.target.value })}
              className="rounded border border-border bg-bg px-2 py-1 text-[12px] text-text"
            />
          </div>
          <div className="flex flex-col gap-1 sm:col-span-2">
            <span className="text-[11px] text-text-2">Instruction</span>
            <textarea
              rows={2}
              value={backend.instruction}
              onChange={(e) =>
                onChange({ ...backend, instruction: e.target.value })
              }
              className="rounded border border-border bg-bg px-2 py-1 text-[12px] text-text"
            />
          </div>
        </div>
      ) : null}
    </div>
  );
}

function MechanisticConfigCard({ strategy }: { strategy: Strategy }) {
  const qc = useQueryClient();
  const initial = strategy.mechanistic_config ?? {
    entry_rules: [],
    close_policies: [],
  };
  const [rules, setRules] = useState<EntryRule[]>(initial.entry_rules);
  const [policies, setPolicies] = useState<ClosePolicy[]>(
    initial.close_policies,
  );
  const [entrySessionUtc, setEntrySessionUtc] = useState<string>(
    initial.entry_session_utc ?? "",
  );
  const [vetoBackend, setVetoBackend] = useState<VetoBackend | null>(
    initial.veto_backend ??
      (initial.veto_slot ? { kind: "llm_slot", ...initial.veto_slot } : null),
  );
  const [savedFlash, setSavedFlash] = useState(false);

  useEffect(() => {
    const cfg = strategy.mechanistic_config ?? {
      entry_rules: [],
      close_policies: [],
    };
    setRules(cfg.entry_rules);
    setPolicies(cfg.close_policies);
    setEntrySessionUtc(cfg.entry_session_utc ?? "");
    setVetoBackend(
      cfg.veto_backend ??
        (cfg.veto_slot ? { kind: "llm_slot", ...cfg.veto_slot } : null),
    );
  }, [strategy.mechanistic_config]);

  const save = useMutation({
    mutationFn: () =>
      setMechanisticConfig(strategy.manifest.id, {
        decision_mode: "mechanistic",
        mechanistic_config: {
          entry_rules: rules,
          close_policies: policies,
          entry_session_utc: entrySessionUtc.trim() || null,
          veto_slot:
            vetoBackend?.kind === "llm_slot"
              ? {
                  enabled: vetoBackend.enabled,
                  provider: vetoBackend.provider,
                  model: vetoBackend.model,
                  instruction: vetoBackend.instruction,
                  demos: vetoBackend.demos,
                  max_size_mult: vetoBackend.max_size_mult,
                  artifact_optimizer: vetoBackend.artifact_optimizer,
                  compiled_at: vetoBackend.compiled_at,
                }
              : null,
          veto_backend: vetoBackend,
        },
      }),
    onSuccess: (updated) => {
      setSavedFlash(true);
      window.setTimeout(() => setSavedFlash(false), 1800);
      qc.setQueryData(strategyKeys.detail(strategy.manifest.id), updated);
      qc.invalidateQueries({ queryKey: strategyKeys.validate(strategy.manifest.id) });
    },
  });

  return (
    <Card id="strategy-mechanistic">
      <SectionHeader
        label="Mechanistic config"
        hint="Deterministic entry rules and close policies — no LLM agents required."
      />
      <div className="px-5 pt-4 pb-5 space-y-5">
        <EntryRulesEditor rules={rules} onChange={setRules} />
        <ClosePoliciesEditor policies={policies} onChange={setPolicies} />
        <div className="flex flex-col gap-1">
          <label
            htmlFor="entry-session-utc"
            className="text-[12px] text-text-2 font-medium"
          >
            Entry session UTC window (optional)
          </label>
          <input
            id="entry-session-utc"
            type="text"
            value={entrySessionUtc}
            onChange={(e) => setEntrySessionUtc(e.target.value)}
            placeholder="00:00-23:59 (leave empty for 24/7)"
            className="w-full sm:w-72 rounded border border-border bg-surface-elev px-2.5 py-1.5 text-[12px] font-mono text-text"
          />
        </div>
        {(strategy.tunable_bounds?.length ?? 0) > 0 ? (
          <div className="rounded border border-border-soft bg-surface-elev p-3 space-y-1.5">
            <div className="text-[11.5px] font-medium text-text-2">
              Tunable search-space bounds ({strategy.tunable_bounds!.length})
            </div>
            <div className="flex flex-wrap gap-1.5">
              {strategy.tunable_bounds!.map((b) => (
                <span
                  key={b.path}
                  className="rounded border border-border bg-bg px-2 py-0.5 font-mono text-[10.5px] text-text-2 tabular-nums"
                >
                  {b.path}: {String(b.min)}..{String(b.max)}
                </span>
              ))}
            </div>
          </div>
        ) : null}
        <StageBVetoEditor backend={vetoBackend} onChange={setVetoBackend} />
        <div className="flex items-center gap-3">
          <button
            type="button"
            onClick={() => save.mutate()}
            disabled={save.isPending}
            className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium bg-gold text-bg hover:bg-gold-soft disabled:opacity-40 transition-colors motion-safe:active:scale-[0.96]"
          >
            {save.isPending ? "Saving..." : "Save config"}
          </button>
          {savedFlash ? (
            <span className="text-[12px] text-success">Saved.</span>
          ) : save.isError ? (
            <span className="text-[12px] text-danger">
              {errorMessage(save.error)}
            </span>
          ) : null}
        </div>
      </div>
    </Card>
  );
}

function ManifestCard({ strategy }: { strategy: Strategy }) {
  const qc = useQueryClient();
  const m = strategy.manifest;
  const [displayName, setDisplayName] = useState(m.display_name);
  const [plainSummary, setPlainSummary] = useState(m.plain_summary);
  // Asset universe is held as the parsed pair array so the multi-asset chip
  // editor can add/remove pairs; it is comma-joined only at render/compare.
  const [assetUniverse, setAssetUniverse] = useState<string[]>(m.asset_universe);
  const [timeframeMinutes, setTimeframeMinutes] = useState(m.decision_cadence_minutes);
  const [savedFlash, setSavedFlash] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  // Fetch the live asset list from /api/assets (Alpaca-only for the backtest
  // chip editor). Falls back gracefully to an empty array while loading.
  const alpacaAssets = useAlpacaAssets();

  useEffect(() => {
    setDisplayName(m.display_name);
    setPlainSummary(m.plain_summary);
    setAssetUniverse(m.asset_universe);
    setTimeframeMinutes(m.decision_cadence_minutes);
    setLocalError(null);
  }, [m.display_name, m.plain_summary, m.asset_universe, m.decision_cadence_minutes]);

  function removeAsset(venue: string) {
    setAssetUniverse((prev) => prev.filter((a) => a !== venue));
  }

  function addAsset(ticker: string) {
    const pair = toVenuePair(ticker);
    setAssetUniverse((prev) => (prev.includes(pair) ? prev : [...prev, pair]));
  }

  // Build addable tickers from the live API list (Alpaca assets only).
  // Excludes any ticker whose venue pair is already in assetUniverse.
  const addableTickers = alpacaAssets.data
    .map((a) => a.symbol)
    .filter((t) => !assetUniverse.includes(toVenuePair(t)));

  const patch = useMutation({
    mutationFn: () => {
      if (!Number.isInteger(timeframeMinutes) || timeframeMinutes <= 0) {
        throw new Error("Time frame must be a positive whole number of minutes.");
      }
      if (assetUniverse.length === 0) {
        throw new Error("Assets must include at least one SYMBOL/QUOTE pair.");
      }
      return patchStrategyMetadata(m.id, {
        display_name: displayName,
        plain_summary: plainSummary,
        asset_universe: assetUniverse,
        decision_cadence_minutes: timeframeMinutes,
      });
    },
    onSuccess: (updated) => {
      setSavedFlash(true);
      setLocalError(null);
      window.setTimeout(() => setSavedFlash(false), 1800);
      qc.setQueryData(strategyKeys.detail(m.id), updated);
      qc.invalidateQueries({ queryKey: strategyKeys.validate(m.id) });
    },
    onError: (err) => {
      setLocalError(errorMessage(err));
    },
  });

  // Operator profile handle — offered as the creator for this strategy (QA:
  // "allow creator field to be updated with the user profile").
  const profileQ = useQuery({
    queryKey: settingsKeys.profile(),
    queryFn: getProfile,
  });
  const profileHandle = profileQ.data?.display_name?.trim() || null;
  const setCreator = useMutation({
    mutationFn: (creator: string) => patchStrategyMetadata(m.id, { creator }),
    onSuccess: (updated) => {
      setLocalError(null);
      qc.setQueryData(strategyKeys.detail(m.id), updated);
    },
    onError: (err) => {
      setLocalError(errorMessage(err));
    },
  });

  const sameAssets =
    assetUniverse.length === m.asset_universe.length &&
    assetUniverse.every((a, i) => a === m.asset_universe[i]);
  const dirty =
    displayName !== m.display_name ||
    plainSummary !== m.plain_summary ||
    !sameAssets ||
    timeframeMinutes !== m.decision_cadence_minutes;

  return (
    <Card id="strategy-manifest">
      <SectionHeader
        label="Manifest"
        hint="Editable strategy identity and run defaults. The strategy ID stays stable for eval history."
      />
      <div className="px-5 pt-4 pb-5 space-y-4">
        <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
          <Field label="Display name">
            <input
              className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text"
              value={displayName}
              onChange={(e) => setDisplayName(e.target.value)}
            />
          </Field>
          <Field label="Time frame">
            <TimeframeSelect
              valueMinutes={timeframeMinutes}
              onChange={setTimeframeMinutes}
              className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text font-mono"
            />
          </Field>
          <Field
            label="Strategy ID"
            hint="Stable identifier used by eval runs, traces, and API links."
          >
            <input
              className="w-full bg-surface-elev border border-border-soft rounded px-3 py-2 text-[13px] text-text-2 font-mono"
              value={m.id}
              readOnly
              aria-label={`Strategy ID ${m.id}`}
              onFocus={(e) => e.currentTarget.select()}
            />
          </Field>
        </div>
        {/* Assets editor: removable green chips + add buttons. */}
        <Field
          label="Assets"
          hint="The SYMBOL/QUOTE pairs this strategy may trade. Add or remove below; saved with the manifest."
        >
          <div className="space-y-2">
            {/* Removable green chips for currently selected assets */}
            <div className="flex flex-wrap gap-1.5">
              {assetUniverse.length > 0 ? (
                assetUniverse.map((a) => (
                  <span
                    key={a}
                    className="inline-flex items-center gap-1 px-2 py-0.5 bg-gold/10 border border-gold/30 text-gold rounded-full text-[12px] font-mono"
                  >
                    {a}
                    <button
                      type="button"
                      aria-label={`Remove ${a}`}
                      onClick={() => removeAsset(a)}
                      disabled={patch.isPending}
                      className="ml-0.5 text-gold/70 hover:text-danger disabled:opacity-40 leading-none"
                    >
                      ×
                    </button>
                  </span>
                ))
              ) : (
                <span className="text-text-3 text-[12px]">(none)</span>
              )}
            </div>

            {/* Inline add-asset buttons for unselected tickers */}
            {addableTickers.length > 0 && (
              <div className="flex flex-wrap gap-1">
                {addableTickers.map((t) => (
                  <button
                    key={t}
                    type="button"
                    onClick={() => addAsset(t)}
                    disabled={patch.isPending}
                    className="inline-flex items-center px-2 py-0.5 rounded-full border border-border-soft text-[11px] font-mono text-text-2 hover:border-gold/30 hover:bg-gold/10 hover:text-gold disabled:opacity-40 transition-colors"
                  >
                    + {t}
                  </button>
                ))}
              </div>
            )}
          </div>
        </Field>
        <Field label="Description">
          <textarea
            className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text leading-relaxed"
            value={plainSummary}
            onChange={(e) => setPlainSummary(e.target.value)}
            rows={3}
          />
        </Field>
        <dl className="grid grid-cols-[120px_1fr] gap-y-2 text-[13px]">
          <DT>Creator</DT>
          <DD className="flex flex-wrap items-center gap-2 font-mono text-text-2">
            <span>{m.creator}</span>
            {profileHandle && profileHandle !== m.creator ? (
              <button
                type="button"
                onClick={() => setCreator.mutate(profileHandle)}
                disabled={setCreator.isPending}
                title={`Set creator to your profile handle (${profileHandle})`}
                className="rounded border border-border px-2 py-0.5 font-sans text-[11px] text-text-2 hover:border-text-3 hover:text-text disabled:opacity-50"
              >
                {setCreator.isPending ? "Setting…" : `Use my handle (${profileHandle})`}
              </button>
            ) : null}
          </DD>
          <DT>Risk basis</DT>
          <DD>{m.risk_preset_or_config}</DD>
        </dl>
        <div className="flex items-center gap-3">
          <button
            type="button"
            onClick={() => {
              setLocalError(null);
              patch.mutate();
            }}
            disabled={!dirty || patch.isPending}
            className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium bg-gold text-bg hover:bg-gold-soft disabled:opacity-40 disabled:hover:bg-gold transition-colors motion-safe:active:scale-[0.96]"
          >
            {patch.isPending ? "Saving..." : "Save manifest"}
          </button>
          {savedFlash ? (
            <span className="text-[12px] text-success">Saved.</span>
          ) : localError ? (
            <span className="text-[12px] text-danger">{localError}</span>
          ) : null}
        </div>
      </div>
    </Card>
  );
}

function RiskCard({ strategy }: { strategy: Strategy }) {
  const qc = useQueryClient();
  const [form, setForm] = useState(() => riskFormFromConfig(strategy.risk));
  const [savedFlash, setSavedFlash] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);

  useEffect(() => {
    setForm(riskFormFromConfig(strategy.risk));
    setLocalError(null);
  }, [strategy.risk]);

  const apply = useMutation({
    mutationFn: (explicit: RiskConfig) =>
      setRiskConfig(strategy.manifest.id, { explicit }),
    onSuccess: () => {
      setSavedFlash(true);
      setLocalError(null);
      window.setTimeout(() => setSavedFlash(false), 1800);
      qc.invalidateQueries({
        queryKey: strategyKeys.detail(strategy.manifest.id),
      });
    },
  });

  const r = strategy.risk;
  const currentBasis = strategy.manifest.risk_preset_or_config;
  const dirty =
    form.risk_pct_per_trade !== (r.risk_pct_per_trade * 100).toFixed(2) ||
    form.max_concurrent_positions !== String(r.max_concurrent_positions) ||
    form.max_leverage !== String(r.max_leverage) ||
    form.stop_loss_atr_multiple !== String(r.stop_loss_atr_multiple) ||
    form.daily_loss_kill_pct !== (r.daily_loss_kill_pct * 100).toFixed(2);

  function onChange<K extends keyof RiskFormState>(key: K, value: string) {
    setForm((prev) => ({ ...prev, [key]: value }));
    setLocalError(null);
  }

  function onSave() {
    const riskPerTrade = Number(form.risk_pct_per_trade);
    const maxConcurrentPositions = Number(form.max_concurrent_positions);
    const maxLeverage = Number(form.max_leverage);
    const stopLossAtr = Number(form.stop_loss_atr_multiple);
    const dailyLossKill = Number(form.daily_loss_kill_pct);

    if (!Number.isFinite(riskPerTrade) || riskPerTrade <= 0) {
      setLocalError("Risk per trade must be > 0");
      return;
    }
    if (
      !Number.isFinite(maxConcurrentPositions) ||
      maxConcurrentPositions < 1
    ) {
      setLocalError("Max concurrent positions must be at least 1");
      return;
    }
    if (!Number.isFinite(maxLeverage) || maxLeverage <= 0) {
      setLocalError("Max leverage must be > 0");
      return;
    }
    if (!Number.isFinite(stopLossAtr) || stopLossAtr <= 0) {
      setLocalError("Stop-loss ATR multiple must be > 0");
      return;
    }
    if (!Number.isFinite(dailyLossKill) || dailyLossKill <= 0) {
      setLocalError("Daily loss kill must be > 0");
      return;
    }

    apply.mutate({
      risk_pct_per_trade: riskPerTrade / 100,
      max_concurrent_positions: maxConcurrentPositions,
      max_leverage: maxLeverage,
      stop_loss_atr_multiple: stopLossAtr,
      daily_loss_kill_pct: dailyLossKill / 100,
    });
  }

  return (
    <Card id="strategy-risk">
      <SectionHeader label="Risk" hint={`Currently: ${currentBasis}`} />
      <div className="px-5 pt-4 pb-5 space-y-4">
        <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
          <Field label="Risk per trade (%)">
            <input
              className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text font-mono"
              value={form.risk_pct_per_trade}
              onChange={(e) => onChange("risk_pct_per_trade", e.target.value)}
            />
          </Field>
          <Field label="Max concurrent positions">
            <input
              className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text font-mono"
              value={form.max_concurrent_positions}
              onChange={(e) =>
                onChange("max_concurrent_positions", e.target.value)
              }
            />
          </Field>
          <Field label="Max leverage">
            <input
              className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text font-mono"
              value={form.max_leverage}
              onChange={(e) => onChange("max_leverage", e.target.value)}
            />
          </Field>
          <Field label="Stop-loss ATR multiple">
            <input
              className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text font-mono"
              value={form.stop_loss_atr_multiple}
              onChange={(e) =>
                onChange("stop_loss_atr_multiple", e.target.value)
              }
            />
          </Field>
          <Field label="Daily loss kill (%)">
            <input
              className="w-full bg-surface-elev border border-border rounded px-3 py-2 text-[13px] text-text font-mono"
              value={form.daily_loss_kill_pct}
              onChange={(e) => onChange("daily_loss_kill_pct", e.target.value)}
            />
          </Field>
        </div>

        <div className="flex items-center gap-3">
          <button
            type="button"
            onClick={onSave}
            disabled={!dirty || apply.isPending}
            className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium bg-gold text-bg hover:bg-gold-soft disabled:opacity-40 disabled:hover:bg-gold transition-colors motion-safe:active:scale-[0.96]"
          >
            {apply.isPending ? "Saving…" : "Save risk"}
          </button>
          {savedFlash ? (
            <span className="text-[12px] text-success">Saved.</span>
          ) : localError ? (
            <span className="text-[12px] text-danger">{localError}</span>
          ) : apply.isError ? (
            <span className="text-[12px] text-danger">
              {errorMessage(apply.error)}
            </span>
          ) : null}
        </div>
      </div>
    </Card>
  );
}

type RiskFormState = {
  risk_pct_per_trade: string;
  max_concurrent_positions: string;
  max_leverage: string;
  stop_loss_atr_multiple: string;
  daily_loss_kill_pct: string;
};

function riskFormFromConfig(risk: RiskConfig): RiskFormState {
  return {
    risk_pct_per_trade: (risk.risk_pct_per_trade * 100).toFixed(2),
    max_concurrent_positions: String(risk.max_concurrent_positions),
    max_leverage: String(risk.max_leverage),
    stop_loss_atr_multiple: String(risk.stop_loss_atr_multiple),
    daily_loss_kill_pct: (risk.daily_loss_kill_pct * 100).toFixed(2),
  };
}

// Issue #12 / QA #8: when a strategy was acquired from the marketplace, surface
// its on-chain provenance inline at the top of the detail page — creator, price
// paid, license NFT (token id), and a working "View on Explorer" link to the
// owned license token. Full-width strip (no right sidebar — chat-rail rule);
// renders nothing for hand-authored / optimizer strategies (the caller only
// mounts it when `strategy.marketplace` is present).
function formatProvenancePrice(priceUsdc: number): string {
  if (!Number.isFinite(priceUsdc) || priceUsdc <= 0) return "Free";
  // Trim trailing zeros: 12.5 → "12.5 USDC", 49 → "49 USDC".
  const trimmed = Number(priceUsdc.toFixed(2)).toString();
  return `${trimmed} USDC`;
}

function MarketplaceProvenanceStrip({
  provenance,
}: {
  provenance: MarketplaceProvenance;
}) {
  const hasExplorer =
    typeof provenance.explorer_url === "string" &&
    provenance.explorer_url.length > 0;

  return (
    <Card>
      <div
        data-testid="marketplace-provenance-strip"
        className="flex flex-wrap items-center gap-x-4 gap-y-2 px-5 py-3 text-[12px]"
      >
        <span className="inline-flex items-center gap-1.5 rounded-full border border-gold/30 bg-gold/[0.1] px-2.5 py-1 font-medium text-gold">
          Acquired from marketplace
        </span>
        <ProvenanceFact label="Creator" value={provenance.creator} mono />
        <ProvenanceFact
          label="Price paid"
          value={formatProvenancePrice(provenance.price_usdc)}
        />
        <ProvenanceFact
          label="License"
          value={`#${provenance.license_token_id}`}
          mono
        />
        <span className="text-text-3">{provenance.network}</span>
        {hasExplorer ? (
          <a
            href={provenance.explorer_url ?? undefined}
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1 rounded border border-border px-2 py-0.5 font-medium text-text hover:border-text-3"
          >
            View on Explorer
            <svg
              width="9"
              height="9"
              viewBox="0 0 12 12"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.4"
              aria-hidden="true"
            >
              <path
                d="M4 2h6v6M10 2L4.5 7.5"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </a>
        ) : (
          <span
            className="inline-flex items-center gap-1 rounded border border-border-soft px-2 py-0.5 text-text-3"
            title="No block explorer is configured for this network."
          >
            Explorer unavailable
          </span>
        )}
      </div>
    </Card>
  );
}

function ProvenanceFact({
  label,
  value,
  mono,
}: {
  label: string;
  value: string;
  mono?: boolean;
}) {
  return (
    <span className="inline-flex items-center gap-1.5">
      <span className="uppercase tracking-wide text-text-3">{label}</span>
      <span className={`text-text ${mono ? "font-mono" : ""}`}>{value}</span>
    </span>
  );
}

function SectionHeader({ label, hint }: { label: string; hint?: string }) {
  return (
    <header className="px-5 pt-4 pb-3 border-b border-border-soft">
      <div className="text-[12px] uppercase tracking-wide text-text-3">
        {label}
      </div>
      {hint ? (
        <div className="text-[12px] text-text-2 mt-0.5">{hint}</div>
      ) : null}
    </header>
  );
}

function InspectorActions({
  strategyId,
  strategy,
}: {
  strategyId: string;
  strategy: Strategy | null;
}) {
  const navigate = useNavigate();
  const qc = useQueryClient();
  const deleteMut = useMutation({
    mutationFn: () => deleteStrategy(strategyId),
    onSuccess: async () => {
      await qc.invalidateQueries({ queryKey: strategyKeys.all });
      navigate("/strategies");
    },
  });
  // QA #4 + Q1: gate the eval/go-live action when a required MODEL is
  // unsatisfied. Inspect/edit stays allowed. While this query is still
  // loading we keep the action enabled (don't flash a gate) — the gate only
  // engages once we KNOW a model is unconfigured.
  const requirementsQ = useQuery({
    queryKey: strategyKeys.requirements(strategyId),
    queryFn: () => getStrategyRequirements(strategyId),
    staleTime: 30_000,
  });
  const requirements: StrategyRequirements | undefined = requirementsQ.data;
  const modelsBlocked =
    requirements !== undefined && requirements.all_models_satisfied === false;

  // Clone the strategy via the shared `POST /api/strategy/:id/clone` endpoint,
  // then jump to the new draft's inspector. Clone lives here on the Strategies
  // page only — the marketplace surface deliberately has no clone, because
  // sealed listings are encrypted and cannot be duplicated.
  const cloneMut = useMutation({
    mutationFn: () =>
      cloneStrategy(strategyId, {
        display_name: `${strategy?.manifest.display_name ?? "Strategy"} (clone)`,
      }),
    onSuccess: async (created) => {
      await qc.invalidateQueries({ queryKey: strategyKeys.all });
      navigate(`/strategies/${encodeURIComponent(created.manifest.id)}`);
    },
  });

  const [confirmDelete, setConfirmDelete] = useState(false);

  const deleteButton = confirmDelete ? (
    <span className="inline-flex items-center gap-1.5">
      <button
        type="button"
        onClick={() => {
          setConfirmDelete(false);
          deleteMut.mutate();
        }}
        disabled={deleteMut.isPending}
        aria-label={`Confirm delete strategy ${strategyId}`}
        className="inline-flex items-center gap-1.5 px-3 py-2 rounded text-[13px] font-medium bg-danger/15 border border-danger text-danger hover:bg-danger/25 disabled:opacity-50"
      >
        {deleteMut.isPending ? "Deleting..." : "Confirm delete"}
      </button>
      <button
        type="button"
        onClick={() => setConfirmDelete(false)}
        disabled={deleteMut.isPending}
        className="px-2.5 py-2 rounded text-[12px] border border-border text-text-3 hover:text-text"
      >
        Cancel
      </button>
    </span>
  ) : (
    <button
      type="button"
      onClick={() => setConfirmDelete(true)}
      disabled={deleteMut.isPending}
      aria-label={`Delete strategy ${strategyId}`}
      className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium border border-danger/40 text-danger hover:border-danger disabled:opacity-50"
    >
      {deleteMut.isPending ? "Deleting..." : "Delete"}
    </button>
  );

  const cloneButton = (
    <button
      type="button"
      data-testid="inspector-clone"
      onClick={() => cloneMut.mutate()}
      disabled={cloneMut.isPending}
      aria-label={`Clone strategy ${strategyId}`}
      className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium border border-border text-text transition-colors hover:border-text-3 active:border-text-2 focus:outline-none focus-visible:ring-1 focus-visible:ring-text-2 disabled:opacity-50 disabled:cursor-not-allowed"
    >
      <Icon name="copy" size={13} />
      {cloneMut.isPending ? "Cloning…" : "Clone strategy"}
    </button>
  );

  const cloneError = cloneMut.isError ? (
    <span className="text-[12px] text-danger">
      {errorMessage(cloneMut.error)}
    </span>
  ) : null;

  if (!strategy) {
    return (
      <div className="flex items-center justify-end gap-3 mb-5">
        <span className="text-[12px] text-text-3">
          Checking eval readiness...
        </span>
        {deleteButton}
      </div>
    );
  }

  if (!hasAttachedAgents(strategy)) {
    return (
      <div className="flex items-center justify-end gap-3 mb-5">
        {deleteMut.isError ? (
          <span className="text-[12px] text-danger">
            {errorMessage(deleteMut.error)}
          </span>
        ) : null}
        <span className="text-[12px] text-danger">
          No strategy agent is attached yet.
        </span>
        <a
          href="#strategy-agents"
          className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium border border-border text-text hover:border-text-3"
        >
          Go to agents
        </a>
        {deleteButton}
        {cloneError}
        {cloneButton}
      </div>
    );
  }

  if (modelsBlocked) {
    return (
      <div className="flex flex-wrap items-center justify-end gap-3 mb-5">
        {deleteMut.isError ? (
          <span className="text-[12px] text-danger">
            {errorMessage(deleteMut.error)}
          </span>
        ) : null}
        <span className="text-[12px] text-amber-700 dark:text-amber-300">
          Configure the required model(s) before running.
        </span>
        <Link
          to="/settings/providers"
          className="inline-flex items-center gap-1 rounded border border-border px-3.5 py-2 text-[13px] font-medium text-text hover:border-text-3"
        >
          Configure
        </Link>
        {deleteButton}
        {cloneError}
        {cloneButton}
        <button
          type="button"
          disabled
          aria-disabled="true"
          title="Configure the required model(s) before running"
          className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium bg-gold/40 text-bg cursor-not-allowed"
        >
          Run eval →
        </button>
      </div>
    );
  }

  return (
    <div className="flex items-center justify-end gap-3 mb-5">
      {deleteMut.isError ? (
        <span className="text-[12px] text-danger">
          {errorMessage(deleteMut.error)}
        </span>
      ) : null}
      {deleteButton}
      {cloneError}
      {cloneButton}
      <Link
        to={`/eval-runs?strategy=${encodeURIComponent(strategyId)}&start=1`}
        className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium bg-gold text-bg hover:bg-gold-soft transition-colors motion-safe:active:scale-[0.96]"
      >
        Run eval →
      </Link>
    </div>
  );
}

function hasAttachedAgents(strategy: Strategy | null): boolean {
  if (
    strategy?.decision_mode === "mechanistic" ||
    strategy?.activation_mode === "compiled_rules"
  ) {
    return true;
  }
  return (strategy?.agents ?? []).length > 0;
}

function agentSupportsFilter(agent: Agent): boolean {
  return agent.slots.some((slot) => slot.allowed_tools?.includes("indicator_panel"));
}

function isReservedAgentRole(role: string): boolean {
  return role.trim().toLowerCase() === "filter";
}

function nameToRole(name: string): string {
  return (
    name
      .trim()
      .toLowerCase()
      .replace(/\s+/g, "-")
      .replace(/[^a-z0-9-]/g, "") || "agent"
  );
}

function Field({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: React.ReactNode;
}) {
  return (
    <label className="block">
      <span className="text-[12px] text-text-2 mb-1 block">{label}</span>
      {children}
      {hint ? (
        <span className="text-[11px] text-text-3 mt-1 block">{hint}</span>
      ) : null}
    </label>
  );
}

function DT({ children }: { children: React.ReactNode }) {
  return <dt className="text-text-3">{children}</dt>;
}

function DD({
  children,
  className,
}: {
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <dd className={`m-0 min-w-0 break-words text-text ${className ?? ""}`}>
      {children}
    </dd>
  );
}

function LoadingSkeleton() {
  return (
    <div className="px-5 py-4 space-y-3" aria-busy>
      {Array.from({ length: 6 }).map((_, i) => (
        <div key={i} className="flex items-center gap-4 py-2">
          <div className="h-4 w-48 rounded bg-surface-elev animate-pulse" />
          <div className="h-4 w-32 rounded bg-surface-elev animate-pulse" />
        </div>
      ))}
    </div>
  );
}

function ErrorState({ err, onRetry }: { err: unknown; onRetry: () => void }) {
  if (err instanceof ApiError && err.code === "not_found") {
    return (
      <div className="px-6 py-12 text-center">
        <div className="font-sans font-semibold text-[24px] text-text-3 mb-3">
          draft not found
        </div>
        <p className="m-0 mb-5 max-w-md mx-auto text-text-2 leading-snug">
          This draft id doesn't exist on the engine.
        </p>
        <Link
          to="/strategies"
          className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium border border-border text-text hover:border-text-3"
        >
          Back to strategies
        </Link>
      </div>
    );
  }
  return (
    <div className="px-6 py-12 text-center">
      <div className="font-sans font-semibold text-[24px] text-danger mb-3">
        couldn't load draft
      </div>
      <p className="m-0 mb-5 max-w-md mx-auto text-text-2 leading-snug">
        <code className="break-all font-mono text-[12px] text-danger">
          {errorMessage(err)}
        </code>
      </p>
      <button
        onClick={onRetry}
        className="inline-flex items-center gap-2 px-3.5 py-2 rounded text-[13px] font-medium border border-border text-text hover:border-text-3"
      >
        Retry
      </button>
    </div>
  );
}

function errorMessage(err: unknown): string {
  if (err instanceof ApiError) return `${err.code}: ${err.message}`;
  if (err instanceof Error) return err.message;
  return String(err);
}
