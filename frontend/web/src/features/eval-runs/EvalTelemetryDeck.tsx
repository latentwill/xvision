import { useMemo } from "react";
import type { DecisionRowDto, RunSummary } from "@/api/types.gen";
import { Card } from "@/components/primitives/Card";
import { Pill } from "@/components/primitives/Pill";
import { isExitEngineAction } from "@/components/eval-detail/decision-view";

function mean(nums: number[]): number | null {
  if (nums.length === 0) return null;
  return nums.reduce((a, b) => a + b, 0) / nums.length;
}

function median(nums: number[]): number | null {
  if (nums.length === 0) return null;
  const sorted = [...nums].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 0
    ? (sorted[mid - 1] + sorted[mid]) / 2
    : sorted[mid];
}

function fmtPct(v: number | null | undefined): string {
  if (v == null || !Number.isFinite(v)) return "—";
  return `${v >= 0 ? "+" : ""}${v.toFixed(2)}%`;
}

export function EvalTelemetryDeck({
  summary,
  decisions,
}: {
  summary: RunSummary;
  decisions: ReadonlyArray<DecisionRowDto>;
}) {
  const stats = useMemo(() => {
    let makerCount = 0;
    let takerCount = 0;
    let volumeCapHits = 0;
    const slipBps: number[] = [];
    const spreadBps: number[] = [];
    const feeBps: number[] = [];

    let stageBWakeups = 0;
    let stageBVetoed = 0;
    const onnxPWins: number[] = [];
    const onnxSizeMults: number[] = [];
    const onnxLatencies: number[] = [];

    const exitRuleCounts = new Map<string, number>();
    let breakevenLocks = 0;

    for (const d of decisions) {
      const t = d.telemetry;
      if (t) {
        if (t.aggressor_side === "maker" || t.order_kind === "maker_limit") {
          makerCount += 1;
        } else if (t.aggressor_side === "taker" || t.order_kind === "taker_market") {
          takerCount += 1;
        }
        if (t.volume_cap_bound) volumeCapHits += 1;
        if (t.slip_bps_applied != null) slipBps.push(t.slip_bps_applied);
        if (t.spread_bps_applied != null) spreadBps.push(t.spread_bps_applied);
        if (t.fee_bps_applied != null) feeBps.push(t.fee_bps_applied);

        if (t.stage_b_backend) {
          stageBWakeups += 1;
          if (t.stage_b_vetoed) stageBVetoed += 1;
          if (t.onnx_p_win != null) onnxPWins.push(t.onnx_p_win);
          if (t.onnx_size_mult != null) onnxSizeMults.push(t.onnx_size_mult);
          if (t.onnx_latency_us != null) onnxLatencies.push(t.onnx_latency_us);
        }

        if (t.breakeven_active) breakevenLocks += 1;
        if (t.exit_engine_rule) {
          exitRuleCounts.set(
            t.exit_engine_rule,
            (exitRuleCounts.get(t.exit_engine_rule) ?? 0) + 1,
          );
          continue;
        }
      }

      if (isExitEngineAction(d.action)) {
        exitRuleCounts.set(d.action, (exitRuleCounts.get(d.action) ?? 0) + 1);
      } else if (d.justification?.startsWith("sltp: ")) {
        const key = d.justification.slice(6).trim().split(/[\s(]/)[0] || "sltp";
        exitRuleCounts.set(key, (exitRuleCounts.get(key) ?? 0) + 1);
      }
    }

    const totalExec = makerCount + takerCount;
    const makerPct = totalExec > 0 ? (makerCount / totalExec) * 100 : null;
    const exitEntries = [...exitRuleCounts.entries()].sort((a, b) => b[1] - a[1]);
    const totalExits = exitEntries.reduce((acc, [, n]) => acc + n, 0);

    return {
      makerCount,
      takerCount,
      totalExec,
      makerPct,
      volumeCapHits,
      avgSlip: mean(slipBps),
      avgSpread: mean(spreadBps),
      avgFee: mean(feeBps),
      stageBWakeups,
      stageBVetoed,
      avgPWin: mean(onnxPWins),
      avgSizeMult: mean(onnxSizeMults),
      medLatencyUs: median(onnxLatencies),
      exitEntries,
      totalExits,
      breakevenLocks,
    };
  }, [decisions]);

  const baselineEntries = useMemo(() => {
    if (!summary.baselines || typeof summary.baselines !== "object") return [];
    return Object.entries(summary.baselines)
      .slice(0, 4)
      .map(([k, v]) => {
        if (typeof v === "number") {
          return { key: k, value: `${v >= 0 ? "+" : ""}${v.toFixed(2)}%` };
        }
        if (v && typeof v === "object") {
          const obj = v as Record<string, unknown>;
          const ret = obj.total_return_pct ?? obj.return_pct ?? obj.sharpe;
          if (typeof ret === "number") {
            return {
              key: k,
              value:
                "sharpe" in obj && obj.total_return_pct == null
                  ? `SR ${ret.toFixed(2)}`
                  : `${ret >= 0 ? "+" : ""}${ret.toFixed(2)}%`,
            };
          }
        }
        return { key: k, value: String(v ?? "—") };
      });
  }, [summary.baselines]);

  const showStageB = stats.stageBWakeups > 0;

  return (
    <div
      data-testid="eval-telemetry-deck"
      className={`grid grid-cols-1 md:grid-cols-2 ${showStageB ? "xl:grid-cols-4" : "xl:grid-cols-3"} gap-3`}
    >
      {/* Card 1: Execution Quality */}
      <Card className="p-4 space-y-2.5 border-border-soft bg-surface-card">
        <div className="flex items-center justify-between gap-2">
          <span className="font-mono text-[10px] uppercase tracking-[0.14em] text-text-3">
            Execution Quality
          </span>
          <Pill tone={stats.makerPct != null && stats.makerPct > 0 ? "gold" : "default"}>
            {stats.makerPct != null ? `${stats.makerPct.toFixed(0)}% maker` : "no fills"}
          </Pill>
        </div>

        <div className="h-1.5 w-full rounded-full overflow-hidden bg-surface-elev flex">
          {stats.totalExec > 0 ? (
            <>
              <div
                style={{ width: `${stats.makerPct ?? 0}%`, background: "var(--gold)" }}
              />
              <div
                style={{
                  width: `${100 - (stats.makerPct ?? 0)}%`,
                  background: "var(--info)",
                }}
              />
            </>
          ) : null}
        </div>

        <div className="grid grid-cols-3 gap-2 text-[11px] font-mono tabular-nums pt-0.5">
          <div>
            <div className="text-text-3 text-[10px]">SLIP</div>
            <div className="text-text-2">
              {stats.avgSlip != null ? `${stats.avgSlip.toFixed(1)} bps` : "—"}
            </div>
          </div>
          <div>
            <div className="text-text-3 text-[10px]">SPREAD</div>
            <div className="text-text-2">
              {stats.avgSpread != null ? `${stats.avgSpread.toFixed(1)} bps` : "—"}
            </div>
          </div>
          <div>
            <div className="text-text-3 text-[10px]">FEE</div>
            <div className="text-text-2">
              {stats.avgFee != null ? `${stats.avgFee.toFixed(1)} bps` : "—"}
            </div>
          </div>
        </div>
        {stats.volumeCapHits > 0 ? (
          <div className="text-[10.5px] font-mono text-warn">
            Volume-share cap bound on {stats.volumeCapHits} fills
          </div>
        ) : null}
      </Card>

      {/* Card 2: Stage-B Gate & ONNX — only shown when actually active on the run */}
      {showStageB ? (
      <Card className="p-4 space-y-2.5 border-border-soft bg-surface-card">
        <div className="flex items-center justify-between gap-2">
          <span className="font-mono text-[10px] uppercase tracking-[0.14em] text-text-3">
            Stage-B Gate / ONNX
          </span>
          <Pill tone="info">{`${stats.stageBWakeups} scored`}</Pill>
        </div>

        <div className="grid grid-cols-3 gap-2 text-[11px] font-mono tabular-nums">
          <div>
            <div className="text-text-3 text-[10px]">PASS / VETO</div>
            <div className="text-text-2">
              {stats.stageBWakeups - stats.stageBVetoed}/{stats.stageBVetoed}
            </div>
          </div>
          <div>
            <div className="text-text-3 text-[10px]">AVG P(WIN)</div>
            <div className="text-gold">
              {stats.avgPWin != null ? stats.avgPWin.toFixed(3) : "—"}
            </div>
          </div>
          <div>
            <div className="text-text-3 text-[10px]">MED LATENCY</div>
            <div className="text-info">
              {stats.medLatencyUs != null ? `${Math.round(stats.medLatencyUs)} µs` : "—"}
            </div>
          </div>
        </div>
        <div className="text-[10.5px] font-mono text-text-3 tabular-nums">
          Mean size multiplier:{" "}
          {stats.avgSizeMult != null ? `${stats.avgSizeMult.toFixed(2)}×` : "—"}
        </div>
      </Card>
      ) : null}

      {/* Card 3: Exit Engine Breakdown */}
      <Card className="p-4 space-y-2 border-border-soft bg-surface-card">
        <div className="flex items-center justify-between gap-2">
          <span className="font-mono text-[10px] uppercase tracking-[0.14em] text-text-3">
            Exit Engine Rules
          </span>
          <Pill tone={stats.totalExits > 0 ? "gold" : "default"}>
            {stats.totalExits} exits
          </Pill>
        </div>

        {stats.exitEntries.length === 0 ? (
          <div className="text-[11px] text-text-3 py-1">
            No deterministic exits recorded yet.
          </div>
        ) : (
          <div className="space-y-1.5">
            {stats.exitEntries.slice(0, 3).map(([rule, count]) => {
              const pct = (count / Math.max(1, stats.totalExits)) * 100;
              return (
                <div key={rule} className="space-y-0.5 text-[10.5px] font-mono">
                  <div className="flex items-center justify-between text-text-2">
                    <span className="truncate">{rule.replace(/_/g, " ")}</span>
                    <span className="tabular-nums text-text-3">{count}</span>
                  </div>
                  <div className="h-1 w-full rounded bg-surface-elev overflow-hidden">
                    <div
                      className="h-full bg-info"
                      style={{ width: `${pct}%` }}
                    />
                  </div>
                </div>
              );
            })}
          </div>
        )}
        {stats.breakevenLocks > 0 ? (
          <div className="text-[10px] font-mono text-gold">
            {stats.breakevenLocks} breakeven locks active
          </div>
        ) : null}
      </Card>

      {/* Card 4: Benchmark & Baselines */}
      <Card className="p-4 space-y-2.5 border-border-soft bg-surface-card">
        <div className="flex items-center justify-between gap-2">
          <span className="font-mono text-[10px] uppercase tracking-[0.14em] text-text-3">
            Realized & Baselines
          </span>
          <Pill
            tone={
              summary.realized_pnl_pct != null && summary.realized_pnl_pct > 0
                ? "gold"
                : summary.realized_pnl_pct != null && summary.realized_pnl_pct < 0
                  ? "danger"
                  : "default"
            }
          >
            realized {fmtPct(summary.realized_pnl_pct)}
          </Pill>
        </div>

        {baselineEntries.length > 0 ? (
          <div className="space-y-1 text-[11px] font-mono tabular-nums">
            {baselineEntries.map((b) => (
              <div key={b.key} className="flex items-center justify-between">
                <span className="text-text-3 truncate">{b.key.replace(/_/g, " ")}</span>
                <span className="text-text-2">{b.value}</span>
              </div>
            ))}
          </div>
        ) : (
          <div className="grid grid-cols-3 gap-2 text-[11px] font-mono tabular-nums">
            <div>
              <div className="text-text-3 text-[10px]">WIN RATE</div>
              <div className="text-text-2">
                {summary.win_rate != null ? `${(summary.win_rate * 100).toFixed(0)}%` : "—"}
              </div>
            </div>
            <div>
              <div className="text-text-3 text-[10px]">TRADES</div>
              <div className="text-text-2">{summary.n_trades ?? "—"}</div>
            </div>
            <div>
              <div className="text-text-3 text-[10px]">BARS</div>
              <div className="text-text-2">{summary.n_bars ?? "—"}</div>
            </div>
          </div>
        )}
      </Card>
    </div>
  );
}
