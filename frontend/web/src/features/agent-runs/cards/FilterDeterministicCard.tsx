// frontend/web/src/features/agent-runs/cards/FilterDeterministicCard.tsx
export function FilterDeterministicCard({
  attrs,
}: {
  attrs: Record<string, unknown>;
}) {
  const action = typeof attrs.action === "string" ? attrs.action : null;
  const asset = typeof attrs.asset === "string" ? attrs.asset : null;
  const justification = typeof attrs.justification === "string" && attrs.justification.trim()
    ? attrs.justification
    : null;
  const entryTriggered = Array.isArray(attrs.entry_triggered)
    ? attrs.entry_triggered.filter((x): x is string => typeof x === "string")
    : [];
  const exitTriggered = Array.isArray(attrs.exit_triggered)
    ? attrs.exit_triggered.filter((x): x is string => typeof x === "string")
    : attrs.exit_triggered === true
      ? ["exit triggered"]
      : [];

  const actionTone =
    action === "open_long" || action === "buy"
      ? "var(--gold)"
      : action === "open_short" || action === "sell"
        ? "var(--danger)"
        : "var(--text-2)";

  return (
    <div data-testid="span-inspector-filter-det" className="text-[11px] font-mono space-y-2">
      <div className="flex flex-wrap items-center gap-1.5">
        {action ? (
          <span
            className="px-1.5 py-0.5 rounded-sm text-[9px] font-semibold tracking-[0.14em] uppercase border"
            style={{
              color: actionTone,
              borderColor: "var(--border-strong)",
              background: "rgba(52,211,153,0.1)",
            }}
          >
            {action}
          </span>
        ) : null}
        {asset ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] border border-border-soft text-text-2">
            {asset}
          </span>
        ) : null}
      </div>

      {entryTriggered.length > 0 ? (
        <div>
          <div className="text-[9px] tracking-[0.16em] text-text-3 uppercase mb-1">
            ENTRY RULES FIRED
          </div>
          <div className="flex flex-wrap gap-1">
            {entryTriggered.map((sig) => (
              <span
                key={sig}
                className="px-1.5 py-0.5 rounded-sm text-[10px] border border-border-soft bg-bg text-gold"
              >
                {sig}
              </span>
            ))}
          </div>
        </div>
      ) : null}

      {exitTriggered.length > 0 ? (
        <div>
          <div className="text-[9px] tracking-[0.16em] text-text-3 uppercase mb-1">
            EXIT RULES FIRED
          </div>
          <div className="flex flex-wrap gap-1">
            {exitTriggered.map((sig) => (
              <span
                key={sig}
                className="px-1.5 py-0.5 rounded-sm text-[10px] border border-border-soft bg-bg text-warn"
              >
                {sig}
              </span>
            ))}
          </div>
        </div>
      ) : null}

      {justification ? (
        <div className="border-l-2 border-border-strong pl-2 text-[11px] text-text-2 whitespace-pre-wrap break-words">
          {justification}
        </div>
      ) : null}
    </div>
  );
}
