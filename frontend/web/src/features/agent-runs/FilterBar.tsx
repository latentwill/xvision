// frontend/web/src/features/agent-runs/FilterBar.tsx
import type { Dispatch, SetStateAction } from "react";
import { DecisionJump, type DecisionRef } from "./DecisionJump";
import { CATEGORY_STYLES, type SpanCategory } from "./span-colors";
import type { StatusFilter, TracePreset } from "./use-span-filter";

// QA round 7, F-7: the `supervisor` (SUPER) chip is removed — no
// operator workflow filtered on it. Supervisor-category spans
// (approval.*, sandbox.exec, supervisor.review, financial.eval,
// state.transition, recovery.attempt, skill.invoke, ipc.notification —
// see `span-colors.ts::categoryOf`) remain in the trace and are still
// queryable via the search input (`title:approval.request`,
// `kind:supervisor` in the URL/localStorage state).
// QA30: `decision` chip added between agent and model — operators
// want the three primary span kinds (decision / tool / model) first-class
// on the filter row.
const KIND_ORDER: SpanCategory[] = [
  "agent",
  "decision",
  "model",
  "tool",
  "broker",
  "artifact",
  "regime",
  "filter",
  "meta_onnx",
  "stage_b_veto",
  "exec_policy",
  "exit_engine",
];

const PRESET_OPTIONS: Array<{ value: TracePreset; label: string }> = [
  { value: "all", label: "All Bars" },
  { value: "actionable", label: "Actionable" },
  { value: "stage_b", label: "Stage-B Wakeups" },
  { value: "onnx_vetoes", label: "ONNX & Vetoes" },
  { value: "exits_fills", label: "Exits & Fills" },
  { value: "anomalies", label: "Anomalies" },
];

const STATUS_DEF: Array<{ k: StatusFilter; glyph: string; tint: string; bg: string; bd: string }> = [
  { k: "green", glyph: "✓", tint: "var(--gold)",   bg: "var(--gold-bg)",         bd: "var(--gold-soft)" },
  { k: "blue",  glyph: "▶", tint: "var(--info)",   bg: "rgba(111,143,184,0.14)", bd: "rgba(111,143,184,0.45)" },
  { k: "amber", glyph: "⚠", tint: "var(--warn)",   bg: "rgba(219,146,48,0.10)",  bd: "rgba(219,146,48,0.45)" },
  { k: "red",   glyph: "✕", tint: "var(--danger)", bg: "rgba(255,77,77,0.10)",   bd: "rgba(255,77,77,0.45)" },
];

export function FilterBar({
  query, setQuery,
  kinds, toggleKind,
  status, setStatus,
  decisionFilter, setDecisionFilter,
  decisions,
  total, filtered,
  preset,
  setPreset,
}: {
  query: string;
  setQuery: Dispatch<SetStateAction<string>> | ((v: string) => void);
  kinds: Set<SpanCategory>;
  toggleKind: (k: SpanCategory) => void;
  status: StatusFilter;
  setStatus: (s: StatusFilter) => void;
  decisionFilter: string;
  setDecisionFilter: (d: string) => void;
  decisions: DecisionRef[];
  total: number;
  filtered: number;
  preset?: TracePreset;
  setPreset?: (p: TracePreset) => void;
}) {
  return (
    <div
      className="h-9 px-2 flex items-center gap-2 shrink-0 overflow-x-auto overflow-y-hidden"
      style={{ borderBottom: "1px solid var(--border)", background: "var(--surface-elev)" }}
    >
      <div
        className="flex items-center gap-1.5 h-6 px-2 flex-1 min-w-[200px] max-w-[380px]"
        style={{ background: "var(--bg)", border: "1px solid var(--border)", borderRadius: 4 }}
      >
        <svg width="10" height="10" viewBox="0 0 16 16" fill="none" aria-hidden>
          <circle cx="7" cy="7" r="4.5" stroke="currentColor" strokeWidth="1.4" />
          <path d="M11 11l3.5 3.5" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" />
        </svg>
        <input
          value={query}
          onChange={(e) => (setQuery as (v: string) => void)(e.target.value)}
          placeholder='filter   title:agent.plan   model:gpt-5   tool:run_backtest'
          className="flex-1 bg-transparent text-[11px] font-mono text-text outline-none placeholder:text-text-4 min-w-0"
        />
        {query ? (
          <button
            type="button"
            onClick={() => (setQuery as (v: string) => void)("")}
            className="text-text-3 hover:text-text text-[10px] font-mono"
          >
            ×
          </button>
        ) : null}
      </div>

      <div className="flex items-center gap-0.5 shrink-0">
        {KIND_ORDER.map((k) => {
          const on = kinds.has(k);
          const style = CATEGORY_STYLES[k];
          return (
            <button
              type="button"
              key={k}
              onClick={() => toggleKind(k)}
              className="h-6 px-1.5 text-[10px] font-mono tracking-[0.14em] flex items-center gap-1"
              style={{
                background: on ? "var(--surface-card)" : "transparent",
                border: `1px solid ${on ? style.hex : "var(--border)"}`,
                color: on ? style.hex : "var(--text-3)",
                borderRadius: 4,
              }}
            >
              <span className="w-1.5 h-1.5 inline-block" style={{ background: style.hex, opacity: on ? 1 : 0.5 }} />
              {style.label}
            </button>
          );
        })}
      </div>

      <div className="w-px h-4 shrink-0" style={{ background: "var(--border)" }} />

      <div className="flex items-center gap-0.5 shrink-0">
        {STATUS_DEF.map((s) => {
          const on = status === s.k;
          return (
            <button
              type="button"
              key={s.k}
              onClick={() => setStatus(on ? "all" : s.k)}
              title={s.k.toUpperCase()}
              aria-label={`status: ${s.k}`}
              className="h-6 w-6 text-[10px] font-mono flex items-center justify-center"
              style={{
                background: on ? s.bg : "transparent",
                border: `1px solid ${on ? s.bd : "var(--border)"}`,
                color: on ? s.tint : "var(--text-3)",
                borderRadius: 4,
              }}
            >
              {s.glyph}
            </button>
          );
        })}
      </div>

      <div className="w-px h-4 shrink-0" style={{ background: "var(--border)" }} />

      <DecisionJump value={decisionFilter} onChange={setDecisionFilter} decisions={decisions} />

      {setPreset ? (
        <select
          aria-label="trace filter preset"
          data-testid="trace-filter-preset"
          value={preset ?? "all"}
          onChange={(e) => setPreset(e.target.value as TracePreset)}
          className="h-6 px-1.5 text-[10px] font-mono bg-bg text-text-2 rounded border border-border outline-none shrink-0"
        >
          {PRESET_OPTIONS.map((opt) => (
            <option key={opt.value} value={opt.value}>
              {opt.label}
            </option>
          ))}
        </select>
      ) : null}

      <div className="ml-auto text-[10px] font-mono text-text-3 tabular-nums pr-1 shrink-0 whitespace-nowrap">
        <span className="text-text">{filtered}</span>
        <span className="text-text-4">/</span>
        <span>{total}</span> spans
      </div>
    </div>
  );
}
