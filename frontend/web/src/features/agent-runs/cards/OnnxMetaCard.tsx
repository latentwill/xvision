// frontend/web/src/features/agent-runs/cards/OnnxMetaCard.tsx
import { formatDurationUs } from "../format-duration";
import { CausalFeatureSnapshotCard } from "./CausalFeatureSnapshotCard";

function asFiniteNum(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

function modelBaseName(path: string): string {
  const parts = path.split("/");
  return parts[parts.length - 1] || path;
}

export function OnnxMetaCard({
  attrs,
  durationUs,
}: {
  attrs: Record<string, unknown>;
  durationUs?: number | null;
}) {
  const pWin = asFiniteNum(attrs.p_win);
  const threshold = asFiniteNum(attrs.threshold) ?? 0.5;
  const sizeMult = asFiniteNum(attrs.size_mult);
  const vetoed = attrs.vetoed === true;
  const latencyUs = asFiniteNum(attrs.latency_us) ?? durationUs ?? null;
  const direction = typeof attrs.direction === "string" ? attrs.direction : null;
  const signalName = typeof attrs.signal_name === "string" ? attrs.signal_name : null;
  const path = typeof attrs.path === "string" ? attrs.path : null;
  const rationale = typeof attrs.rationale === "string" && attrs.rationale.trim() ? attrs.rationale : null;

  const pClamped = pWin != null ? Math.max(0, Math.min(1, pWin)) : null;
  const thrClamped = Math.max(0, Math.min(1, threshold));
  const thrX = thrClamped * 240;
  const pX = pClamped != null ? pClamped * 240 : null;
  const accent = vetoed ? "var(--danger)" : "#2dd4bf";

  return (
    <div data-testid="span-inspector-onnx-meta" className="text-[11px] font-mono space-y-2.5">
      {/* Header status strip */}
      <div className="flex flex-wrap items-center gap-1.5">
        <span
          className="px-1.5 py-0.5 rounded-sm text-[9px] font-semibold tracking-[0.14em]"
          style={{
            color: accent,
            background: vetoed ? "rgba(255,77,77,0.12)" : "rgba(45,212,191,0.14)",
            border: `1px solid ${vetoed ? "rgba(255,77,77,0.45)" : "rgba(45,212,191,0.45)"}`,
          }}
        >
          {vetoed ? "VETOED" : "TAKE"}
        </span>
        {direction ? (
          <span className="px-1.5 py-0.5 rounded-sm text-[9px] tracking-[0.12em] uppercase border border-border-soft text-text-2">
            {direction}
          </span>
        ) : null}
        {sizeMult != null ? (
          <span
            className="px-1.5 py-0.5 rounded-sm text-[9px] tabular-nums border border-border-soft"
            style={{ color: sizeMult > 0 ? "var(--gold)" : "var(--text-3)" }}
          >
            {sizeMult.toFixed(2)}× size
          </span>
        ) : null}
        {latencyUs != null ? (
          <span className="ml-auto text-[10px] text-text-3 tabular-nums">
            {formatDurationUs(latencyUs)}
          </span>
        ) : null}
      </div>

      {/* Inline SVG P(win) gauge */}
      {pWin != null ? (
        <div className="rounded border border-border-soft bg-bg/70 px-2.5 py-2">
          <div className="flex items-baseline justify-between text-[10px] mb-1 tabular-nums">
            <span className="text-text-3">
              P(win){" "}
              <span className="text-text font-semibold">{(pWin * 100).toFixed(1)}%</span>
            </span>
            <span className="text-text-3">
              threshold <span className="text-gold">{(threshold * 100).toFixed(1)}%</span>
            </span>
          </div>
          <svg
            viewBox="0 0 240 20"
            className="w-full h-5 block"
            aria-label={`ONNX probability ${Math.round(pWin * 100)} percent vs threshold ${Math.round(threshold * 100)} percent`}
          >
            {/* Veto zone */}
            <rect x={0} y={6} width={thrX} height={8} rx={2} fill="rgba(255,77,77,0.22)" />
            {/* Take zone */}
            <rect x={thrX} y={6} width={240 - thrX} height={8} rx={2} fill="rgba(0,230,118,0.18)" />
            {/* Threshold needle */}
            <line x1={thrX} y1={2} x2={thrX} y2={18} stroke="var(--warn)" strokeWidth={1.5} />
            {/* P(win) needle + glowing dot */}
            {pX != null ? (
              <>
                <line x1={pX} y1={3} x2={pX} y2={17} stroke={accent} strokeWidth={2} />
                <circle cx={pX} cy={10} r={3.5} fill={accent} stroke="#070809" strokeWidth={1} />
              </>
            ) : null}
          </svg>
        </div>
      ) : null}

      {/* Metadata rows */}
      <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1">
        {signalName ? (
          <>
            <dt className="text-text-3">signal</dt>
            <dd className="text-text break-all">{signalName}</dd>
          </>
        ) : null}
        {path ? (
          <>
            <dt className="text-text-3">model</dt>
            <dd className="text-text-2 break-all" title={path}>
              {modelBaseName(path)}
            </dd>
          </>
        ) : null}
      </dl>

      {rationale ? (
        <div className="border-l-2 border-border-strong pl-2 text-[11px] text-text-2 whitespace-pre-wrap break-words">
          {rationale}
        </div>
      ) : null}

      <CausalFeatureSnapshotCard features={attrs.features} />
    </div>
  );
}
