// frontend/web/src/features/agent-runs/cards/CausalFeatureSnapshotCard.tsx
import { useMemo, useState } from "react";

function formatFeatureValue(v: unknown): { text: string; tone: string } {
  if (typeof v === "number" && Number.isFinite(v)) {
    const abs = Math.abs(v);
    const formatted =
      abs === 0 ? "0" : abs < 0.001 ? v.toExponential(2) : abs >= 1000 ? v.toFixed(1) : v.toFixed(4);
    const tone = v > 0 ? "var(--gold)" : v < 0 ? "var(--danger)" : "var(--text-2)";
    return { text: formatted, tone };
  }
  if (typeof v === "boolean") {
    return { text: v ? "true" : "false", tone: v ? "var(--gold)" : "var(--text-3)" };
  }
  if (typeof v === "string") {
    return { text: v, tone: "var(--text)" };
  }
  return { text: JSON.stringify(v), tone: "var(--text-2)" };
}

export function CausalFeatureSnapshotCard({
  features,
  title = "CAUSAL FEATURES",
}: {
  features: unknown;
  title?: string;
}) {
  const [expanded, setExpanded] = useState(false);

  const entries = useMemo(() => {
    if (!features || typeof features !== "object" || Array.isArray(features)) return [];
    return Object.entries(features as Record<string, unknown>).sort(([a], [b]) => a.localeCompare(b));
  }, [features]);

  if (entries.length === 0) return null;

  const limit = 8;
  const visible = expanded ? entries : entries.slice(0, limit);
  const hiddenCount = entries.length - limit;

  return (
    <div
      data-testid="causal-feature-snapshot"
      className="mt-2.5 rounded border border-border-soft bg-bg/70 p-2"
    >
      <div className="flex items-center justify-between gap-2 mb-1.5">
        <span className="text-[9px] font-mono tracking-[0.16em] text-text-3 uppercase">
          {title} ({entries.length})
        </span>
        {hiddenCount > 0 ? (
          <button
            type="button"
            onClick={() => setExpanded((v) => !v)}
            className="text-[10px] font-mono text-gold hover:underline"
          >
            {expanded ? "collapse" : `+${hiddenCount} more`}
          </button>
        ) : null}
      </div>
      <div className="grid grid-cols-2 gap-x-3 gap-y-1 text-[10px] font-mono tabular-nums">
        {visible.map(([key, val]) => {
          const { text, tone } = formatFeatureValue(val);
          return (
            <div
              key={key}
              className="flex items-baseline justify-between gap-2 border-b border-border-soft/60 pb-0.5 min-w-0"
            >
              <span className="text-text-3 truncate" title={key}>
                {key}
              </span>
              <span className="shrink-0" style={{ color: tone }}>
                {text}
              </span>
            </div>
          );
        })}
      </div>
    </div>
  );
}
