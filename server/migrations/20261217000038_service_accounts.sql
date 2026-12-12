-- Service accounts and credential lifecycle (v0.3.0 M5).
--
-- 1. service_accounts: machine identities. Not users: no email, password,
--    identity, session, group membership, workspace role or emergency
--    access, so none of the human sign-in paths can reach one. Their ids
--    come from the users id sequence, so a service account id is never the
--    id of a person: every query that filters grants, ownership or
--    attribution by a person's id can never match a service account, and
--    the reverse (decision M5-1).
--
-- 2. service_account_tokens: their credentials ('cgs_' + 256 random bits;
--    only the SHA-256 is stored, the value is shown once). Every token
--    expires (expires_at NOT NULL). A separate table from
--    personal_access_tokens on purpose: no release before 0.3.0 reads it, so
--    an older binary answers 401 to a service credential instead of taking
--    it for a personal access token or an SDK key. Revoking deletes the row:
--    nothing can bring a revoked token back. Disabling the account deletes
--    all of its tokens (decision M5-4), so reactivating it restores none.
--
-- 3. service_account_project_roles: one role per (service account, project),
--    built-in or custom. Read through authz::effective_grants_sql with
--    direct and group grants. ON DELETE RESTRICT on the role, like the other
--    grants (in-use protection).
--
-- 4. sso_policy.sso_fresh_days / fresh_rule_since (decision M5-2, D-10):
--    while single sign-on is required, a person's personal access token
--    works only while its owner signed in through single sign-on in the last
--    sso_fresh_days days (counted from GREATEST(last sign-in, when the rule
--    took effect), so no token stops working at the upgrade), in addition to
--    the existing age and inactivity limits. Emergency administrators sign
--    in with a password by design and are not subject to it. Service-account
--    tokens never are. fresh_rule_since is written once: a rollback and
--    re-upgrade does not restart the grace period.
--
-- 5. users.privileged_since: when the account last became a workspace
--    administrator or emergency administrator, was reactivated as one, or
--    was created as one. Maintained by a trigger on every write (also by an
--    older binary after a rollback), so the approver-tenure rules (M4
--    recovery, M5 administrator grants) never depend on audit retention.
--    Cleared when the account holds neither.
--
-- 6. admin_grant_requests and the users_admin_grant_guard trigger (decision
--    M5-3, M4-12): making someone a workspace administrator (creating one or
--    promoting one), granting emergency access, and reactivating a disabled
--    administrator need a second administrator. The trigger refuses any such
--    write unless the transaction marked it approved
--    (set_config('checkgate.admin_grant', 'approved', true)), which only the
--    approval, the first-run setup and the single-administrator bootstrap
--    path do. No other code path, present or future, can bypass it. The
--    rollback script drops this trigger (0.2.1 has no approvals) and keeps
--    the privileged_since one.
--
-- 7. Rollback (scripts/rollback/v0.3.0-to-v0.2.1.sql) deletes every
--    service-account token and parks service-account grants in
--    rollback_parked_service_account_grants: a re-upgrade restores neither.
--
-- Every statement is idempotent.

CREATE TABLE IF NOT EXISTS service_accounts (
    id          BIGINT       PRIMARY KEY
                             DEFAULT nextval(pg_get_serial_sequence('users', 'id')::regclass)
                             CHECK (id > 0),
    name        TEXT         NOT NULL CHECK (char_length(name) BETWEEN 1 AND 64),
    description TEXT         NOT NULL DEFAULT '' CHECK (char_length(description) <= 500),
    created_by  BIGINT       NULL REFERENCES users(id) ON DELETE SET NULL,
    created_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    updated_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    disabled_at TIMESTAMPTZ  NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS service_accounts_name ON service_accounts (lower(name));

CREATE TABLE IF NOT EXISTS service_account_tokens (
    id                 BIGSERIAL    PRIMARY KEY,
    service_account_id BIGINT       NOT NULL REFERENCES service_accounts(id) ON DELETE CASCADE,
    name               TEXT         NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    token_hash         BYTEA        NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    prefix             TEXT         NOT NULL,
    scope              TEXT         NOT NULL
                                    CHECK (scope IN ('read_only', 'propose', 'read_write')),
    created_at         TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    expires_at         TIMESTAMPTZ  NOT NULL,
    last_used_at       TIMESTAMPTZ  NULL,
    created_by         BIGINT       NULL REFERENCES users(id) ON DELETE SET NULL,
    -- Rotation: the token this one replaced (informational, no foreign key:
    -- the old row is deleted when its grace period ends or it is revoked),
    -- and on the old row, when it was replaced (a second rotation of the
    -- same token is refused).
    rotated_from       BIGINT       NULL,
    replaced_at        TIMESTAMPTZ  NULL,
    CHECK (expires_at > created_at)
);
CREATE INDEX IF NOT EXISTS service_account_tokens_account
    ON service_account_tokens (service_account_id);

CREATE TABLE IF NOT EXISTS service_account_project_roles (
    service_account_id BIGINT       NOT NULL REFERENCES service_accounts(id) ON DELETE CASCADE,
    project_id         UUID         NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    role_id            BIGINT       NOT NULL REFERENCES roles(id) ON DELETE RESTRICT,
    created_by         BIGINT       NULL REFERENCES users(id) ON DELETE SET NULL,
    created_at         TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    updated_at         TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    PRIMARY KEY (service_account_id, project_id)
);
CREATE INDEX IF NOT EXISTS service_account_project_roles_project
    ON service_account_project_roles (project_id);
CREATE INDEX IF NOT EXISTS service_account_project_roles_role
    ON service_account_project_roles (role_id);

-- 4. Single sign-on freshness for personal access tokens.
ALTER TABLE sso_policy
    ADD COLUMN IF NOT EXISTS sso_fresh_days INTEGER NOT NULL DEFAULT 30
        CHECK (sso_fresh_days BETWEEN 1 AND 90);
ALTER TABLE sso_policy ADD COLUMN IF NOT EXISTS fresh_rule_since TIMESTAMPTZ NULL;
UPDATE sso_policy SET fresh_rule_since = NOW() WHERE fresh_rule_since IS NULL;
-- The freshness check reads the owner's latest identity sign-in.
CREATE INDEX IF NOT EXISTS user_identities_user_login
    ON user_identities (user_id, last_login_at DESC);

-- 5. Administrator tenure.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM information_schema.columns
                    WHERE table_schema = current_schema()
                      AND table_name = 'users' AND column_name = 'privileged_since') THEN
        ALTER TABLE users ADD COLUMN privileged_since TIMESTAMPTZ NULL;
        -- First run: the latest recorded change that made the account
        -- privileged. Without one (an account made privileged by 0.2.x,
        -- which kept no audit log), nothing proves how long it has been: it
        -- starts now, so it can approve after a day (review L2).
        UPDATE users u
           SET privileged_since = COALESCE((
                   SELECT max(a.occurred_at) FROM audit_events a
                    WHERE a.target_type = 'user' AND a.target_id = u.id::text
                      AND a.outcome = 'success'
                      AND a.action IN ('admin.user.create', 'admin.user.role.update',
                                       'admin.user.enable', 'admin.user.emergency_access',
                                       'auth.setup')), NOW())
         WHERE u.role = 'admin' OR u.emergency_access;
    END IF;
END $$;
-- Re-upgrade after a rollback: the trigger below was kept and maintained the
-- column, but 0.2.1 needed no second administrator. Anyone made privileged
-- since the rollback (settings 'rollback_ran_at', written by the rollback
-- script) starts now, as does an account the trigger never saw.
UPDATE users SET privileged_since = NOW()
 WHERE (role = 'admin' OR emergency_access)
   AND (privileged_since IS NULL
        OR privileged_since >= (SELECT value::timestamptz FROM settings
                                 WHERE key = 'rollback_ran_at'));
DELETE FROM settings WHERE key = 'rollback_ran_at';

CREATE OR REPLACE FUNCTION users_privileged_since() RETURNS trigger AS $$
BEGIN
    IF NEW.role = 'admin' OR NEW.emergency_access THEN
        IF TG_OP = 'INSERT'
           OR (NEW.role = 'admin' AND OLD.role IS DISTINCT FROM 'admin')
           OR (NEW.emergency_access AND NOT OLD.emergency_access)
           OR (OLD.disabled_at IS NOT NULL AND NEW.disabled_at IS NULL)
           OR OLD.privileged_since IS NULL THEN
            NEW.privileged_since := clock_timestamp();
        END IF;
    ELSE
        NEW.privileged_since := NULL;
    END IF;
    RETURN NEW;
END $$ LANGUAGE plpgsql;
DROP TRIGGER IF EXISTS users_privileged_since ON users;
CREATE TRIGGER users_privileged_since
    BEFORE INSERT OR UPDATE ON users
    FOR EACH ROW EXECUTE FUNCTION users_privileged_since();

-- 6. Two-person administrator grants.
CREATE TABLE IF NOT EXISTS admin_grant_requests (
    id           BIGSERIAL    PRIMARY KEY,
    user_id      BIGINT       NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind         TEXT         NOT NULL
                              CHECK (kind IN ('promote', 'emergency_access', 'reactivate')),
    requested_by BIGINT       NULL REFERENCES users(id) ON DELETE SET NULL,
    created_at   TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    expires_at   TIMESTAMPTZ  NOT NULL,
    decided_by   BIGINT       NULL REFERENCES users(id) ON DELETE SET NULL,
    decided_at   TIMESTAMPTZ  NULL,
    outcome      TEXT         NULL CHECK (outcome IN ('approved', 'rejected', 'cancelled'))
);
CREATE UNIQUE INDEX IF NOT EXISTS admin_grant_requests_pending
    ON admin_grant_requests (user_id, kind) WHERE outcome IS NULL;

CREATE OR REPLACE FUNCTION users_admin_grant_guard() RETURNS trigger AS $$
BEGIN
    IF ((NEW.role = 'admin' AND (TG_OP = 'INSERT' OR OLD.role IS DISTINCT FROM 'admin'))
        OR (NEW.emergency_access AND (TG_OP = 'INSERT' OR NOT OLD.emergency_access))
        OR (TG_OP = 'UPDATE' AND OLD.disabled_at IS NOT NULL AND NEW.disabled_at IS NULL
            AND (NEW.role = 'admin' OR NEW.emergency_access)))
       AND current_setting('checkgate.admin_grant', true) IS DISTINCT FROM 'approved' THEN
        RAISE EXCEPTION 'administrator grants need the approval of a second administrator'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN NEW;
END $$ LANGUAGE plpgsql;
DROP TRIGGER IF EXISTS users_admin_grant_guard ON users;
CREATE TRIGGER users_admin_grant_guard
    BEFORE INSERT OR UPDATE OF role, emergency_access, disabled_at ON users
    FOR EACH ROW EXECUTE FUNCTION users_admin_grant_guard();
