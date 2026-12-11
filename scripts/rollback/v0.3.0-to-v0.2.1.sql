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

DELETE FROM _sqlx_migrations
 WHERE version IN (20261211000031, 20261212000032, 20261212000033, 20261213000034,
                   20261214000035);

COMMIT;
