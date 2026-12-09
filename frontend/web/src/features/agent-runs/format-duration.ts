// frontend/web/src/features/agent-runs/format-duration.ts
import type { RunSpan } from "@/api/types-agent-runs";

/**
 * Compute span duration in microseconds.
 * Prefers backend-recorded `duration_us` (sub-millisecond accurate for ONNX /
 * deterministic filter / execution policy spans) and falls back to ISO timestamps.
 */
export function spanDurationUs(
  span: Pick<RunSpan, "started_at" | "finished_at" | "duration_us">,
): number | null {
  if (typeof span.duration_us === "number" && Number.isFinite(span.duration_us) && span.duration_us >= 0) {
    return span.duration_us;
  }
  if (!span.finished_at) return null;
  const startMs = new Date(span.started_at).getTime();
  const endMs = new Date(span.finished_at).getTime();
  if (!Number.isFinite(startMs) || !Number.isFinite(endMs)) return null;
  return Math.max(0, (endMs - startMs) * 1000);
}

/**
 * Render duration with µs precision below 1 ms, ms below 1 s, and s/m above.
 * Preserves "1.5s" / "1.50s" formatting for existing span tree expectations.
 */
export function formatDurationUs(
  durationUs: number | null | undefined,
  fallbackMs?: number | null,
): string {
  let us: number | null = null;
  if (typeof durationUs === "number" && Number.isFinite(durationUs) && durationUs >= 0) {
    us = durationUs;
  } else if (typeof fallbackMs === "number" && Number.isFinite(fallbackMs) && fallbackMs >= 0) {
    us = fallbackMs * 1000;
  }
  if (us == null) return "…";
  if (us < 1_000) return `${Math.round(us)}µs`;
  const ms = us / 1_000;
  if (ms < 10) return `${Number(ms.toFixed(1))}ms`;
  if (ms < 1_000) return `${Math.round(ms)}ms`;
  if (ms < 60_000) return `${(ms / 1_000).toFixed(ms < 10_000 ? 2 : 1)}s`;
  const totalSec = Math.round(ms / 1_000);
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return `${mins}m${secs.toString().padStart(2, "0")}s`;
}
