-- Roll a database back from Checkgate 0.3.0 to 0.2.1.
--
-- 0.2.1 refuses to start while migrations it does not know are recorded as
-- applied. This script removes those records, and makes sure the rollback
-- does not quietly undo security decisions 0.3.0 made, which 0.2.1 cannot
-- enforce:
--
--   * Disabled accounts. 0.2.1 has no "disabled" state. Their password hash
--     and the hashes of their personal access tokens are parked behind a
--     'cg-disabled:' prefix, so 0.2.1 cannot match them: the account cannot
--     sign in and its tokens are refused. Starting 0.3.0 again restores them
--     (the accounts stay disabled there until an administrator reactivates
--     them).
--   * Ended sessions. 0.2.1 keeps sessions in the cookie only. A 0.2.x
--     cookie that 0.3.0 had revoked (logout, sign out everywhere, password
--     change, disabled account) would be accepted again until it expires.
--     The only way to refuse those cookies is a NEW SESSION_SECRET for the
--     0.2.1 deployment, which signs everybody out once. This script refuses
--     to run until you confirm that you did (see "How to run").
--
--   * Single sign-on. 0.2.1 has no SSO: people sign in with their passwords
--     (every account keeps one in 0.3.0). Linked identities, provider
--     settings and the encrypted client secrets stay in their tables, unused.
--   * SSO enforcement. 0.2.1 cannot require single sign-on: after the
--     rollback everybody may sign in with a password again. While
--     enforcement is on, this script refuses to run unless you also confirm
--     that (checkgate.sso_enforcement_dropped = 'yes'). The personal access
--     token limits of enforcement are kept: each token's maximum age is
--     written into its expires_at, which 0.2.1 enforces, and a token already
--     refused as unused gets an expiry in the past.
--   * Roles (M3). 0.2.1 knows the project roles admin / editor / viewer
--     only, and its 'admin' had an editor's rights. Project admins that the
--     upgrade turned into editors (decision D-07) get their 'admin' label
--     back. Members with a custom role read as 'viewer' in 0.2.1, and the
--     new Project admins read as 'admin' (an editor in 0.2.1): never more
--     than they had. A 0.2.1 viewer reads the project and its audit log, so a
--     member whose custom role does NOT include both project.read and
--     audit.read cannot be kept as a viewer (0.3.0 reads a set without
--     project.read as empty): the membership is removed (0.2.1 has no
--     smaller role) and copied to rollback_parked_project_members, so an
--     administrator can add the person again. project_members.role_id is cleared and its
--     trigger dropped, so starting 0.3.0 again derives every role from the
--     label 0.2.1 left (custom roles and Project admin must then be given
--     again).
--   * Scheduled changes (M3). 0.2.1 runs every due change outside approval
--     environments, whoever scheduled it. 0.3.0 also holds a change while its
--     author no longer may write flags there and, for a change scheduled
--     before 0.3.0 (no recorded author), while its environment is protected.
--     Those pending changes are moved to rollback_parked_scheduled_changes,
--     so 0.2.1 does not apply them. (Changes in approval environments stay:
--     0.2.1 holds them too.)
--   * Groups (M4). 0.2.1 reads direct project memberships only, so group
--     grants give nothing there (never more). They are not left in place
--     either: starting 0.3.0 again must not bring back a group grant that
--     someone lost meanwhile (a project deleted and recreated, a person
--     removed while 0.2.1 ran). Every group grant is moved to
--     rollback_parked_group_grants (an administrator gives them again), and
--     memberships from identity providers are deleted (the next sign-in
--     gives them again from current claims). Groups, manual members and
--     provider mappings stay. Pending scheduled changes whose author may
--     write only through a group are parked like the other held changes
--     (0.2.1 would run them with nobody allowed to make them).
--   * Service accounts (M5). 0.2.1 has none and never reads their tables,
--     so their 'cgs_' tokens are refused there (401) and their project roles
--     give nothing. They are not left in place either: starting 0.3.0 again
--     must not bring back a token an administrator could not revoke while
--     0.2.1 ran, or a role nobody could review. Every service-account token
--     is deleted (an administrator issues new ones), and every
--     service-account role is moved to rollback_parked_service_account_grants
--     (an administrator gives it again). The accounts themselves stay.
--   * Personal access token limits under single sign-on (M5 adds the
--     sign-in freshness rule): a token the policy already refuses gets an
--     expiry in the past first, so 0.2.1 refuses it too.
--   * Two-person administrator grants (M5). 0.2.1 has no approvals: the
--     database guard (trigger users_admin_grant_guard) is dropped, so 0.2.1
--     can create and promote administrators again. Pending requests stay,
--     unused. users.privileged_since stays maintained (its trigger is kept),
--     so approver tenure stays correct after a re-upgrade, which also puts
--     the guard back. A pending request for a shorter audit retention
--     period (M7) stays too and is not applied by 0.2.1; after a re-upgrade
--     it can still be approved until it expires (seven days). The
--     one-time bootstrap marker (M8, table admin_bootstrap) stays: 0.2.1
--     never reads it, and a re-upgrade keeps it consumed (and consumes it
--     if 0.2.1 added a second administrator meanwhile).
--   * Protected environments (M3). 0.2.1 cannot protect an environment:
--     anyone who may change flags can change them everywhere. While any
--     environment is protected, this script refuses to run unless you
--     confirm that (checkgate.environment_protection_dropped = 'yes').
--   * Audit log (M6). Nothing to undo: audit_events, its indexes (migration
--     039) and the retention setting stay; 0.2.1 never reads them. While
--     0.2.1 runs, flag changes reach its flag history (flag_audit_log) only,
--     not audit_events, and nothing else is audited; a re-upgrade does not
--     fill that gap or rewrite any event.
--
-- The new tables and columns stay: 0.2.1 ignores them, and starting 0.3.0
-- again reuses them (revoked sessions stay revoked, audit history is kept,
-- the seven-day window for 0.2.x cookies is not reopened, linked identities
-- and providers come back; client secrets stay readable because
-- CHECKGATE_SECRET_KEY is separate from SESSION_SECRET).
--
-- How to run:
--   1. Stop every 0.3.0 instance.
--   2. Set a new SESSION_SECRET (at least 32 random bytes, for example
--      `openssl rand -base64 48`) in the 0.2.1 deployment's configuration.
--   3. psql "$DATABASE_URL" -v ON_ERROR_STOP=1 \
--        -c "SET checkgate.session_secret_rotated = 'yes'" \
--        [-c "SET checkgate.sso_enforcement_dropped = 'yes'"] \
--        [-c "SET checkgate.environment_protection_dropped = 'yes'"] \
--        -f scripts/rollback/v0.3.0-to-v0.2.1.sql
--   4. Start 0.2.1. Everybody signs in again.
--
-- Running it twice is harmless.

BEGIN;

DO $$
BEGIN
    IF current_setting('checkgate.session_secret_rotated', true) IS DISTINCT FROM 'yes' THEN
        RAISE EXCEPTION USING
            MESSAGE = 'Rollback stopped: SESSION_SECRET has not been rotated.',
            HINT = 'Set a new SESSION_SECRET for the 0.2.1 deployment, then run this script after '
                   '"SET checkgate.session_secret_rotated = ''yes''" in the same session.';
    END IF;
END $$;

DO $$
DECLARE
    accounts bigint := 0;
    tokens   bigint := 0;
BEGIN
    IF to_regclass('public.user_sessions') IS NOT NULL THEN
        UPDATE users
           SET password_hash = 'cg-disabled:' || password_hash
         WHERE disabled_at IS NOT NULL
           AND password_hash IS NOT NULL
           AND password_hash NOT LIKE 'cg-disabled:%';
        GET DIAGNOSTICS accounts = ROW_COUNT;

        UPDATE personal_access_tokens t
           SET token_hash = 'cg-disabled:' || t.token_hash
          FROM users u
         WHERE u.id = t.user_id
           AND u.disabled_at IS NOT NULL
           AND t.token_hash NOT LIKE 'cg-disabled:%';
        GET DIAGNOSTICS tokens = ROW_COUNT;
    END IF;
    RAISE NOTICE 'Disabled accounts kept unusable under 0.2.1: % password(s), % token(s) parked.',
        accounts, tokens;
END $$;

DO $$
DECLARE
    capped bigint := 0;
BEGIN
    IF to_regclass('public.sso_policy') IS NOT NULL
       AND EXISTS (SELECT 1 FROM sso_policy WHERE mode = 'required') THEN
        IF current_setting('checkgate.sso_enforcement_dropped', true) IS DISTINCT FROM 'yes' THEN
            RAISE EXCEPTION USING
                MESSAGE = 'Rollback stopped: single sign-on is required in this workspace, and 0.2.1 cannot enforce it.',
                HINT = 'After the rollback everybody can sign in with a password. To accept that, run this script '
                       'after "SET checkgate.sso_enforcement_dropped = ''yes''" in the same session.';
        END IF;
        -- Refused by the policy now (age, inactivity, or, since M5, the
        -- single sign-on freshness rule): stays refused.
        IF EXISTS (SELECT 1 FROM information_schema.columns
                    WHERE table_schema = current_schema()
                      AND table_name = 'sso_policy' AND column_name = 'sso_fresh_days') THEN
            UPDATE personal_access_tokens AS t SET expires_at = NOW()
              FROM personal_access_tokens pat
              JOIN users u ON u.id = pat.user_id
              JOIN sso_policy p ON p.mode = 'required'
             WHERE t.id = pat.id
               AND (pat.expires_at IS NULL OR pat.expires_at > NOW())
               AND NOT (COALESCE(pat.last_used_at, pat.created_at)
                            > NOW() - make_interval(days => p.pat_idle_days)
                        AND GREATEST(pat.created_at, COALESCE(p.enforced_since, pat.created_at))
                            + make_interval(days => p.pat_max_days) > NOW()
                        AND (u.emergency_access OR GREATEST(
                                (SELECT max(i.last_login_at) FROM user_identities i
                                  WHERE i.user_id = u.id),
                                p.enforced_since, p.fresh_rule_since)
                             + make_interval(days => p.sso_fresh_days) > NOW()));
        END IF;
        UPDATE personal_access_tokens t
           SET expires_at = LEAST(
                   COALESCE(t.expires_at, 'infinity'::timestamptz),
                   GREATEST(t.created_at, p.enforced_since) + make_interval(days => p.pat_max_days),
                   -- Already refused as unused: stays refused. Active tokens
                   -- are not given an idle deadline 0.2.1 could not extend.
                   CASE WHEN COALESCE(t.last_used_at, t.created_at)
                               + make_interval(days => p.pat_idle_days) <= NOW()
                        THEN COALESCE(t.last_used_at, t.created_at)
                               + make_interval(days => p.pat_idle_days)
                        ELSE 'infinity'::timestamptz END)
          FROM sso_policy p
         WHERE p.mode = 'required' AND p.enforced_since IS NOT NULL;
        GET DIAGNOSTICS capped = ROW_COUNT;
    END IF;
    RAISE NOTICE 'Personal access tokens given their enforcement expiry: %.', capped;
END $$;

DO $$
DECLARE
    protected_envs bigint := 0;
    relabeled bigint := 0;
    parked_changes bigint := 0;
    parked_members bigint := 0;
BEGIN
    IF to_regclass('public.roles') IS NULL THEN
        RETURN;  -- 0.3.0 before M3, or this part already ran
    END IF;
    SELECT count(*) INTO protected_envs FROM environments WHERE protected;
    IF protected_envs > 0
       AND current_setting('checkgate.environment_protection_dropped', true) IS DISTINCT FROM 'yes' THEN
        RAISE EXCEPTION USING
            MESSAGE = format('Rollback stopped: %s environment(s) are protected, and 0.2.1 cannot protect them.',
                             protected_envs),
            HINT = 'After the rollback every editor can change flags in them. To accept that, run this '
                   'script after "SET checkgate.environment_protection_dropped = ''yes''" in the same session.';
    END IF;
    -- Only while 0.3.0's state is current (036 recorded): a second run after
    -- 0.2.1 has been in use must not touch what 0.2.1 wrote since.
    IF EXISTS (SELECT 1 FROM _sqlx_migrations WHERE version = 20261215000036) THEN
        -- Pending scheduled changes 0.3.0 would hold now and 0.2.1 would run
        -- (scheduler.rs; both hold approval environments): author missing in a
        -- protected environment; author disabled, deleted, or without the flag
        -- write permission the environment needs (built-in Editor and Project
        -- admin hold both; Viewer neither; a custom role needs project.read and
        -- the permission).
        -- Judged on direct memberships only: group grants are parked below
        -- (M4), so a change only a group grant allows would run under 0.2.1
        -- with nobody allowed to make it. It is parked instead.
        CREATE TABLE IF NOT EXISTS rollback_parked_scheduled_changes (LIKE scheduled_changes);
        WITH held AS (
            DELETE FROM scheduled_changes s
             USING environments e
             WHERE e.id = s.environment_id
               AND s.executed_at IS NULL
               AND ((s.created_by_user_id IS NULL AND e.protected)
                    OR (s.created_by_user_id IS NOT NULL AND NOT EXISTS (
                            SELECT 1 FROM users u
                             WHERE u.id = s.created_by_user_id
                               AND u.disabled_at IS NULL
                               AND (u.role = 'admin' OR EXISTS (
                                    SELECT 1 FROM project_members pm
                                      JOIN roles r ON r.id = pm.role_id
                                     WHERE pm.project_id = e.project_id AND pm.user_id = u.id
                                       AND (r.builtin_key IN ('editor', 'admin')
                                            OR (r.builtin_key IS NULL
                                                AND 'project.read' = ANY (r.permissions)
                                                AND (CASE WHEN e.protected THEN 'flag.write_protected'
                                                          ELSE 'flag.write' END) = ANY (r.permissions))))))))
            RETURNING s.id, s.environment_id, s.flag_key, s.scheduled_at, s.patch,
                      s.executed_at, s.created_at, s.attempts, s.last_attempt_at,
                      s.last_error, s.created_by_user_id
        )
        INSERT INTO rollback_parked_scheduled_changes
               (id, environment_id, flag_key, scheduled_at, patch, executed_at, created_at,
                attempts, last_attempt_at, last_error, created_by_user_id)
        SELECT * FROM held;
        GET DIAGNOSTICS parked_changes = ROW_COUNT;
        -- A 0.2.1 viewer reads the project and its audit log: a custom role
        -- without both cannot be stood in for by 'viewer'. Copy, then remove.
        CREATE TABLE IF NOT EXISTS rollback_parked_project_members (
            project_id UUID        NOT NULL,
            user_id    BIGINT      NOT NULL,
            role_id    BIGINT      NOT NULL,
            role_name  TEXT        NOT NULL,
            parked_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            PRIMARY KEY (project_id, user_id)
        );
        WITH removed AS (
            DELETE FROM project_members pm
             USING roles r
             WHERE r.id = pm.role_id AND r.builtin_key IS NULL
               AND NOT ('project.read' = ANY (r.permissions)
                        AND 'audit.read' = ANY (r.permissions))
            RETURNING pm.project_id, pm.user_id, pm.role_id, r.name
        )
        INSERT INTO rollback_parked_project_members (project_id, user_id, role_id, role_name)
        SELECT project_id, user_id, role_id, name FROM removed
        ON CONFLICT (project_id, user_id) DO UPDATE
            SET role_id = EXCLUDED.role_id, role_name = EXCLUDED.role_name, parked_at = NOW();
        GET DIAGNOSTICS parked_members = ROW_COUNT;
    END IF;
    DROP TRIGGER IF EXISTS project_members_legacy_role ON project_members;
    DROP FUNCTION IF EXISTS project_members_legacy_role();
    UPDATE project_members pm
       SET role = 'admin'
      FROM rbac_d07_project_admins d, roles r
     WHERE pm.project_id = d.project_id AND pm.user_id = d.user_id
       AND pm.role = 'editor' AND r.builtin_key = 'editor' AND pm.role_id = r.id;
    GET DIAGNOSTICS relabeled = ROW_COUNT;
    ALTER TABLE project_members ALTER COLUMN role_id DROP NOT NULL;
    UPDATE project_members SET role_id = NULL;
    RAISE NOTICE 'Members removed because their custom role does not include project.read and audit.read (copied to rollback_parked_project_members): %. Pending scheduled changes 0.3.0 was holding (moved to rollback_parked_scheduled_changes): %.',
        parked_members, parked_changes;
    RAISE NOTICE 'Project admins given their 0.2.1 label back: %. Protected environments that 0.2.1 will not enforce: % (the setting is kept and applies again if 0.3.0 is started again).',
        relabeled, protected_envs;
END $$;

DO $$
DECLARE
    parked_grants bigint := 0;
    external_members bigint := 0;
BEGIN
    IF to_regclass('public.group_project_roles') IS NULL THEN
        RETURN;  -- 0.3.0 before M4
    END IF;
    -- Only while 0.3.0's state is current (037 recorded).
    IF EXISTS (SELECT 1 FROM _sqlx_migrations WHERE version = 20261216000037) THEN
        CREATE TABLE IF NOT EXISTS rollback_parked_group_grants (
            group_id   BIGINT      NOT NULL,
            group_name TEXT        NOT NULL,
            project_id UUID        NOT NULL,
            role_id    BIGINT      NOT NULL,
            role_name  TEXT        NOT NULL,
            parked_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            PRIMARY KEY (group_id, project_id)
        );
        WITH moved AS (
            DELETE FROM group_project_roles gpr
             USING groups g, roles r
             WHERE g.id = gpr.group_id AND r.id = gpr.role_id
            RETURNING gpr.group_id, g.name AS group_name, gpr.project_id, gpr.role_id,
                      r.name AS role_name
        )
        INSERT INTO rollback_parked_group_grants (group_id, group_name, project_id, role_id, role_name)
        SELECT group_id, group_name, project_id, role_id, role_name FROM moved
        ON CONFLICT (group_id, project_id) DO UPDATE
            SET role_id = EXCLUDED.role_id, role_name = EXCLUDED.role_name,
                group_name = EXCLUDED.group_name, parked_at = NOW();
        GET DIAGNOSTICS parked_grants = ROW_COUNT;
        DELETE FROM group_members WHERE provider_id IS NOT NULL;
        GET DIAGNOSTICS external_members = ROW_COUNT;
    END IF;
    RAISE NOTICE 'Group grants moved to rollback_parked_group_grants: %. Memberships from identity providers removed: %.',
        parked_grants, external_members;
END $$;

DO $$
DECLARE
    tokens bigint := 0;
    parked bigint := 0;
BEGIN
    IF to_regclass('public.service_account_tokens') IS NULL THEN
        RETURN;  -- 0.3.0 before M5
    END IF;
    -- Every service-account token goes, whatever the state: 0.2.1 cannot
    -- use them, and none may come back after a re-upgrade.
    DELETE FROM service_account_tokens;
    GET DIAGNOSTICS tokens = ROW_COUNT;
    CREATE TABLE IF NOT EXISTS rollback_parked_service_account_grants (
        service_account_id   BIGINT      NOT NULL,
        service_account_name TEXT        NOT NULL,
        project_id           UUID        NOT NULL,
        role_id              BIGINT      NOT NULL,
        role_name            TEXT        NOT NULL,
        parked_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        PRIMARY KEY (service_account_id, project_id)
    );
    WITH moved AS (
        DELETE FROM service_account_project_roles s
         USING service_accounts sa, roles r
         WHERE sa.id = s.service_account_id AND r.id = s.role_id
        RETURNING s.service_account_id, sa.name AS service_account_name, s.project_id,
                  s.role_id, r.name AS role_name
    )
    INSERT INTO rollback_parked_service_account_grants
           (service_account_id, service_account_name, project_id, role_id, role_name)
    SELECT service_account_id, service_account_name, project_id, role_id, role_name FROM moved
    ON CONFLICT (service_account_id, project_id) DO UPDATE
        SET role_id = EXCLUDED.role_id, role_name = EXCLUDED.role_name,
            service_account_name = EXCLUDED.service_account_name, parked_at = NOW();
    GET DIAGNOSTICS parked = ROW_COUNT;
    DROP TRIGGER IF EXISTS users_admin_grant_guard ON users;
    DROP FUNCTION IF EXISTS users_admin_grant_guard();
    -- Administrators made while 0.2.1 runs had no second administrator: a
    -- re-upgrade restarts their tenure (migration 038).
    INSERT INTO settings (key, value)
    VALUES ('rollback_ran_at', to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'))
    ON CONFLICT (key) DO NOTHING;
    RAISE NOTICE 'Service-account tokens deleted: %. Service-account roles moved to rollback_parked_service_account_grants: %. Two-person administrator grants are not enforced by 0.2.1.',
        tokens, parked;
END $$;

-- Every migration of the 0.3.0 line (031 and later), whatever how many this
-- release has: 0.2.1 refuses to start while any of them is recorded.
DELETE FROM _sqlx_migrations WHERE version >= 20261211000031;

COMMIT;
