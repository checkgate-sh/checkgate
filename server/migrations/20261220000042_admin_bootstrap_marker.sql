-- Durable, one-time administrator bootstrap (v0.3.0 M8, owner decision M8-1).
--
-- CHECKGATE_ADMIN_BOOTSTRAP=allow lets the only enabled administrator add a
-- second one without approval. Before this migration the condition was
-- evaluated live ("exactly one enabled administrator"), so the shortcut
-- reopened whenever a workspace fell back to one administrator — which one
-- administrator can bring about alone by disabling the others. Now the
-- shortcut is consumed the first time it is used, or as soon as the
-- workspace is seen with two enabled administrators, and stays consumed.
-- Only the operator re-arms it, deliberately and audited
-- (CHECKGATE_ADMIN_BOOTSTRAP_REARM, see docs/self-hosting.md).
--
-- One row (id = true). consumed_at NULL = the shortcut is available.
-- rearm_token_hash: SHA-256 of the last re-arm value applied, so a server
-- restarted with the same value does not re-arm again.
--
-- Additive and idempotent: a 0.3.0 rollback deletes this migration's record
-- and keeps the table (0.2.1 never reads it); a re-upgrade runs this file
-- again, keeps the row and can only move it towards "consumed".

CREATE TABLE IF NOT EXISTS admin_bootstrap (
    id               BOOLEAN      PRIMARY KEY DEFAULT TRUE CHECK (id),
    consumed_at      TIMESTAMPTZ  NULL,
    consumed_by      BIGINT       NULL REFERENCES users(id) ON DELETE SET NULL,
    consumed_reason  TEXT         NULL CHECK (consumed_reason IN
                         ('bootstrap', 'two_administrators', 'approved_grant', 'migration')),
    rearmed_at       TIMESTAMPTZ  NULL,
    rearm_token_hash BYTEA        NULL
);

INSERT INTO admin_bootstrap (id) VALUES (TRUE) ON CONFLICT (id) DO NOTHING;

-- Backfill: consumed if the workspace has, or ever had, two administrators
-- by a route this version can see: two enabled now (including ones added
-- while rolled back to 0.2.1), an approved administrator grant, or a
-- bootstrap already used. A fresh installation (one administrator from
-- setup) starts with the shortcut available, as before.
UPDATE admin_bootstrap
   SET consumed_at = NOW(), consumed_reason = 'migration'
 WHERE consumed_at IS NULL
   AND (   (SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL) >= 2
        OR EXISTS (SELECT 1 FROM admin_grant_requests
                    WHERE outcome = 'approved' AND kind <> 'audit_retention')
        OR EXISTS (SELECT 1 FROM audit_events
                    WHERE action = 'admin.admin_grant.bootstrap'));
