// frontend/web/src/features/agent-runs/cards/ExecutionPolicyCard.tsx
function asNum(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

export function ExecutionPolicyCard({
  attrs,
}: {
  attrs: Record<string, unknown>;
}) {
  const orderKind = typeof attrs.order_kind === "string" ? attrs.order_kind : "market";
  const postOnly = attrs.post_only === true;
  const fallbackToTaker = attrs.fallback_to_taker === true;
  const touched = attrs.touched === true;
  const limitPrice = asNum(attrs.limit_price);
  const feeBps = asNum(attrs.fee_bps_applied);
  const urgency = typeof attrs.urgency === "string" ? attrs.urgency : null;
  const asset = typeof attrs.asset === "string" ? attrs.asset : null;

  return (
    <div data-testid="span-inspector-execution-policy" className="text-[11px] font-mono space-y-2">
      <div className="flex flex-wrap items-center gap-1.5">
        <span
          className="px-1.5 py-0.5 rounded-sm text-[9px] font-semibold tracking-[0.14em] uppercase"
          style={{
            color: "#60a5fa",
            background: "rgba(96,165,250,0.12)",
            border: "1px solid rgba(96,165,250,0.45)",
          }}
        >
          {orderKind}
        </span>
        {postOnly ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] border border-border-soft text-gold">
            POST-ONLY
          </span>
        ) : null}
        {touched ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] border border-border-soft text-gold">
            LIMIT TOUCHED
          </span>
        ) : fallbackToTaker ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] border border-border-soft text-warn">
            TAKER FALLBACK
          </span>
        ) : null}
        {urgency ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] border border-border-soft text-text-2 uppercase">
            {urgency}
          </span>
        ) : null}
      </div>

      <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1">
        {asset ? (
          <>
            <dt className="text-text-3">asset</dt>
            <dd className="text-text">{asset}</dd>
          </>
        ) : null}
        {limitPrice != null ? (
          <>
            <dt className="text-text-3">limit px</dt>
            <dd className="text-text tabular-nums">{limitPrice.toFixed(4)}</dd>
          </>
        ) : null}
        {feeBps != null ? (
          <>
            <dt className="text-text-3">fee applied</dt>
            <dd className="text-text-2 tabular-nums">{feeBps.toFixed(2)} bps</dd>
          </>
        ) : null}
      </dl>
    </div>
  );
}
