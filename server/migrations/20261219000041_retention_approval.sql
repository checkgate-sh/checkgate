-- Two-person approval for shortening the audit log's retention period
-- (v0.3.0 M7, owner-approved follow-up to M6 review L5 / decision M6-2).
--
-- A shorter period requested in the dashboard is a request in the existing
-- administrator-approval table (migration 038), of kind 'audit_retention':
-- it has no target account (user_id NULL) and carries the requested period.
-- Another administrator approves it through the same routes, and the
-- approval writes the setting. Longer periods, "keep forever" and the
-- operator's CHECKGATE_AUDIT_RETENTION_DAYS still apply at once.
--
-- Additive and idempotent: 0.3.0 rollbacks delete this migration's record
-- and a re-upgrade runs it again. The rollback keeps the table (0.2.1 never
-- reads it); a pending request left behind expires after seven days.

ALTER TABLE admin_grant_requests ALTER COLUMN user_id DROP NOT NULL;
ALTER TABLE admin_grant_requests ADD COLUMN IF NOT EXISTS retention_days INTEGER NULL;

ALTER TABLE admin_grant_requests DROP CONSTRAINT IF EXISTS admin_grant_requests_kind_check;
ALTER TABLE admin_grant_requests ADD CONSTRAINT admin_grant_requests_kind_check
    CHECK (kind IN ('promote', 'emergency_access', 'reactivate', 'audit_retention'));

-- An account change names its account and no period; a retention request
-- names a period (the dashboard's bounds) and no account.
ALTER TABLE admin_grant_requests DROP CONSTRAINT IF EXISTS admin_grant_requests_shape;
ALTER TABLE admin_grant_requests ADD CONSTRAINT admin_grant_requests_shape
    CHECK (CASE WHEN kind = 'audit_retention'
                THEN user_id IS NULL AND retention_days BETWEEN 30 AND 3650
                ELSE user_id IS NOT NULL AND retention_days IS NULL END);

-- At most one pending retention request (the account requests keep their
-- per-account index from migration 038; NULLs never collide there).
CREATE UNIQUE INDEX IF NOT EXISTS admin_grant_requests_retention_pending
    ON admin_grant_requests (kind) WHERE outcome IS NULL AND kind = 'audit_retention';
