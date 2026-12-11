-- Single sign-on presets, enforcement and emergency access (v0.3.0 M2).
--
-- 1. identity_providers.subject_strategy: how the identity key is derived from
--    a validated ID token. 'sub' (every preset except Entra ID) or 'tid_oid'
--    (Entra ID, decision D-04: "<tid>:<oid>", both GUIDs, stable across app
--    registrations). It cannot change while accounts are linked.
--    identity_providers.verified_at: when an administrator last completed a
--    test sign-in through the provider. Enforcement can only be turned on
--    with a provider verified since its last change (verified_at >= updated_at).
--
-- 2. user_identities.subject_strategy: the strategy the identity was linked
--    under. Sign-in only matches identities of the provider's current
--    strategy, so a strategy change can never rebind one silently.
--
-- 3. users.emergency_access: an administrator who may still sign in with a
--    password while single sign-on is required (break-glass). While
--    enforcement is on, the last usable one cannot be removed, disabled or
--    deleted.
--
-- 4. sso_policy: one row. mode 'optional' (password sign-in allowed, the
--    default) or 'required'. enforced_since starts the personal access token
--    limits (decision D-10): while required, a token is refused once it is
--    older than pat_max_days (counted from enforced_since for older tokens)
--    or unused for pat_idle_days. Every change to it, to emergency access, to
--    accounts that could be the last emergency administrator, and every
--    password sign-in, locks this row first, so they serialize across
--    instances.
--
-- 5. user_sessions.reauthenticated_at: the last time the person re-entered a
--    password or re-authenticated at their provider (prompt=login, max_age=0)
--    in this session. Sensitive SSO changes need it, or a fresh password
--    sign-in, within 15 minutes.
--
-- 6. sso_link_invites: single-use links an administrator gives someone to
--    link a provider identity and sign in without a password (onboarding
--    under enforcement, recovery after an identity changed at the provider).
--    Only the SHA-256 of the code is stored.
--
-- Rollback: scripts/rollback/v0.3.0-to-v0.2.1.sql refuses to run while
-- enforcement is required unless the operator confirms, and first writes the
-- token limits into personal_access_tokens.expires_at (0.2.1 enforces
-- expires_at). Every statement is idempotent.

ALTER TABLE identity_providers
    ADD COLUMN IF NOT EXISTS subject_strategy TEXT NOT NULL DEFAULT 'sub'
        CHECK (subject_strategy IN ('sub', 'tid_oid'));
ALTER TABLE identity_providers
    ADD COLUMN IF NOT EXISTS verified_at TIMESTAMPTZ NULL;

ALTER TABLE user_identities
    ADD COLUMN IF NOT EXISTS subject_strategy TEXT NOT NULL DEFAULT 'sub'
        CHECK (subject_strategy IN ('sub', 'tid_oid'));

ALTER TABLE users
    ADD COLUMN IF NOT EXISTS emergency_access BOOLEAN NOT NULL DEFAULT false;

CREATE TABLE IF NOT EXISTS sso_policy (
    id             BOOLEAN      PRIMARY KEY DEFAULT true CHECK (id),
    mode           TEXT         NOT NULL DEFAULT 'optional'
                                CHECK (mode IN ('optional', 'required')),
    enforced_since TIMESTAMPTZ  NULL,
    pat_max_days   INTEGER      NOT NULL DEFAULT 90 CHECK (pat_max_days BETWEEN 1 AND 90),
    pat_idle_days  INTEGER      NOT NULL DEFAULT 30 CHECK (pat_idle_days BETWEEN 1 AND 90),
    updated_at     TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    updated_by     BIGINT       NULL
);
INSERT INTO sso_policy (id) VALUES (true) ON CONFLICT (id) DO NOTHING;

ALTER TABLE user_sessions
    ADD COLUMN IF NOT EXISTS reauthenticated_at TIMESTAMPTZ NULL;

CREATE TABLE IF NOT EXISTS sso_link_invites (
    token_hash  BYTEA        PRIMARY KEY,
    user_id     BIGINT       NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_by  BIGINT       NULL REFERENCES users(id) ON DELETE SET NULL,
    created_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    expires_at  TIMESTAMPTZ  NOT NULL,
    used_at     TIMESTAMPTZ  NULL
);
CREATE INDEX IF NOT EXISTS sso_link_invites_user ON sso_link_invites (user_id);
