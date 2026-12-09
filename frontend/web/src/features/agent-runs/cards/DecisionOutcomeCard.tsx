// frontend/web/src/features/agent-runs/cards/DecisionOutcomeCard.tsx
import { useMemo } from "react";
import type { RunSpan } from "@/api/types-agent-runs";

function parseEventPayload(raw: unknown): Record<string, unknown> | null {
  if (!raw) return null;
  if (typeof raw === "object" && !Array.isArray(raw)) return raw as Record<string, unknown>;
  if (typeof raw === "string") {
    try {
      const parsed: unknown = JSON.parse(raw);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        return parsed as Record<string, unknown>;
      }
    } catch {
      return null;
    }
  }
  return null;
}

export function DecisionOutcomeCard({
  decisionSpan,
  allSpans,
}: {
  decisionSpan: RunSpan;
  allSpans?: RunSpan[];
}) {
  const completion = useMemo(() => {
    if (!allSpans || allSpans.length === 0) return null;
    const match = allSpans.find(
      (s) =>
        s.kind === "engine.event" &&
        s.attributes?.engine_event_kind === "decision_completed" &&
        (s.parent_span_id === decisionSpan.span_id ||
          (decisionSpan.decision_idx != null && s.decision_idx === decisionSpan.decision_idx)),
    );
    return match ? parseEventPayload(match.attributes?.engine_event_payload) : null;
  }, [allSpans, decisionSpan.decision_idx, decisionSpan.span_id]);

  if (!completion) return null;

  const action = typeof completion.action === "string" ? completion.action : null;
  const positionPost = typeof completion.position_post === "number" ? completion.position_post : null;
  const realizedPnl = typeof completion.realized_pnl === "number" ? completion.realized_pnl : null;
  const fillPrice = typeof completion.fill_price === "number" ? completion.fill_price : null;

  return (
    <div
      data-testid="decision-outcome-card"
      className="mt-2 pt-2 border-t border-border-soft text-[11px] font-mono"
    >
      <div className="text-[9px] tracking-[0.16em] text-text-3 uppercase mb-1">OUTCOME</div>
      <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1 tabular-nums">
        {action ? (
          <>
            <dt className="text-text-3">action</dt>
            <dd className="text-gold uppercase">{action}</dd>
          </>
        ) : null}
        {fillPrice != null ? (
          <>
            <dt className="text-text-3">fill px</dt>
            <dd className="text-text">{fillPrice.toFixed(4)}</dd>
          </>
        ) : null}
        {positionPost != null ? (
          <>
            <dt className="text-text-3">position post</dt>
            <dd className="text-text">{positionPost.toFixed(6)}</dd>
          </>
        ) : null}
        {realizedPnl != null ? (
          <>
            <dt className="text-text-3">realized pnl</dt>
            <dd style={{ color: realizedPnl > 0 ? "var(--gold)" : realizedPnl < 0 ? "var(--danger)" : "var(--text-2)" }}>
              {realizedPnl >= 0 ? `+$${realizedPnl.toFixed(2)}` : `-$${Math.abs(realizedPnl).toFixed(2)}`}
            </dd>
          </>
        ) : null}
      </dl>
    </div>
  );
}
