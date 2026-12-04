import { useSyncExternalStore } from "react";
import { type CycleProgressEvent } from "../api";

const SSE_EVENT_NAMES = [
  "cycle_started",
  "parent_selected",
  "mutation_proposed",
  "no_candidate",
  "mutation_gated",
  // Three-way gate outcomes emitted by event_kind() in autooptimizer_labels.rs:
  "mutation_gated_passed",
  "mutation_gated_suspect",
  "mutation_gated_dropped",
  "honesty_check_run",
  "judge_finding",
  "cycle_finished",
  "lagged",
] as const;

export type EventRow = CycleProgressEvent & { _row_id: number };

let nextRowId = 1;

function parseJsonObject(raw: string): Record<string, unknown> | null {
  try {
    const parsed = JSON.parse(raw) as unknown;
    return isRecord(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function stringValue(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function parseSsePayload(raw: unknown, fallbackKind: string): CycleProgressEvent | null {
  if (typeof raw !== "string" || raw.trim() === "") return null;
  const parsed = parseJsonObject(raw);
  if (!parsed) return null;
  if (typeof parsed.dropped === "number") return { event_type: "lagged" };

  const data = isRecord(parsed.data) ? parsed.data : parsed;
  const kind =
    stringValue(data.event_type) ??
    stringValue(data.type) ??
    stringValue(parsed.kind) ??
    fallbackKind;
  if (kind === "message") return null;
  return {
    ...data,
    event_type: kind,
    kind,
    display_label: stringValue(parsed.display_label) ?? stringValue(data.display_label),
    ts: stringValue(data.ts) ?? new Date().toISOString(),
    cycle_id: stringValue(data.cycle_id),
    bundle_hash: stringValue(data.bundle_hash),
    parent_hash: stringValue(data.parent_hash),
    child_hash: stringValue(data.child_hash),
  };
}

// ─── Shared single-connection store ───────────────────────────────────────────
// Every consumer (home headline, console, launch panel, river, the live-activity
// hook) reads the SAME EventSource. Opening one connection per component would
// fan out to half a dozen SSE sockets on the optimizer page and let consumers
// derive divergent running state from independently-buffered events. The store
// keeps one buffer so every surface agrees, and refcounts the connection so it
// closes when the last consumer unmounts.

interface StreamSnapshot {
  events: EventRow[];
  connected: boolean;
  isRunning: boolean;
  activeCycleId: string | null;
}
const empty: StreamSnapshot = { events: [], connected: false, isRunning: false, activeCycleId: null };
let snapshot = empty;
let source: EventSource | null = null;
const listeners = new Set<() => void>();

function notify() {
  for (const l of listeners) l();
}

function appendEvent(event: CycleProgressEvent) {
  if (event.event_type === "lagged") {
    snapshot = { ...empty, connected: snapshot.connected };
    notify();
    return;
  }
  const row: EventRow = { ...event, _row_id: nextRowId++ };
  const events = snapshot.events;
  const kind = row.event_type;
  const started = kind === "cycle_started";
  const finished = kind === "cycle_finished" && (!row.cycle_id || row.cycle_id === snapshot.activeCycleId);
  // Keep lifecycle evidence independent of the bounded display history.
  const next = events.length >= 200 ? events.slice(1) : events.slice();
  next.push(row);
  snapshot = {
    events: next,
    connected: snapshot.connected,
    isRunning: started || (!finished && snapshot.isRunning),
    activeCycleId: started ? row.cycle_id ?? null : finished ? null : snapshot.activeCycleId,
  };
  notify();
}

function openSource() {
  if (source) return;
  const es = new EventSource("/api/autooptimizer/events");
  source = es;
  const handleMessage = (ev: Event) => {
    if (es !== source) return;
    const event = parseSsePayload((ev as MessageEvent).data, ev.type);
    if (event) appendEvent(event);
  };
  es.addEventListener("open", () => {
    if (es !== source) return;
    snapshot = { ...snapshot, connected: true };
    notify();
  });
  es.addEventListener("message", handleMessage);
  for (const name of SSE_EVENT_NAMES) es.addEventListener(name, handleMessage);
  es.addEventListener("error", () => {
    if (es !== source) return;
    // Live frames have no replay id. A terminal event may be missed while
    // disconnected; let status/persisted telemetry establish activity anew.
    snapshot = empty;
    notify();
  });
}

function closeSource() {
  source?.close();
  source = null;
  snapshot = empty;
}

function subscribe(cb: () => void): () => void {
  listeners.add(cb);
  openSource();
  return () => {
    listeners.delete(cb);
    if (!listeners.size) closeSource();
  };
}

const getSnapshot = () => snapshot;
export function useCycleEventStream(): StreamSnapshot {
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}
