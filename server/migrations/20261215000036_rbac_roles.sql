-- Permission-based authorization, custom roles and protected environments
-- (v0.3.0 M3).
--
-- 1. roles: named sets of project permissions. Three built-in rows
--    (builtin_key 'viewer', 'editor', 'admin') and up to 50 custom ones. The
--    permissions of a built-in role come from the server code, not from this
--    table (its `permissions` column is an informational copy), so they cannot
--    be edited here and a later release can extend them. A custom role's
--    permissions are validated against the catalog when written and read
--    fail-closed (an identifier this binary does not know grants nothing).
--
-- 2. project_members.role_id: the role of the membership. `role` (TEXT) stays
--    and is always written: the built-in key, or 'viewer' for a custom role,
--    so an older binary reading it during a rolling upgrade or after a
--    rollback sees a value that grants no more than the real role.
--
-- 3. Decision D-07: in v0.2.1 a project 'admin' had exactly an editor's rights
--    (finding S-05, verified against the recorded authorization matrix). Its
--    built-in successor, Project admin, can manage members, environments and
--    SDK keys. Existing project admins are therefore rewritten to 'editor'
--    (unchanged effective rights) and listed in rbac_d07_project_admins, which
--    the rollback script uses to restore the label.
--
-- 4. A trigger keeps role_id in step with every membership write that does
--    not come from 0.3.0's membership handlers (an older binary during a
--    rolling upgrade): role_id follows the label, and 'admin' (an editor in
--    0.2.x) is stored as an editor.
--
-- 5. environments.protected (default false: no environment is protected by
--    the upgrade). Flag and segment writes there need the permission
--    flag.write_protected. Independent of require_approval.
--
-- 6. scheduled_changes.created_by_user_id: who scheduled the change. The
--    scheduler re-checks that person's permissions when the change runs.
--    NULL for changes scheduled before 0.3.0: they run as before in an
--    unprotected environment and are held in a protected one.
--
-- Rollback: scripts/rollback/v0.3.0-to-v0.2.1.sql restores the D-07 labels,
-- drops the trigger, role_id and roles. Every statement here is idempotent.

CREATE TABLE IF NOT EXISTS roles (
    id          BIGSERIAL    PRIMARY KEY,
    builtin_key TEXT         NULL UNIQUE CHECK (builtin_key IN ('viewer', 'editor', 'admin')),
    name        TEXT         NOT NULL CHECK (char_length(name) BETWEEN 1 AND 64),
    description TEXT         NOT NULL DEFAULT '' CHECK (char_length(description) <= 500),
    permissions TEXT[]       NOT NULL CHECK (cardinality(permissions) <= 32),
    created_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    updated_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS roles_name_unique ON roles (lower(name));

INSERT INTO roles (builtin_key, name, description, permissions) VALUES
    ('viewer', 'Viewer', 'Read flags, segments, experiments, analytics and the audit log.',
     ARRAY['project.read', 'audit.read']),
    ('editor', 'Editor', 'Viewer, plus change flags in every environment, approve changes, and edit segments and experiments.',
     ARRAY['project.read', 'audit.read', 'flag.write', 'flag.write_protected', 'change.approve',
           'segment.write', 'experiment.write', 'analytics.ingest']),
    ('admin', 'Project admin', 'Editor, plus manage members, environments, SDK keys and the project itself.',
     ARRAY['project.read', 'audit.read', 'flag.write', 'flag.write_protected', 'change.approve',
           'segment.write', 'experiment.write', 'analytics.ingest', 'project.members.manage',
           'environment.manage', 'sdk_key.manage', 'project.manage'])
ON CONFLICT (builtin_key) DO UPDATE
    SET name = EXCLUDED.name, description = EXCLUDED.description, permissions = EXCLUDED.permissions;

ALTER TABLE project_members
    ADD COLUMN IF NOT EXISTS role_id BIGINT NULL REFERENCES roles(id) ON DELETE RESTRICT;

-- D-07, before the backfill: only rows not yet migrated (role_id IS NULL).
CREATE TABLE IF NOT EXISTS rbac_d07_project_admins (
    project_id  UUID         NOT NULL,
    user_id     BIGINT       NOT NULL,
    migrated_at TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    PRIMARY KEY (project_id, user_id)
);

INSERT INTO rbac_d07_project_admins (project_id, user_id)
SELECT project_id, user_id FROM project_members WHERE role = 'admin' AND role_id IS NULL
ON CONFLICT DO NOTHING;

UPDATE project_members SET role = 'editor' WHERE role = 'admin' AND role_id IS NULL;

UPDATE project_members pm
   SET role_id = r.id
  FROM roles r
 WHERE pm.role_id IS NULL AND r.builtin_key = pm.role;

CREATE OR REPLACE FUNCTION project_members_legacy_role() RETURNS trigger AS $$
BEGIN
    -- 0.3.0 marks its own membership writes (SET LOCAL
    -- checkgate.rbac_writer = 'm3'). Any other write comes from a binary that
    -- only knows `role`: its intent is the label, so role_id follows it even
    -- when the label did not change (an old instance "setting" viewer on a
    -- custom-role member, labelled viewer, means viewer). Its 'admin' had an
    -- editor's rights (D-07).
    IF current_setting('checkgate.rbac_writer', true) IS DISTINCT FROM 'm3' THEN
        IF NEW.role = 'admin' THEN
            NEW.role := 'editor';
        END IF;
        SELECT id INTO NEW.role_id FROM roles WHERE builtin_key = NEW.role;
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS project_members_legacy_role ON project_members;
CREATE TRIGGER project_members_legacy_role
    BEFORE INSERT OR UPDATE ON project_members
    FOR EACH ROW EXECUTE FUNCTION project_members_legacy_role();

ALTER TABLE project_members ALTER COLUMN role_id SET NOT NULL;

-- Role usage ("who has this role?") and the in-use check before a delete.
CREATE INDEX IF NOT EXISTS project_members_role_id ON project_members (role_id);

ALTER TABLE environments ADD COLUMN IF NOT EXISTS protected BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE scheduled_changes ADD COLUMN IF NOT EXISTS created_by_user_id BIGINT NULL;
