-- Revocable sessions and credential lifecycle (v0.3.0 M1a, findings S-01,
-- S-04, S-14, and the review of migration 031).
--
-- 1. user_sessions: server-side sessions. The browser holds an opaque
--    256-bit random id; only its SHA-256 is stored. A session is valid while
--    it is not revoked, not past expires_at (absolute) or idle_expires_at
--    (optional idle limit), its account is not disabled, and it was created
--    at or after the account's sessions_valid_after. Logout, "sign out
--    everywhere", password changes, administrator actions and disabling an
--    account revoke rows here; every instance sees it at the next request,
--    because every request reads the row (no session cache).
--
-- 2. users.disabled_at: a disabled account cannot sign in, and its sessions,
--    personal access tokens and authenticated streams stop working. Clearing
--    it reactivates the account; revoked sessions stay revoked.
--    users.sessions_valid_after: sessions created before it are refused. It
--    also refuses legacy cookies (below) issued before it.
--    users.password_changed_at: when the password last changed.
--
-- 3. personal_access_tokens.parent_token_id: the token that created this one
--    (NULL when it was created from a dashboard session, and for every token
--    created before this migration: their ancestry was never recorded and
--    cannot be reconstructed). ON DELETE CASCADE makes revoking a token
--    revoke every token it created, transitively, in the same statement. A
--    token being created while its parent is revoked either waits for the
--    revocation and then fails the foreign-key check, or commits first and is
--    deleted with it: no descendant survives.
--
-- 4. Legacy `lg_session` cookies (decision D-01). settings('sessions_v2_since')
--    records when this migration first ran. Until seven days after it (the
--    longest a legacy cookie lives) a valid legacy cookie is converted to one
--    user_sessions row, keyed by the SHA-256 of its decrypted contents, with
--    its own expiry (never extended) and its original issue time as
--    created_at. The browser keeps the legacy cookie until its next
--    sign-in; revoking that row refuses the cookie. After the seven days legacy cookies are
--    refused. Re-running this file keeps the first time.
--
-- 5. change_requests.requester_id_verified (review of migration 031). 031
--    filled requested_by_user_id for rows written before it, and for rows
--    older binaries write, from the account that holds the request's email
--    address, if that account is more than five minutes older than the
--    request. That margin makes a wrong match unlikely but does not prove
--    who made the request: the v0.2.1 schema records only the address, and
--    deleting an account leaves no trace. From now on requested_by_user_id
--    decides approval and withdrawal only when requester_id_verified is true,
--    which only this release's code sets, from the account it authenticated
--    for the request. Every other row (written before the upgrade, or by an
--    older binary during a rolling upgrade or after a rollback) is ownerless
--    for those decisions: nobody can approve it or withdraw it as their own;
--    a reviewer can reject it and an administrator can cancel it. Its
--    inferred id stays, as a display hint only. Decide pending requests
--    before upgrading, or reject them afterwards and propose them again.
--
-- 6. Rollback. scripts/rollback/v0.3.0-to-v0.2.1.sql parks the password hash
--    and the token hashes of disabled accounts behind a 'cg-disabled:'
--    prefix, so that a release without disabled_at cannot accept them. When
--    this file runs again after such a rollback, it restores them; the
--    accounts stay disabled.
--
-- An older binary ignores every object added here. While older instances
-- still run against this database (a rolling upgrade), they do not honour
-- revocation, disabled accounts or token ancestry, and they keep issuing
-- legacy cookies: drain them before relying on these controls. Like every
-- migration since 0.2.0, an older binary refuses to start once this one is
-- applied. Every statement is idempotent.

CREATE TABLE IF NOT EXISTS user_sessions (
    id              BIGSERIAL    PRIMARY KEY,
    token_hash      BYTEA        NOT NULL UNIQUE,
    user_id         BIGINT       NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    auth_method     TEXT         NOT NULL
                                 CHECK (auth_method IN ('password', 'setup', 'legacy', 'oidc', 'break_glass')),
    created_at      TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    last_seen_at    TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    expires_at      TIMESTAMPTZ  NOT NULL,
    idle_expires_at TIMESTAMPTZ  NULL,
    revoked_at      TIMESTAMPTZ  NULL,
    revoked_reason  TEXT         NULL,
    client_ip       INET         NULL,
    user_agent      TEXT         NULL
);
CREATE INDEX IF NOT EXISTS user_sessions_user_active
    ON user_sessions (user_id) WHERE revoked_at IS NULL;
CREATE INDEX IF NOT EXISTS user_sessions_expiry ON user_sessions (expires_at);

ALTER TABLE users ADD COLUMN IF NOT EXISTS disabled_at TIMESTAMPTZ;
ALTER TABLE users ADD COLUMN IF NOT EXISTS sessions_valid_after TIMESTAMPTZ;
ALTER TABLE users ADD COLUMN IF NOT EXISTS password_changed_at TIMESTAMPTZ;

ALTER TABLE personal_access_tokens
    ADD COLUMN IF NOT EXISTS parent_token_id BIGINT
        REFERENCES personal_access_tokens(id) ON DELETE CASCADE;
CREATE INDEX IF NOT EXISTS idx_personal_access_tokens_parent
    ON personal_access_tokens (parent_token_id) WHERE parent_token_id IS NOT NULL;

-- A constant default: a catalog change, no table rewrite.
ALTER TABLE change_requests
    ADD COLUMN IF NOT EXISTS requester_id_verified BOOLEAN NOT NULL DEFAULT false;

INSERT INTO settings (key, value)
VALUES ('sessions_v2_since', to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'))
ON CONFLICT (key) DO NOTHING;

-- Undo the rollback script's parking (see 6). Only that script writes the
-- prefix; a real Argon2 hash or token hash never starts with it.
UPDATE users
   SET password_hash = substr(password_hash, length('cg-disabled:') + 1)
 WHERE password_hash LIKE 'cg-disabled:%';
UPDATE personal_access_tokens
   SET token_hash = substr(token_hash, length('cg-disabled:') + 1)
 WHERE token_hash LIKE 'cg-disabled:%';
