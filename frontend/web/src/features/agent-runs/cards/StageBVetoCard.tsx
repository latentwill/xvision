// frontend/web/src/features/agent-runs/cards/StageBVetoCard.tsx
import { formatDurationUs } from "../format-duration";
import { CausalFeatureSnapshotCard } from "./CausalFeatureSnapshotCard";

function asNum(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

export function StageBVetoCard({
  attrs,
  durationUs,
}: {
  attrs: Record<string, unknown>;
  durationUs?: number | null;
}) {
  const vetoed = attrs.vetoed === true;
  const action = typeof attrs.action === "string" ? attrs.action : vetoed ? "hold" : "take";
  const sizeMult = asNum(attrs.size_mult);
  const direction = typeof attrs.direction === "string" ? attrs.direction : null;
  const signalName = typeof attrs.signal_name === "string" ? attrs.signal_name : null;
  const model = typeof attrs.model === "string" ? attrs.model : null;
  const tokensIn = asNum(attrs.input_tokens);
  const tokensOut = asNum(attrs.output_tokens);
  const latencyUs = asNum(attrs.latency_us) ?? durationUs ?? null;
  const parseFallback = attrs.parse_fallback === true;
  const rationale = typeof attrs.rationale === "string" && attrs.rationale.trim() ? attrs.rationale : null;
  const accent = vetoed ? "var(--danger)" : "var(--gold)";

  return (
    <div data-testid="span-inspector-stage-b-veto" className="text-[11px] font-mono space-y-2.5">
      <div className="flex flex-wrap items-center gap-1.5">
        <span
          className="px-1.5 py-0.5 rounded-sm text-[9px] font-semibold tracking-[0.14em]"
          style={{
            color: accent,
            background: vetoed ? "rgba(255,77,77,0.12)" : "rgba(0,230,118,0.12)",
            border: `1px solid ${vetoed ? "rgba(255,77,77,0.45)" : "rgba(0,230,118,0.45)"}`,
          }}
        >
          {vetoed ? "VETOED" : `APPROVED · ${action.toUpperCase()}`}
        </span>
        {direction ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] uppercase border border-border-soft text-text-2">
            {direction}
          </span>
        ) : null}
        {sizeMult != null ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] tabular-nums border border-border-soft text-gold">
            {sizeMult.toFixed(2)}× size
          </span>
        ) : null}
        {parseFallback ? (
          <span
            className="px-1.5 py-0.5 rounded-sm text-[9px] tracking-[0.12em]"
            style={{
              color: "var(--warn)",
              background: "rgba(255,176,32,0.12)",
              border: "1px solid rgba(255,176,32,0.45)",
            }}
          >
            PARSE FALLBACK
          </span>
        ) : null}
        {latencyUs != null ? (
          <span className="ml-auto text-[10px] text-text-3 tabular-nums">
            {formatDurationUs(latencyUs)}
          </span>
        ) : null}
      </div>

      <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1">
        {signalName ? (
          <>
            <dt className="text-text-3">signal</dt>
            <dd className="text-text break-all">{signalName}</dd>
          </>
        ) : null}
        {model ? (
          <>
            <dt className="text-text-3">model</dt>
            <dd className="text-gold break-all">{model}</dd>
          </>
        ) : null}
        {tokensIn != null || tokensOut != null ? (
          <>
            <dt className="text-text-3">tokens</dt>
            <dd className="text-text-2 tabular-nums">
              {tokensIn ?? 0} in / {tokensOut ?? 0} out
            </dd>
          </>
        ) : null}
      </dl>

      {rationale ? (
        <div className="border-l-2 border-border-strong pl-2 text-[11px] text-text whitespace-pre-wrap break-words">
          {rationale}
        </div>
      ) : null}

      <CausalFeatureSnapshotCard features={attrs.features} />
    </div>
  );
}
