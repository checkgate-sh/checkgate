-- Workspace audit events (v0.3.0 M1a, finding S-03). The durable record of
-- security-relevant actions: sign-in success and failure, logout and session
-- revocation, password changes, disabling and reactivating accounts,
-- creating and revoking personal access tokens, and administrator session
-- actions. Later milestones add more actions; the catalog lives in code
-- (server/src/audit_events.rs), so a new action needs no migration.
--
-- A successful change and its audit row are written in one transaction: an
-- audit row is never lost while the change stands, and never recorded for a
-- change that rolled back. Failed and refused attempts are written on their
-- own.
--
-- No foreign keys: an audit row must outlive the account, session, token,
-- project or environment it describes. actor_id and credential_id are ids
-- (users.id, user_sessions.id, personal_access_tokens.id), never the secret
-- token or cookie values; details never holds passwords, tokens or session
-- ids.
--
-- flag_audit_log and its API are unchanged.
--
-- An older binary ignores this table. Rollback: the table may stay; older
-- binaries do not read it. Every statement is idempotent.

CREATE TABLE IF NOT EXISTS audit_events (
    id             BIGSERIAL    PRIMARY KEY,
    occurred_at    TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    actor_type     TEXT         NOT NULL
                                CHECK (actor_type IN ('user', 'service', 'sdk_key', 'system', 'anonymous')),
    actor_id       BIGINT       NULL,
    actor_display  TEXT         NULL,
    auth_method    TEXT         NULL,
    credential_id  BIGINT       NULL,
    client_ip      INET         NULL,
    user_agent     TEXT         NULL,
    action         TEXT         NOT NULL,
    outcome        TEXT         NOT NULL CHECK (outcome IN ('success', 'failure', 'denied')),
    target_type    TEXT         NULL,
    target_id      TEXT         NULL,
    project_id     UUID         NULL,
    environment_id UUID         NULL,
    details        JSONB        NULL
);
CREATE INDEX IF NOT EXISTS audit_events_time ON audit_events (occurred_at DESC);
CREATE INDEX IF NOT EXISTS audit_events_actor_time
    ON audit_events (actor_id, occurred_at DESC) WHERE actor_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS audit_events_project_time
    ON audit_events (project_id, occurred_at DESC) WHERE project_id IS NOT NULL;
