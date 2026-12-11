-- OpenID Connect sign-in (v0.3.0 M1b, issue #106).
--
-- 1. identity_providers: one row per OpenID Connect provider. The engine is
--    generic; a preset only fills defaults (presets arrive in M2, so the
--    CHECK already lists them). slug appears in the provider's callback path
--    (/api/auth/oidc/<slug>/callback) and never changes. issuer is the exact
--    `iss` value and is unique: two providers can never claim one issuer
--    (mix-up defence). The client secret is either stored encrypted
--    (client_secret_enc, AES-256-GCM under CHECKGATE_SECRET_KEY, bound to the
--    row id) or read from the environment (secret_source = 'env':
--    CHECKGATE_OIDC_<SLUG>_CLIENT_SECRET or _FILE). It is never returned by
--    any API. signing_algs is the per-provider allow-list of asymmetric ID
--    token algorithms; symmetric (HS*) and unsigned tokens are never
--    accepted, whatever this column says.
--
-- 2. user_identities: an external identity linked to a Checkgate account.
--    The key is (issuer, subject) from a validated ID token, never an email
--    address. A person links an identity explicitly from My account; nothing
--    links automatically. UNIQUE (issuer, subject): an identity belongs to one
--    account. UNIQUE (user_id, provider_id): one identity per provider per
--    account. Deleting the account or the provider deletes its links.
--
-- 3. user_sessions.provider_id: the provider of an SSO session (NULL for every
--    other kind). Deleting or disabling a provider revokes its sessions first;
--    SET NULL only keeps the ended row for audit correlation.
--
-- 4. oidc_consumed_transactions: the hash of every sign-in or link
--    transaction that completed. A transaction completes at most once, on any
--    instance, even if the provider accepted an authorization code twice.
--    Rows older than a day are deleted by the hourly session cleanup.
--
-- An older binary ignores every object added here (it has no SSO). Rollback:
-- the tables may stay; scripts/rollback/v0.3.0-to-v0.2.1.sql removes only
-- the migration record, and starting 0.3.0 again reuses them. Every statement
-- is idempotent.

CREATE TABLE IF NOT EXISTS identity_providers (
    id                BIGSERIAL    PRIMARY KEY,
    slug              TEXT         NOT NULL UNIQUE
                                   CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,31}$'),
    display_name      TEXT         NOT NULL
                                   CHECK (char_length(display_name) BETWEEN 1 AND 64),
    preset            TEXT         NOT NULL DEFAULT 'generic'
                                   CHECK (preset IN ('generic', 'kanidm', 'keycloak', 'entra', 'okta', 'google')),
    issuer            TEXT         NOT NULL UNIQUE
                                   CHECK (char_length(issuer) BETWEEN 1 AND 512),
    client_id         TEXT         NOT NULL
                                   CHECK (char_length(client_id) BETWEEN 1 AND 256),
    client_secret_enc BYTEA        NULL,
    secret_source     TEXT         NOT NULL DEFAULT 'db'
                                   CHECK (secret_source IN ('db', 'env')),
    token_auth_method TEXT         NOT NULL DEFAULT 'client_secret_basic'
                                   CHECK (token_auth_method IN ('client_secret_basic', 'client_secret_post')),
    scopes            TEXT[]       NOT NULL DEFAULT ARRAY['openid', 'profile', 'email'],
    signing_algs      TEXT[]       NOT NULL DEFAULT ARRAY['RS256', 'ES256', 'EdDSA'],
    settings          JSONB        NOT NULL DEFAULT '{}',
    enabled           BOOLEAN      NOT NULL DEFAULT false,
    created_at        TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ  NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS user_identities (
    id            BIGSERIAL    PRIMARY KEY,
    user_id       BIGINT       NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider_id   BIGINT       NOT NULL REFERENCES identity_providers(id) ON DELETE CASCADE,
    issuer        TEXT         NOT NULL,
    subject       TEXT         NOT NULL CHECK (char_length(subject) BETWEEN 1 AND 255),
    email_at_link TEXT         NULL,
    linked_at     TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    last_login_at TIMESTAMPTZ  NULL,
    UNIQUE (issuer, subject),
    UNIQUE (user_id, provider_id)
);
CREATE INDEX IF NOT EXISTS user_identities_provider ON user_identities (provider_id);

ALTER TABLE user_sessions
    ADD COLUMN IF NOT EXISTS provider_id BIGINT
        REFERENCES identity_providers(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS user_sessions_provider_active
    ON user_sessions (provider_id) WHERE provider_id IS NOT NULL AND revoked_at IS NULL;

CREATE TABLE IF NOT EXISTS oidc_consumed_transactions (
    txn_hash    BYTEA        PRIMARY KEY,
    consumed_at TIMESTAMPTZ  NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS oidc_consumed_transactions_time
    ON oidc_consumed_transactions (consumed_at);
