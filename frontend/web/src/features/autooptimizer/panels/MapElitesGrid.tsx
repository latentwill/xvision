import { useState } from "react";
import { Link } from "react-router-dom";
import { Pill } from "@/components/primitives/Pill";
import { useMapElitesArchive, type MapElitesCellDto } from "../api";

const FREQ_LABELS: Record<string, string> = {
  low: "Low Freq (<=4/win)",
  medium: "Medium Freq (5–15)",
  high: "High Freq (>15)",
};

const REGIME_LABELS: Record<string, string> = {
  all_weather: "All-Weather",
  trend_capture: "Trend Capture",
  defensive: "Defensive",
  opportunistic: "Opportunistic",
};

function cellIntensityStyle(cell: MapElitesCellDto, maxFitness: number) {
  if (!cell.bundle_hash || cell.fitness == null) {
    return {
      background: "var(--surface-elev)",
      borderColor: "var(--border-soft)",
    };
  }
  const ratio =
    maxFitness > 0
      ? Math.min(1, Math.max(0.15, cell.fitness / maxFitness))
      : 0.35;
  return {
    background: `rgba(0, 230, 118, ${(0.07 + ratio * 0.24).toFixed(3)})`,
    borderColor: `rgba(0, 230, 118, ${(0.25 + ratio * 0.45).toFixed(3)})`,
  };
}

export function MapElitesGrid({
  rootBundleHash,
}: {
  rootBundleHash?: string;
}) {
  const q = useMapElitesArchive(rootBundleHash);
  const [selected, setSelected] = useState<MapElitesCellDto | null>(null);

  if (q.isPending) {
    return (
      <div className="rounded-md border border-border bg-surface-card p-5 text-[12px] text-text-3">
        Loading MAP-Elites niche archive…
      </div>
    );
  }

  if (q.isError || !q.data || !Array.isArray(q.data.cells)) {
    return (
      <div className="rounded-md border border-border bg-surface-card p-5 text-[12px] text-text-3">
        MAP-Elites archive unavailable.
      </div>
    );
  }

  const archive = q.data;
  const cells = archive.cells;
  const tradeFreqs = Array.isArray(archive.trade_frequencies)
    ? archive.trade_frequencies
    : ["low", "medium", "high"];
  const regimeProfs = Array.isArray(archive.regime_profiles)
    ? archive.regime_profiles
    : ["all_weather", "trend_capture", "defensive", "opportunistic"];
  const maxFitness = cells.reduce(
    (max, c) => (c.fitness != null && c.fitness > max ? c.fitness : max),
    0,
  );
  const cellMap = new Map(
    cells.map((c) => [`${c.trade_frequency}:${c.regime_profile}`, c]),
  );

  return (
    <section
      data-testid="map-elites-grid"
      className="rounded-md border border-border bg-surface-card p-5 space-y-4"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <div className="flex items-center gap-2">
            <h2 className="m-0 text-[15px] font-semibold tracking-tight text-text">
              MAP-Elites Behavioral Archive
            </h2>
            <Pill tone={archive.occupied_cells > 0 ? "gold" : "default"}>
              {archive.occupied_cells} / {archive.total_cells} niches filled
            </Pill>
          </div>
          <p className="m-0 mt-0.5 text-[12px] text-text-3">
            Preserves best strategy elite per (trade frequency × regime profile) cell instead of collapsing to one winner.
          </p>
        </div>
      </div>

      <div className="overflow-x-auto xvn-scroll">
        <div className="min-w-[540px] space-y-2">
          <div className="grid grid-cols-5 gap-2 text-[10.5px] font-mono uppercase tracking-wider text-text-3">
            <div />
            {regimeProfs.map((rp) => (
              <div key={rp} className="px-2">
                {REGIME_LABELS[rp] ?? rp}
              </div>
            ))}
          </div>

          {tradeFreqs.map((tf) => (
            <div key={tf} className="grid grid-cols-5 gap-2 items-stretch">
              <div className="flex items-center text-[11px] font-mono text-text-2 pr-2">
                {FREQ_LABELS[tf] ?? tf}
              </div>
              {regimeProfs.map((rp) => {
                const cell = cellMap.get(`${tf}:${rp}`) ?? {
                  trade_frequency: tf,
                  regime_profile: rp,
                  bundle_hash: null,
                  root_bundle_hash: null,
                  fitness: null,
                  trimmed_mean_net_return_pct: null,
                  sortino: null,
                  calmar: null,
                  profitable_fraction: null,
                  mean_trades_per_window: null,
                  window_count: 0,
                  updated_at: null,
                };
                const isSel =
                  selected?.trade_frequency === tf &&
                  selected?.regime_profile === rp;
                return (
                  <button
                    key={`${tf}:${rp}`}
                    type="button"
                    disabled={!cell.bundle_hash}
                    onClick={() =>
                      setSelected(isSel ? null : cell)
                    }
                    style={cellIntensityStyle(cell, maxFitness)}
                    className={`rounded border p-2.5 text-left transition-all disabled:opacity-50 disabled:cursor-default ${
                      isSel ? "ring-1 ring-gold" : "hover:brightness-110"
                    }`}
                  >
                    {cell.bundle_hash ? (
                      <div className="space-y-1 font-mono">
                        <div className="flex items-center justify-between text-[11px]">
                          <span className="text-gold font-semibold tabular-nums">
                            {cell.fitness?.toFixed(2) ?? "—"}
                          </span>
                          <span className="text-[10px] text-text-3">
                            {cell.window_count}w
                          </span>
                        </div>
                        <div className="text-[10px] text-text-2 tabular-nums">
                          {cell.trimmed_mean_net_return_pct != null
                            ? `${cell.trimmed_mean_net_return_pct >= 0 ? "+" : ""}${cell.trimmed_mean_net_return_pct.toFixed(1)}%`
                            : "—"}
                          {cell.sortino != null ? ` · SR ${cell.sortino.toFixed(2)}` : ""}
                        </div>
                        <div className="text-[9.5px] text-text-3 truncate">
                          {cell.bundle_hash.slice(0, 10)}…
                        </div>
                      </div>
                    ) : (
                      <div className="text-[10.5px] font-mono text-text-4 py-2 text-center">
                        empty
                      </div>
                    )}
                  </button>
                );
              })}
            </div>
          ))}
        </div>
      </div>

      {selected?.bundle_hash ? (
        <div className="rounded border border-gold/40 bg-bg/70 p-3 flex flex-wrap items-center justify-between gap-3 text-[12px] font-mono">
          <div className="space-y-1">
            <div className="text-text font-semibold">
              Niche: {FREQ_LABELS[selected.trade_frequency] ?? selected.trade_frequency} ×{" "}
              {REGIME_LABELS[selected.regime_profile] ?? selected.regime_profile}
            </div>
            <div className="text-text-2 tabular-nums text-[11px]">
              Fitness {selected.fitness?.toFixed(3)} · Sortino{" "}
              {selected.sortino?.toFixed(2) ?? "—"} · Calmar{" "}
              {selected.calmar?.toFixed(2) ?? "—"} · Profitable windows{" "}
              {selected.profitable_fraction != null
                ? `${(selected.profitable_fraction * 100).toFixed(0)}%`
                : "—"}
            </div>
          </div>
          <Link
            to={`/optimizer/experiment/${encodeURIComponent(selected.bundle_hash)}`}
            className="rounded border border-gold/50 bg-gold/[0.08] px-3 py-1 text-[11.5px] text-gold hover:bg-gold/[0.15]"
          >
            Inspect elite {selected.bundle_hash.slice(0, 8)} →
          </Link>
        </div>
      ) : null}
    </section>
  );
}
