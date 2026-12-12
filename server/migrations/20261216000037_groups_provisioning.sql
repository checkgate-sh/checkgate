-- Groups, identity-provider group mapping, just-in-time provisioning and
-- recovery approval (v0.3.0 M4).
--
-- 1. groups: workspace groups. A group holds project roles only
--    (group_project_roles); it can never make anyone a workspace
--    administrator or give emergency access. At most 500 (enforced by the
--    server).
--
-- 2. group_members: who is in a group, and why. provider_id NULL = added by
--    an administrator (a manual membership, no expiry). provider_id set = the
--    membership comes from that identity provider's group or role claim at
--    sign-in (an external membership): it always has expires_at (sign-in time
--    + the provider's group_grant_hours) and is replaced at every sign-in
--    through that provider. A person can be in a group both ways; each row is
--    kept and removed on its own. Expired rows grant nothing (every
--    permission query filters them) and are deleted by the hourly cleanup.
--
-- 3. group_project_roles: the role a group has in a project (built-in or
--    custom). Effective permissions in a project = the direct membership's
--    role OR every role of the person's unexpired groups there.
--
-- 4. idp_group_mappings: (provider, claim, value) -> group. claim is
--    'groups' or 'roles': the provider's configured claim of that kind,
--    validated by the M2 extraction (never email, name or another
--    user-editable claim). Scoped by provider: the same value from two
--    providers never matches the other's mapping.
--
-- 5. idp_group_sync: per person and provider, the last group
--    synchronization: when, the start of the newest sign-in applied (a
--    sign-in that started earlier and finishes later is refused), the outcome
--    and how many groups it gave. users.group_sync_not_before: no sign-in
--    that started at or before this time may add external memberships (set
--    when an administrator removes them, disables or reactivates the
--    account). Both compare the server's own clock (the sign-in transaction's
--    start), never the provider's `iat`.
--
-- 6. identity_providers.jit_mode ('off' by default, 'claim' or 'tenant'),
--    jit_values (claim values that admit, for 'claim'), group_grant_hours
--    (1–720, default 24): just-in-time accounts and how long external
--    memberships last without a new sign-in (also for personal access
--    tokens: a token never extends them).
--
-- 7. sso_recovery_requests: a sign-in invite for an administrator (or an
--    emergency administrator) needs another administrator's approval. The
--    requester holds the code (sso_link_invites.recovery_request_id links
--    it to the request); it works only once an independent administrator
--    approved the request. The approver never sees it.
--    user_identities.via_invite: the identity was linked by redeeming an
--    invite that no second administrator approved. When the account becomes
--    an administrator or gets emergency access, such identities are
--    unlinked: one administrator cannot prepare a takeover through an
--    ordinary invite and a later promotion.
--
-- An older binary ignores every object here: 0.2.1 reads project_members
-- only, so group grants give nothing there (never more). Rollback:
-- scripts/rollback/v0.3.0-to-v0.2.1.sql moves group grants to
-- rollback_parked_group_grants and deletes external memberships, so starting
-- 0.3.0 again cannot bring back a grant someone lost meanwhile. Every
-- statement is idempotent.

CREATE TABLE IF NOT EXISTS groups (
    id          BIGSERIAL    PRIMARY KEY,
    name        TEXT         NOT NULL CHECK (char_length(name) BETWEEN 1 AND 64),
    description TEXT         NOT NULL DEFAULT '' CHECK (char_length(description) <= 500),
    created_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    updated_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX IF NOT EXISTS groups_name_unique ON groups (lower(name));

CREATE TABLE IF NOT EXISTS group_members (
    group_id    BIGINT       NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    user_id     BIGINT       NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider_id BIGINT       NULL REFERENCES identity_providers(id) ON DELETE CASCADE,
    expires_at  TIMESTAMPTZ  NULL,
    added_at    TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    added_by    BIGINT       NULL,
    CHECK ((provider_id IS NULL) = (expires_at IS NULL))
);
-- One manual row and one row per provider for a person in a group.
CREATE UNIQUE INDEX IF NOT EXISTS group_members_manual
    ON group_members (group_id, user_id) WHERE provider_id IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS group_members_external
    ON group_members (group_id, user_id, provider_id) INCLUDE (expires_at)
    WHERE provider_id IS NOT NULL;
-- Permission checks start from the person; listings and stream signals from
-- the group.
CREATE INDEX IF NOT EXISTS group_members_user ON group_members (user_id, group_id);
CREATE INDEX IF NOT EXISTS group_members_group ON group_members (group_id);
CREATE INDEX IF NOT EXISTS group_members_provider
    ON group_members (provider_id, user_id) WHERE provider_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS group_members_expiry
    ON group_members (expires_at) WHERE expires_at IS NOT NULL;

-- Effective grants filter the direct branch by person (`user_id = $1`): the
-- primary key (project_id, user_id) cannot serve that, and without this
-- index the project list, streams and SDK health would scan every
-- membership (G10, M4).
CREATE INDEX IF NOT EXISTS project_members_user ON project_members (user_id);

CREATE TABLE IF NOT EXISTS group_project_roles (
    group_id    BIGINT       NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    project_id  UUID         NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    role_id     BIGINT       NOT NULL REFERENCES roles(id) ON DELETE RESTRICT,
    created_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    created_by  BIGINT       NULL,
    PRIMARY KEY (group_id, project_id)
);
CREATE INDEX IF NOT EXISTS group_project_roles_project ON group_project_roles (project_id);
CREATE INDEX IF NOT EXISTS group_project_roles_role ON group_project_roles (role_id);

CREATE TABLE IF NOT EXISTS idp_group_mappings (
    id          BIGSERIAL    PRIMARY KEY,
    provider_id BIGINT       NOT NULL REFERENCES identity_providers(id) ON DELETE CASCADE,
    claim       TEXT         NOT NULL CHECK (claim IN ('groups', 'roles')),
    value       TEXT         NOT NULL CHECK (char_length(value) BETWEEN 1 AND 256),
    group_id    BIGINT       NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    created_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    created_by  BIGINT       NULL,
    UNIQUE (provider_id, claim, value, group_id)
);
CREATE INDEX IF NOT EXISTS idp_group_mappings_group ON idp_group_mappings (group_id);

CREATE TABLE IF NOT EXISTS idp_group_sync (
    user_id         BIGINT       NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider_id     BIGINT       NOT NULL REFERENCES identity_providers(id) ON DELETE CASCADE,
    sign_in_started_at TIMESTAMPTZ NULL,
    synced_at       TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    status          TEXT         NOT NULL,
    groups          INTEGER      NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, provider_id)
);
CREATE INDEX IF NOT EXISTS idp_group_sync_provider ON idp_group_sync (provider_id, status);

ALTER TABLE users ADD COLUMN IF NOT EXISTS group_sync_not_before TIMESTAMPTZ NULL;
-- Who created the account: NULL (an administrator, setup) or the provider
-- that provisioned it just in time.
ALTER TABLE users ADD COLUMN IF NOT EXISTS provisioned_by_provider BIGINT NULL
    REFERENCES identity_providers(id) ON DELETE SET NULL;

ALTER TABLE identity_providers
    ADD COLUMN IF NOT EXISTS jit_mode TEXT NOT NULL DEFAULT 'off'
        CHECK (jit_mode IN ('off', 'claim', 'tenant'));
ALTER TABLE identity_providers
    ADD COLUMN IF NOT EXISTS jit_values TEXT[] NOT NULL DEFAULT '{}'
        CHECK (cardinality(jit_values) <= 50);
ALTER TABLE identity_providers
    ADD COLUMN IF NOT EXISTS group_grant_hours INTEGER NOT NULL DEFAULT 24
        CHECK (group_grant_hours BETWEEN 1 AND 720);

CREATE TABLE IF NOT EXISTS sso_recovery_requests (
    id           BIGSERIAL    PRIMARY KEY,
    user_id      BIGINT       NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    requested_by BIGINT       NULL REFERENCES users(id) ON DELETE SET NULL,
    reason       TEXT         NOT NULL DEFAULT '' CHECK (char_length(reason) <= 500),
    created_at   TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    expires_at   TIMESTAMPTZ  NOT NULL,
    decided_by   BIGINT       NULL REFERENCES users(id) ON DELETE SET NULL,
    decided_at   TIMESTAMPTZ  NULL,
    outcome      TEXT         NULL CHECK (outcome IN ('approved', 'rejected', 'cancelled'))
);
CREATE INDEX IF NOT EXISTS sso_recovery_requests_user ON sso_recovery_requests (user_id);
ALTER TABLE sso_link_invites
    ADD COLUMN IF NOT EXISTS recovery_request_id BIGINT NULL
        REFERENCES sso_recovery_requests(id) ON DELETE SET NULL;

-- The provider page lists its recent provisioning and synchronization
-- events: a small partial index instead of scanning the audit log.
CREATE INDEX IF NOT EXISTS audit_events_sso_groups
    ON audit_events (occurred_at DESC)
    WHERE action IN ('auth.sso.provision', 'auth.sso.group_sync');

ALTER TABLE user_identities ADD COLUMN IF NOT EXISTS via_invite BOOLEAN NOT NULL DEFAULT false;
