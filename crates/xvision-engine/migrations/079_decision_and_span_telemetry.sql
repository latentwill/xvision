-- Migration 079: structured 0.40 per-decision telemetry & microsecond span durations.
-- Additive nullable columns preserve backward compatibility with all existing rows.
ALTER TABLE eval_decisions ADD COLUMN telemetry_json TEXT;
ALTER TABLE spans ADD COLUMN duration_us INTEGER;
