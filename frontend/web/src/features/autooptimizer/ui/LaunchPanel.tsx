import {
  type Dispatch,
  type SetStateAction,
  useEffect,
  useMemo,
  useState,
} from "react";
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { ModelPicker } from "@/components/ModelPicker";
import { StrategyPicker } from "@/components/primitives/StrategyPicker";
import {
  getRunDefaults,
  startOptimizerRun,
  autooptimizerKeys,
} from "../api";
import {
  clearStoredJudgeModel,
  clearStoredJudgeProvider,
  clearStoredMutatorModel,
  clearStoredMutatorProvider,
  getStoredJudgeModel,
  getStoredMutatorModel,
  getStoredJudgeProvider,
  getStoredMutatorProvider,
  setStoredJudgeModel,
  setStoredMutatorModel,
  setStoredJudgeProvider,
  setStoredMutatorProvider,
} from "../preferences";
import { listStrategies, strategyKeys } from "@/api/strategies";
import { listProviders, settingsKeys } from "@/api/settings";
import type { ProvidersReport } from "@/api/types.gen";
import { isProviderConfigured } from "@/lib/providers";

type OptimizerModelSelection = {
  mutatorProvider: string | null;
  mutatorModel: string;
  judgeProvider: string | null;
  judgeModel: string;
};

function LaunchStrip({ modelSelection, modelsReady, initialStrategyId = "" }: {
  modelSelection: OptimizerModelSelection;
  modelsReady: boolean;
  initialStrategyId?: string;
}) {
  const queryClient = useQueryClient();
  const launch = useMutation({
    mutationFn: startOptimizerRun,
    onSuccess: () => queryClient.invalidateQueries({ queryKey: ["optimizer/status"] }),
  });
  const isRunning = launch.isPending || launch.isSuccess;
  const [strategyId, setStrategyId] = useState(initialStrategyId);
  useEffect(() => {
    if (initialStrategyId) setStrategyId(initialStrategyId);
  }, [initialStrategyId]);
  const [launchError, setLaunchError] = useState<string | null>(null);
  const [budgetUsd, setBudgetUsd] = useState("");
  const [experimentsPerCycle, setExperimentsPerCycle] = useState("");
  const [maxCycles, setMaxCycles] = useState("");
  const [dayStart, setDayStart] = useState("");
  const [dayEnd, setDayEnd] = useState("");
  const [baselineStart, setBaselineStart] = useState("");
  const [baselineEnd, setBaselineEnd] = useState("");
  const { data: strategies, isPending: strategiesLoading, isError: strategiesFailed, refetch } = useQuery({
    queryKey: strategyKeys.list(),
    queryFn: listStrategies,
  });
  const handleLaunch = () => {
    const trimmed = strategyId.trim();
    if (!trimmed) { setLaunchError("Select a strategy"); return; }
    setLaunchError(null);
    let budget: number | null = null;
    if (budgetUsd.trim() !== "") {
      const n = Number(budgetUsd);
      if (!Number.isFinite(n) || n <= 0) { setLaunchError("Run budget must be a positive USD amount"); return; }
      budget = n;
    }
    let cycles: number | undefined;
    if (maxCycles.trim() !== "") {
      const n = Number(maxCycles);
      if (!Number.isSafeInteger(n) || n < 0) { setLaunchError("Max cycles must be a non-negative whole number"); return; }
      cycles = n;
    }
    let expPerCycle: number | null = null;
    if (experimentsPerCycle.trim() !== "") {
      const n = Number(experimentsPerCycle);
      if (!Number.isInteger(n) || n < 1 || n > 64) { setLaunchError("Experiments per cycle must be a whole number between 1 and 64"); return; }
      expPerCycle = n;
    }
    const orNull = (s: string) => (s.trim() === "" ? null : s.trim());
    launch.mutate({
      strategy_id: trimmed,
      mutator_provider: modelSelection.mutatorProvider,
      mutator_model: modelSelection.mutatorModel || null,
      judge_provider: modelSelection.judgeProvider,
      judge_model: modelSelection.judgeModel || null,
      budget_usd: budget,
      day_start: orNull(dayStart),
      day_end: orNull(dayEnd),
      baseline_start: orNull(baselineStart),
      baseline_end: orNull(baselineEnd),
      experiments_per_cycle: expPerCycle,
      cycles,
    });
  };
  const inp = "min-h-9 bg-surface-elev border border-border rounded text-text text-[13px] px-2 py-1";
  const noStrategies = !strategiesLoading && !strategiesFailed && !strategies?.length;
  const disabled = isRunning || !strategyId.trim() || !strategies?.length || !modelsReady;
  return (
    <div className="flex flex-col gap-2">
      <div className="text-[12px] text-text-3">Parent strategy</div>
      <StrategyPicker
        strategies={strategies ?? []}
        value={strategyId}
        onChange={setStrategyId}
        loading={strategiesLoading}
        disabled={isRunning || strategiesFailed || noStrategies}
        placeholder={strategiesFailed ? "Strategies unavailable" : noStrategies ? "No strategies" : "— pick a strategy —"}
        className="h-9 min-h-9 w-full justify-between"
      />
      {strategiesFailed && (
        <div role="alert" className="text-[12px] text-danger">
          Could not load parent strategies.{" "}
          <button type="button" className="underline" onClick={() => void refetch()}>Retry</button>
        </div>
      )}
      <label htmlFor="optimizer-budget" className="text-[12px] text-text-3 mt-1">
        Total run budget (USD, optional)
      </label>
      <input
        id="optimizer-budget"
        type="number"
        min="0"
        step="0.01"
        inputMode="decimal"
        value={budgetUsd}
        onChange={(e) => setBudgetUsd(e.target.value)}
        disabled={isRunning}
        placeholder="no cap"
        aria-label="Total budget cap across all cycles"
        className={`${inp} w-full`}
      />
      <label htmlFor="optimizer-experiments" className="text-[12px] text-text-3 mt-1">
        Experiments per cycle (1–64)
      </label>
      <input
        id="optimizer-experiments"
        type="number"
        min="1"
        max="64"
        step="1"
        inputMode="numeric"
        value={experimentsPerCycle}
        onChange={(e) => setExperimentsPerCycle(e.target.value)}
        disabled={isRunning}
        placeholder="config default (5)"
        aria-label="Candidate experiments to generate per parent each cycle"
        className={`${inp} w-full`}
      />
      <label htmlFor="optimizer-max-cycles" className="text-[12px] text-text-3 mt-1">
        Max cycles (0 for unlimited)
      </label>
      <input
        id="optimizer-max-cycles"
        type="number"
        min="0"
        step="1"
        inputMode="numeric"
        value={maxCycles}
        onChange={(e) => setMaxCycles(e.target.value)}
        disabled={isRunning}
        placeholder="5"
        aria-label="Maximum cycle count"
        className={`${inp} w-full`}
      />
      <span className="text-[12px] text-text-3">Evaluation window (optional)</span>
      <div className="grid grid-cols-2 gap-2">
        <div className="flex flex-col gap-1">
          <span className="text-[10.5px] text-text-3">Day window start</span>
          <input type="date" value={dayStart} onChange={(e) => setDayStart(e.target.value)}
            disabled={isRunning} aria-label="Day window start" className={inp} />
        </div>
        <div className="flex flex-col gap-1">
          <span className="text-[10.5px] text-text-3">Day window end</span>
          <input type="date" value={dayEnd} onChange={(e) => setDayEnd(e.target.value)}
            disabled={isRunning} aria-label="Day window end" className={inp} />
        </div>
        <div className="flex flex-col gap-1">
          <span className="text-[10.5px] text-text-3">Baseline window start</span>
          <input type="date" value={baselineStart} onChange={(e) => setBaselineStart(e.target.value)}
            disabled={isRunning} aria-label="Baseline window start" className={inp} />
        </div>
        <div className="flex flex-col gap-1">
          <span className="text-[10.5px] text-text-3">Baseline window end</span>
          <input type="date" value={baselineEnd} onChange={(e) => setBaselineEnd(e.target.value)}
            disabled={isRunning} aria-label="Baseline window end" className={inp} />
        </div>
      </div>
      <div className="flex gap-2">
        <button
          type="button"
          onClick={handleLaunch}
          disabled={disabled}
          className="flex-1 rounded border border-gold px-3 py-2.5 text-[14px] font-medium text-gold hover:bg-gold/10 disabled:opacity-50 transition-colors"
        >
          {launch.isPending ? "Starting…" : "Run optimizer"}
        </button>
      </div>
      <span className="text-[11.5px] text-text-3">
        Limits apply to the server run, even if you close this page.
      </span>
      {launch.isSuccess && (
        <span role="status" aria-label="Optimizer launch" className="text-[13px] text-text-2">Run accepted.</span>
      )}
      {(launchError || launch.error) && (
        <span role="alert" className="text-[13px] text-danger">{launchError ?? launch.error?.message}</span>
      )}
    </div>
  );
}

function ModelSelectRow({
  selection,
  onSelectionChange,
  providers,
}: {
  selection: OptimizerModelSelection;
  onSelectionChange: Dispatch<SetStateAction<OptimizerModelSelection>>;
  providers: UseQueryResult<ProvidersReport>;
}) {
  const rows = providers.data?.providers ?? [];
  const defaults = useQuery({
    queryKey: autooptimizerKeys.runDefaults(),
    queryFn: getRunDefaults,
  });
  const optionKeys = useMemo(
    () =>
      new Set(
        rows
          .filter(isProviderConfigured)
          .flatMap((r) => r.enabled_models.map((m) => `${r.name}::${m}`)),
      ),
    [rows],
  );
  useEffect(() => {
    if (!providers.isSuccess) return;
    const mutatorKey =
      selection.mutatorProvider && selection.mutatorModel
        ? `${selection.mutatorProvider}::${selection.mutatorModel}`
        : "";
    const judgeKey =
      selection.judgeProvider && selection.judgeModel
        ? `${selection.judgeProvider}::${selection.judgeModel}`
        : "";

    if (mutatorKey && !optionKeys.has(mutatorKey)) {
      clearStoredMutatorProvider();
      clearStoredMutatorModel();
      onSelectionChange((s) => ({ ...s, mutatorProvider: null, mutatorModel: "" }));
    }
    if (judgeKey && !optionKeys.has(judgeKey)) {
      clearStoredJudgeProvider();
      clearStoredJudgeModel();
      onSelectionChange((s) => ({ ...s, judgeProvider: null, judgeModel: "" }));
    }
  }, [onSelectionChange, optionKeys, providers.isSuccess, selection]);

  const fallbackSource = !defaults.data ? "server defaults" : defaults.data.config_exists ? "optimizer config" : "built-in fallback";
  const missingFallback = defaults.isError ? "unavailable" : "loading…";
  const mutatorFallback = defaults.data
    ? `${defaults.data.mutator_provider} / ${defaults.data.mutator_model}`
    : missingFallback;
  const writerOverrideFallback =
    selection.mutatorProvider && selection.mutatorModel
      ? `${selection.mutatorProvider} / ${selection.mutatorModel}`
      : null;
  const judgeFallback = writerOverrideFallback
    ? writerOverrideFallback
    : defaults.data
      ? `${defaults.data.judge_provider} / ${defaults.data.judge_model}`
      : missingFallback;
  const judgeFallbackSource = writerOverrideFallback ? "experiment writer" : fallbackSource;
  return (
    <div className="space-y-3 pt-3 border-t border-border">
      <div className="space-y-1.5">
        <span className="text-text-3 text-[12px] block">
          Experiment writer model override
        </span>
        <ModelPicker
          rows={rows}
          loading={providers.isLoading}
          provider={selection.mutatorProvider}
          model={selection.mutatorModel}
          onChange={(p, m) => {
            onSelectionChange((s) => ({ ...s, mutatorProvider: p, mutatorModel: m }));
            if (p === null || m === "") {
              clearStoredMutatorProvider();
              clearStoredMutatorModel();
            } else {
              setStoredMutatorProvider(p);
              setStoredMutatorModel(m);
            }
          }}
          className="w-full"
          ariaLabel="Experiment writer model override"
          placeholder="No override"
        />
        <p className="text-[11px] text-text-3">
          No override uses {fallbackSource}: <span className="font-mono">{mutatorFallback}</span>.
        </p>
      </div>
      <div className="space-y-1.5">
        <span className="text-text-3 text-[12px] block">
          Reviewer model override
        </span>
        <ModelPicker
          rows={rows}
          loading={providers.isLoading}
          provider={selection.judgeProvider}
          model={selection.judgeModel}
          onChange={(p, m) => {
            onSelectionChange((s) => ({ ...s, judgeProvider: p, judgeModel: m }));
            if (p === null || m === "") {
              clearStoredJudgeProvider();
              clearStoredJudgeModel();
            } else {
              setStoredJudgeProvider(p);
              setStoredJudgeModel(m);
            }
          }}
          className="w-full"
          ariaLabel="Reviewer model override"
          placeholder="No override"
        />
        <p className="text-[11px] text-text-3">
          No override reviews with {judgeFallbackSource}: <span className="font-mono">{judgeFallback}</span>.
        </p>
      </div>
      <p className="text-[12px] text-text-3">
        This launch requests DSPy prompt optimization.
        {defaults.data && (
          <> GEPA configuration: {defaults.data.gepa_candidates} candidates, {defaults.data.gepa_generations} generations;
            real evaluation {defaults.data.gepa_real_eval ? "enabled" : "disabled"}.</>
        )}
      </p>
      {providers.isError && (
        <div role="alert" className="text-[12px] text-danger">
          Could not load provider models.{" "}
          <button type="button" className="underline" onClick={() => void providers.refetch()}>Retry</button>
        </div>
      )}
    </div>
  );
}

export function LaunchPanel({ initialStrategyId = "" }: { initialStrategyId?: string } = {}) {
  const providers = useQuery({ queryKey: settingsKeys.providers(), queryFn: listProviders });
  const [selection, setSelection] = useState<OptimizerModelSelection>({
    mutatorProvider: getStoredMutatorProvider(),
    mutatorModel: getStoredMutatorModel() ?? "",
    judgeProvider: getStoredJudgeProvider(),
    judgeModel: getStoredJudgeModel() ?? "",
  });

  return (
    <div
      id="optimizer-run-controls"
      className="rounded-md border border-border p-5 space-y-4 scroll-mt-24"
    >
      <span className="uppercase tracking-[0.22em] text-[9.5px] text-text-3 font-medium block">
        Optimizer Run
      </span>
      <LaunchStrip
        modelSelection={selection}
        modelsReady={providers.isSuccess || !(selection.mutatorModel || selection.judgeModel)}
        initialStrategyId={initialStrategyId}
      />
      <ModelSelectRow selection={selection} onSelectionChange={setSelection} providers={providers} />
    </div>
  );
}
