-- Audit search by outcome (v0.3.0 M6 follow-up): failed and refused events
-- are a small share of the log, so a filter on them walking the time index
-- read most of the table (1,000,000 events: past the 5 s statement timeout).
-- This partial index holds only them; the search adds the literal predicate
-- `outcome <> 'success'` next to its bound `outcome = $n`, so the planner can
-- use it with a generic plan too.
--
-- Small (one entry per unsuccessful event); not CONCURRENTLY for the reason
-- given in migration 039. An older binary ignores it; nothing to roll back.
-- Idempotent.

CREATE INDEX IF NOT EXISTS audit_events_unsuccessful_time
    ON audit_events (occurred_at DESC, id DESC)
    WHERE outcome <> 'success';
