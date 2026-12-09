// frontend/web/src/features/agent-runs/cards/DecisionPipelineStepper.tsx
import { useMemo } from "react";
import type { RunSpan, SpanKind } from "@/api/types-agent-runs";
import { formatDurationUs, spanDurationUs } from "../format-duration";
import { spanColorForSpan, withAlpha } from "../span-colors";

const STAGE_ORDER: readonly SpanKind[] = [
  "regime.eval",
  "filter.deterministic",
  "filter.eval",
  "meta.onnx",
  "stage_b.veto",
  "decision.model",
  "model.call",
  "risk.gate",
  "execution.policy",
  "broker.call",
  "exit.engine",
];

function rankKind(kind: SpanKind): number {
  const idx = STAGE_ORDER.indexOf(kind);
  return idx === -1 ? 99 : idx;
}

export function DecisionPipelineStepper({
  decisionSpan,
  allSpans,
  onSelectSpan,
}: {
  decisionSpan: RunSpan;
  allSpans: RunSpan[];
  onSelectSpan?: (spanId: string) => void;
}) {
  const stages = useMemo(() => {
    const decisionIdx = decisionSpan.decision_idx;
    const related = allSpans.filter((s) => {
      if (s.span_id === decisionSpan.span_id) return false;
      if (s.kind === "engine.event" || s.kind === "state.transition") return false;
      if (s.parent_span_id === decisionSpan.span_id) return true;
      return decisionIdx != null && s.decision_idx === decisionIdx && STAGE_ORDER.includes(s.kind);
    });
    const dedup = new Map<string, RunSpan>();
    for (const s of related) dedup.set(s.span_id, s);
    return [...dedup.values()].sort((a, b) => {
      const rankDiff = rankKind(a.kind) - rankKind(b.kind);
      if (rankDiff !== 0) return rankDiff;
      return new Date(a.started_at).getTime() - new Date(b.started_at).getTime();
    });
  }, [allSpans, decisionSpan.decision_idx, decisionSpan.span_id]);

  if (stages.length === 0) return null;

  return (
    <div
      data-testid="decision-pipeline-stepper"
      className="mb-3 rounded border border-border bg-surface-elev/60 p-2"
    >
      <div className="text-[9px] font-mono tracking-[0.18em] text-text-3 uppercase mb-1.5">
        PIPELINE STAGES ({stages.length})
      </div>
      <div className="flex flex-wrap items-center gap-1">
        {stages.map((stage, i) => {
          const style = spanColorForSpan(stage);
          const dur = formatDurationUs(spanDurationUs(stage));
          const isError = stage.status === "error";
          return (
            <div key={stage.span_id} className="inline-flex items-center gap-1">
              {i > 0 ? <span className="text-text-4 text-[10px]">›</span> : null}
              <button
                type="button"
                onClick={() => onSelectSpan?.(stage.span_id)}
                title={`${stage.kind} · ${stage.name} (${dur})`}
                className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-sm text-[10px] font-mono hover:brightness-125 transition"
                style={{
                  color: style.hex,
                  background: withAlpha(style.hex, 0.1),
                  border: `1px solid ${isError ? "var(--danger)" : withAlpha(style.hex, 0.4)}`,
                }}
              >
                <span
                  className="w-1.5 h-1.5 rounded-full"
                  style={{ background: isError ? "var(--danger)" : style.hex }}
                />
                <span>{style.label}</span>
                <span className="text-text-3 tabular-nums">{dur}</span>
              </button>
            </div>
          );
        })}
      </div>
    </div>
  );
}
