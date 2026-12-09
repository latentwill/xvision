// frontend/web/src/features/agent-runs/cards/ExitEngineCard.tsx
function asNum(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

export function ExitEngineCard({
  attrs,
}: {
  attrs: Record<string, unknown>;
}) {
  const rule = typeof attrs.rule === "string" ? attrs.rule : "exit";
  const signalKind = typeof attrs.signal_kind === "string" ? attrs.signal_kind : "full_exit";
  const closeFraction = asNum(attrs.close_fraction);
  const triggerPrice = asNum(attrs.trigger_price);
  const fillPrice = asNum(attrs.fill_price);
  const qty = asNum(attrs.qty);
  const fee = asNum(attrs.fee);
  const pnl = asNum(attrs.pnl);
  const hwmPrice = asNum(attrs.hwm_price);
  const trailStopPrice = asNum(attrs.trail_stop_price);
  const breakevenActive = attrs.breakeven_active === true;
  const barsHeld = asNum(attrs.bars_held);
  const urgency = typeof attrs.urgency === "string" ? attrs.urgency : null;
  const asset = typeof attrs.asset === "string" ? attrs.asset : null;

  const isPartial = signalKind === "partial_exit";
  const pnlColor = pnl == null ? "var(--text-2)" : pnl > 0 ? "var(--gold)" : pnl < 0 ? "var(--danger)" : "var(--text-2)";

  return (
    <div data-testid="span-inspector-exit-engine" className="text-[11px] font-mono space-y-2">
      <div className="flex flex-wrap items-center gap-1.5">
        <span
          className="px-1.5 py-0.5 rounded-sm text-[9px] font-semibold tracking-[0.14em] uppercase"
          style={{
            color: "#fb7185",
            background: "rgba(251,113,133,0.12)",
            border: "1px solid rgba(251,113,133,0.45)",
          }}
        >
          {rule}
        </span>
        <span className="px-1.5 py-0.5 rounded-sm text-[9px] border border-border-soft text-text-2 uppercase">
          {isPartial && closeFraction != null
            ? `PARTIAL ${(closeFraction * 100).toFixed(0)}%`
            : signalKind.replace(/_/g, " ")}
        </span>
        {breakevenActive ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] border border-border-soft text-gold">
            BREAKEVEN ARMED
          </span>
        ) : null}
        {urgency ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] border border-border-soft text-text-3 uppercase">
            {urgency}
          </span>
        ) : null}
      </div>

      <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1 tabular-nums">
        {asset ? (
          <>
            <dt className="text-text-3">asset</dt>
            <dd className="text-text">{asset}</dd>
          </>
        ) : null}
        {triggerPrice != null || fillPrice != null ? (
          <>
            <dt className="text-text-3">trigger → fill</dt>
            <dd className="text-text">
              {triggerPrice != null ? triggerPrice.toFixed(4) : "—"} →{" "}
              {fillPrice != null ? fillPrice.toFixed(4) : "—"}
            </dd>
          </>
        ) : null}
        {hwmPrice != null ? (
          <>
            <dt className="text-text-3">hwm / trail</dt>
            <dd className="text-text-2">
              {hwmPrice.toFixed(4)}
              {trailStopPrice != null ? ` / ${trailStopPrice.toFixed(4)}` : ""}
            </dd>
          </>
        ) : null}
        {qty != null ? (
          <>
            <dt className="text-text-3">qty / fee</dt>
            <dd className="text-text-2">
              {qty.toFixed(6)}
              {fee != null ? ` / ${fee.toFixed(6)}` : ""}
            </dd>
          </>
        ) : null}
        {barsHeld != null ? (
          <>
            <dt className="text-text-3">bars held</dt>
            <dd className="text-text-2">{barsHeld}</dd>
          </>
        ) : null}
        {pnl != null ? (
          <>
            <dt className="text-text-3">realized pnl</dt>
            <dd className="font-semibold" style={{ color: pnlColor }}>
              {pnl >= 0 ? `+$${pnl.toFixed(2)}` : `-$${Math.abs(pnl).toFixed(2)}`}
            </dd>
          </>
        ) : null}
      </dl>
    </div>
  );
}
