-- Migration 080: process ownership + heartbeat tracking for active eval runs
-- so stale `running` rows from crashed or killed processes can be detected
-- and reconciled to `disconnected` without clobbering live external `--mode fwd`
-- CLI processes.
ALTER TABLE eval_runs ADD COLUMN owner_pid INTEGER;
ALTER TABLE eval_runs ADD COLUMN last_heartbeat_at TEXT;
