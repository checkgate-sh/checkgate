-- Enterprise audit logging (v0.3.0 M6): indexes for the audit search,
-- detail and export API and for the retention purge.
--
-- Every list and export pages by keyset `(occurred_at, id)`, newest first,
-- so the order is total and a page boundary never skips or repeats an event
-- (`occurred_at` is the transaction's start time, shared by every event one
-- transaction writes). The composite index replaces `audit_events_time`,
-- which only the retention purge used: the new one serves the purge too.
--
-- `audit_events_action_time` serves action and category filters (a category
-- is a list of actions in code); `audit_events_environment_time` serves the
-- environment filter. The project and actor indexes of migration 033 stay.
--
-- The retention period is a row of `settings` (`audit_retention_days`),
-- written by the API; no column is needed. The purge runs inside the
-- existing analytics-retention maintenance loop (server/src/audit_retention.rs).
--
-- Not CONCURRENTLY (a deviation from the M0 plan, 06 §2): `audit_events` is
-- new in 0.3.0 (migration 033 of this same release), so an upgrade from
-- 0.2.x builds these indexes on a table that is empty or nearly so.
--
-- An older binary ignores the indexes. Rollback (scripts/rollback): nothing
-- to undo; the indexes may stay. Every statement is idempotent.

CREATE INDEX IF NOT EXISTS audit_events_time_id
    ON audit_events (occurred_at DESC, id DESC);
DROP INDEX IF EXISTS audit_events_time;

CREATE INDEX IF NOT EXISTS audit_events_action_time
    ON audit_events (action, occurred_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS audit_events_environment_time
    ON audit_events (environment_id, occurred_at DESC, id DESC)
    WHERE environment_id IS NOT NULL;
