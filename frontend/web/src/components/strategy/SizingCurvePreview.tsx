import { useState } from "react";
import type { SizingCurve } from "@/api/strategies";

function evalSizingCurve(
  p: number,
  threshold: number,
  curve: SizingCurve,
): number {
  if (p < threshold) return 0;
  if (curve.kind === "step") {
    return curve.size_mult;
  }
  if (curve.kind === "linear") {
    const denom = Math.max(1e-6, 1 - threshold);
    const ratio = Math.min(1, Math.max(0, (p - threshold) / denom));
    return ratio * curve.max_size_mult;
  }
  const denom = Math.max(1e-6, curve.p_max - threshold);
  const ratio = Math.min(1, Math.max(0, (p - threshold) / denom));
  return curve.min_size_mult + ratio * (curve.max_size_mult - curve.min_size_mult);
}

export function SizingCurvePreview({
  threshold,
  curve,
}: {
  threshold: number;
  curve: SizingCurve;
}) {
  const [hoverP, setHoverP] = useState<number | null>(null);

  const w = 320;
  const h = 112;
  const padL = 28;
  const padR = 12;
  const padT = 12;
  const padB = 22;
  const plotW = w - padL - padR;
  const plotH = h - padT - padB;

  const maxY =
    curve.kind === "step"
      ? Math.max(1.2, curve.size_mult * 1.15)
      : Math.max(1.2, curve.max_size_mult * 1.15);

  const toX = (p: number) => padL + p * plotW;
  const toY = (mult: number) => padT + plotH - (mult / maxY) * plotH;

  const samples = 64;
  const pts: Array<[number, number]> = [];
  for (let i = 0; i <= samples; i++) {
    const p = i / samples;
    pts.push([toX(p), toY(evalSizingCurve(p, threshold, curve))]);
  }
  // Insert sharp step edge right around threshold so step/floor drop reads cleanly.
  const lineD = pts
    .map(([x, y], idx) => `${idx === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`)
    .join(" ");

  const thrX = toX(threshold);
  const areaD = `${lineD} L${toX(1).toFixed(1)},${toY(0).toFixed(1)} L${toX(0).toFixed(1)},${toY(0).toFixed(1)} Z`;

  const activeHoverMult =
    hoverP !== null ? evalSizingCurve(hoverP, threshold, curve) : null;

  return (
    <div
      data-testid="sizing-curve-preview"
      className="rounded border border-border-soft bg-bg/70 p-2.5 sm:col-span-2"
    >
      <div className="flex flex-wrap items-center justify-between gap-2 mb-1.5 text-[11px] font-mono">
        <span className="text-text-2">
          Sizing curve preview ({curve.kind})
        </span>
        <span className="text-text-3 tabular-nums">
          {hoverP !== null && activeHoverMult !== null
            ? `P(win)=${hoverP.toFixed(2)} → ${activeHoverMult === 0 ? "VETO (0.00×)" : `${activeHoverMult.toFixed(2)}×`}`
            : `Veto < ${threshold.toFixed(2)} · Max ${
                curve.kind === "step"
                  ? curve.size_mult.toFixed(2)
                  : curve.max_size_mult.toFixed(2)
              }×`}
        </span>
      </div>

      <svg
        viewBox={`0 0 ${w} ${h}`}
        className="w-full h-[108px] select-none overflow-visible"
        onMouseMove={(e) => {
          const rect = e.currentTarget.getBoundingClientRect();
          const relX = ((e.clientX - rect.left) / rect.width) * w;
          const clampedP = Math.min(1, Math.max(0, (relX - padL) / plotW));
          setHoverP(clampedP);
        }}
        onMouseLeave={() => setHoverP(null)}
      >
        {/* Veto zone background */}
        <rect
          x={padL}
          y={padT}
          width={Math.max(0, thrX - padL)}
          height={plotH}
          fill="rgba(255, 77, 77, 0.10)"
        />
        {/* Axes */}
        <line
          x1={padL}
          y1={padT + plotH}
          x2={padL + plotW}
          y2={padT + plotH}
          stroke="rgba(255,255,255,0.14)"
          strokeWidth={1}
        />
        <line
          x1={padL}
          y1={padT}
          x2={padL}
          y2={padT + plotH}
          stroke="rgba(255,255,255,0.14)"
          strokeWidth={1}
        />
        {/* 1.0x reference line */}
        <line
          x1={padL}
          y1={toY(1)}
          x2={padL + plotW}
          y2={toY(1)}
          stroke="rgba(255,255,255,0.08)"
          strokeDasharray="3 3"
          strokeWidth={1}
        />
        <text
          x={padL - 4}
          y={toY(1) + 3}
          textAnchor="end"
          fontSize={8.5}
          fill="rgba(255,255,255,0.45)"
          fontFamily="monospace"
        >
          1×
        </text>

        {/* Area & Curve */}
        <path d={areaD} fill="rgba(0, 230, 118, 0.10)" />
        <path
          d={lineD}
          fill="none"
          stroke="#00e676"
          strokeWidth={2}
          strokeLinejoin="round"
        />

        {/* Threshold hairline */}
        <line
          x1={thrX}
          y1={padT}
          x2={thrX}
          y2={padT + plotH}
          stroke="#ffb020"
          strokeDasharray="3 2"
          strokeWidth={1.25}
        />
        <text
          x={Math.min(padL + plotW - 18, thrX + 3)}
          y={padT + 9}
          fontSize={8.5}
          fill="#ffb020"
          fontFamily="monospace"
        >
          thr {threshold.toFixed(2)}
        </text>

        {/* X labels */}
        <text
          x={padL}
          y={h - 5}
          fontSize={8.5}
          fill="rgba(255,255,255,0.45)"
          fontFamily="monospace"
        >
          0.0
        </text>
        <text
          x={padL + plotW / 2}
          y={h - 5}
          textAnchor="middle"
          fontSize={8.5}
          fill="rgba(255,255,255,0.45)"
          fontFamily="monospace"
        >
          P(win) 0.5
        </text>
        <text
          x={padL + plotW}
          y={h - 5}
          textAnchor="end"
          fontSize={8.5}
          fill="rgba(255,255,255,0.45)"
          fontFamily="monospace"
        >
          1.0
        </text>

        {hoverP !== null && activeHoverMult !== null ? (
          <>
            <line
              x1={toX(hoverP)}
              y1={padT}
              x2={toX(hoverP)}
              y2={padT + plotH}
              stroke="rgba(95, 168, 255, 0.55)"
              strokeWidth={1}
            />
            <circle
              cx={toX(hoverP)}
              cy={toY(activeHoverMult)}
              r={3.5}
              fill={activeHoverMult === 0 ? "#ff4d4d" : "#00e676"}
              stroke="#070809"
              strokeWidth={1.5}
            />
          </>
        ) : null}
      </svg>
    </div>
  );
}
