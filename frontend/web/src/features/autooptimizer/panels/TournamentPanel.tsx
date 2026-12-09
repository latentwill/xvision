import { Link } from "react-router-dom";
import { Pill } from "@/components/primitives/Pill";
import { useTournamentContrasts } from "../api";

export function TournamentPanel({ cycleId }: { cycleId?: string }) {
  const q = useTournamentContrasts({ cycle_id: cycleId, limit: 25 });

  if (q.isPending) {
    return (
      <div className="rounded-md border border-border bg-surface-card p-5 text-[12px] text-text-3">
        Loading 3-lens tournament contrasts…
      </div>
    );
  }

  if (q.isError) {
    return (
      <div className="rounded-md border border-border bg-surface-card p-5 text-[12px] text-text-3">
        Tournament contrasts unavailable.
      </div>
    );
  }

  const rows = Array.isArray(q.data) ? q.data : [];

  return (
    <section
      data-testid="tournament-panel"
      className="rounded-md border border-border bg-surface-card p-5 space-y-3"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <div className="flex items-center gap-2">
            <h2 className="m-0 text-[15px] font-semibold tracking-tight text-text">
              3-Lens Tournament & Judge Contrasts
            </h2>
            <Pill tone="default">{rows.length} rounds</Pill>
          </div>
          <p className="m-0 mt-0.5 text-[12px] text-text-3">
            Borda-ranked candidate mutations evaluated across 3 judge personas with automatic JUDGE_MISMATCH tracking for DPO training.
          </p>
        </div>
      </div>

      {rows.length === 0 ? (
        <div className="rounded border border-border-soft bg-surface-elev/60 px-3 py-4 text-[12px] text-text-3">
          No tournament contrast snapshots persisted yet. Run an optimizer cycle to populate lens votes.
        </div>
      ) : (
        <div className="space-y-2.5">
          {rows.map((snap, idx) => (
            <div
              key={`${snap.cycle_id}-${snap.winner_hash}-${idx}`}
              className="rounded border border-border-soft bg-surface-elev/70 p-3 space-y-2"
            >
              <div className="flex flex-wrap items-center justify-between gap-2 text-[11.5px] font-mono">
                <div className="flex flex-wrap items-center gap-2">
                  <Pill tone={snap.gate_verdict === "pass" ? "gold" : "danger"}>
                    {snap.gate_verdict.toUpperCase()}
                  </Pill>
                  {snap.judge_mismatch ? (
                    <Pill tone="warn">JUDGE_MISMATCH</Pill>
                  ) : null}
                  {snap.map_elites_cell ? (
                    <Pill tone="info">{snap.map_elites_cell}</Pill>
                  ) : null}
                  <span className="text-text-2">
                    Winner #{snap.winner_index} (
                    <Link
                      to={`/optimizer/experiment/${encodeURIComponent(snap.winner_hash)}`}
                      className="text-info hover:underline"
                    >
                      {snap.winner_hash.slice(0, 8)}
                    </Link>
                    )
                  </span>
                </div>
                <div className="flex items-center gap-3 text-text-3 tabular-nums">
                  {snap.delta_day != null ? (
                    <span>Δday {snap.delta_day >= 0 ? "+" : ""}{snap.delta_day.toFixed(2)}</span>
                  ) : null}
                  {snap.delta_holdout != null ? (
                    <span>Δhold {snap.delta_holdout >= 0 ? "+" : ""}{snap.delta_holdout.toFixed(2)}</span>
                  ) : null}
                </div>
              </div>

              {snap.lens_votes.length > 0 ? (
                <div className="grid grid-cols-1 sm:grid-cols-3 gap-2 text-[11px] font-mono">
                  {snap.lens_votes.map((lv) => (
                    <div
                      key={lv.persona}
                      className="rounded border border-border bg-bg/60 px-2.5 py-1.5 flex items-center justify-between"
                    >
                      <span className="text-text-2 truncate">{lv.persona}</span>
                      <span className="text-text-3 tabular-nums">
                        top #{lv.top_candidate} · [{lv.ranking.join(">")}]
                      </span>
                    </div>
                  ))}
                </div>
              ) : null}
            </div>
          ))}
        </div>
      )}
    </section>
  );
}
