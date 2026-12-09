// frontend/web/src/features/agent-runs/cards/RegimeEvalCard.tsx
const REGIME_TONES: Record<string, string> = {
  trending: "#00e676",
  trend: "#00e676",
  ranging: "#5fa8ff",
  chop: "#5fa8ff",
  volatile: "#ff4d4d",
  crisis: "#ff4d4d",
  quiet: "#9aa3b2",
};

function toneForRegime(name: string): string {
  const key = name.toLowerCase();
  for (const [prefix, hex] of Object.entries(REGIME_TONES)) {
    if (key.includes(prefix)) return hex;
  }
  return "#c084fc";
}

export function RegimeEvalCard({
  attrs,
}: {
  attrs: Record<string, unknown>;
}) {
  const from = typeof attrs.from === "string" ? attrs.from : null;
  const to = typeof attrs.to === "string" ? attrs.to : typeof attrs.regime === "string" ? attrs.regime : null;
  const asset = typeof attrs.asset === "string" ? attrs.asset : null;
  const confidence =
    typeof attrs.confidence === "number" && Number.isFinite(attrs.confidence) ? attrs.confidence : null;

  return (
    <div data-testid="span-inspector-regime-eval" className="text-[11px] font-mono space-y-2">
      <div className="flex flex-wrap items-center gap-2">
        {from ? (
          <span
            className="px-1.5 py-0.5 rounded-sm text-[10px] border"
            style={{
              color: toneForRegime(from),
              borderColor: "var(--border-strong)",
              background: "rgba(255,255,255,0.03)",
            }}
          >
            {from}
          </span>
        ) : null}
        {from && to ? <span className="text-text-3">→</span> : null}
        {to ? (
          <span
            className="px-1.5 py-0.5 rounded-sm text-[10px] font-semibold border"
            style={{
              color: toneForRegime(to),
              borderColor: toneForRegime(to),
              background: "rgba(192,132,252,0.12)",
            }}
          >
            {to}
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
        {confidence != null ? (
          <>
            <dt className="text-text-3">confidence</dt>
            <dd className="text-text tabular-nums">{(confidence * 100).toFixed(1)}%</dd>
          </>
        ) : null}
      </dl>
    </div>
  );
}
