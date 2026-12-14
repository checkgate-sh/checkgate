//! Authorization: the permission catalog, built-in roles and the checks every
//! handler uses (v0.3.0 M3).
//!
//! - **Default deny.** A principal holds a permission only through its
//!   workspace role (`admin` holds every permission in every project), the
//!   role of its membership in that project, or the roles its groups have
//!   there (M4). No grant, an unknown role or an unknown permission
//!   identifier grants nothing.
//! - **Effective grants** ([`effective_grants_sql`]) are the one source of
//!   project access: a direct membership and every unexpired group
//!   membership's group grant; their permissions are OR-ed. Every check,
//!   list, stream and health read goes through it. Groups hold project roles
//!   only: no group, mapping or claim can make anyone a workspace admin.
//! - **One query per check**, no cache: a role edit, membership change or
//!   demotion applies to the next request on every instance, and to writes
//!   already in flight: every write re-reads the caller's permissions under
//!   lock before it commits ([`require_locked`], [`project_permissions_locked`]).
//! - **Workspace-scope permissions** (users, roles, projects, single sign-on,
//!   webhooks, integrations) are held by workspace admins only and cannot be
//!   put in a role (decision D-11 for webhooks and integrations).
//! - **Built-in roles** (Viewer, Editor, Project admin) take their permissions
//!   from [`BuiltinRole::permissions`], never from the database: they cannot
//!   be edited.
//! - **Custom roles** hold project permissions only, always include
//!   [`Permission::ProjectRead`], and may be assigned only by someone who
//!   holds every permission they grant ([`may_grant`]).
//! - **Service accounts** (M5, decision M5-1) hold project roles through
//!   `service_account_project_roles`, read in the same
//!   [`effective_grants_sql`] (their ids never equal a person's). Whatever
//!   the role, their permissions are capped by [`SERVICE_CEILING`]: never
//!   approve, never administer members, SDK keys, environments or the
//!   project. They are never workspace admins.
//! - **Protected environments**: flag and segment writes need
//!   [`Permission::FlagWriteProtected`] there instead of
//!   [`Permission::FlagWrite`]. Handlers check it again under the
//!   environment lock, so a concurrent protection change cannot slip a write
//!   through.

use axum::http::StatusCode;
use sqlx::Row;
use tracing::{error, warn};

use crate::auth::{AuthContext, SessionClaims, get_session_claims};

// ---------------------------------------------------------------------------
// Catalog
// ---------------------------------------------------------------------------

/// Where a permission applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// The whole workspace. Held by workspace admins only.
    Workspace,
    /// One project, through a membership role.
    Project,
}

/// Every permission the server checks. Identifiers are stable API values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Permission {
    // Workspace scope.
    /// Create, disable, delete accounts and change workspace roles.
    WorkspaceUsersManage,
    /// Create, edit and delete custom roles.
    WorkspaceRolesManage,
    /// Create projects.
    WorkspaceProjectsCreate,
    /// Single sign-on providers, enforcement, emergency access, invites.
    WorkspaceSsoManage,
    /// Create, edit and delete groups and their members; map identity
    /// provider groups to them (M4).
    WorkspaceGroupsManage,
    /// Webhooks of every environment (D-11: not delegated in v0.3.0).
    WebhookManage,
    /// Chat integrations of every environment (D-11).
    IntegrationManage,
    // Project scope.
    /// Read the project: flags, segments, experiments, analytics, change
    /// requests, schedules, members, environments, SDK key prefixes, webhook
    /// and integration lists. Every role includes it.
    ProjectRead,
    /// Read the flag audit log of the project's environments.
    AuditRead,
    /// Create, change, delete, archive, promote and schedule flags in
    /// unprotected environments.
    FlagWrite,
    /// The same in protected environments (and segment writes there).
    FlagWriteProtected,
    /// Approve or reject change requests made by someone else.
    ChangeApprove,
    /// Create, change and delete segments.
    SegmentWrite,
    /// Create, change and delete experiments.
    ExperimentWrite,
    /// Report impressions and goal events with a user credential.
    AnalyticsIngest,
    /// Add, change and remove members of the project.
    MembersManage,
    /// Create and delete environments, the default, approval and protection.
    EnvironmentManage,
    /// Create and revoke SDK keys.
    SdkKeyManage,
    /// Rename and delete the project.
    ProjectManage,
}

impl Permission {
    /// The whole catalog, in display order.
    pub(crate) const ALL: [Permission; 19] = [
        Permission::WorkspaceUsersManage,
        Permission::WorkspaceRolesManage,
        Permission::WorkspaceProjectsCreate,
        Permission::WorkspaceSsoManage,
        Permission::WorkspaceGroupsManage,
        Permission::WebhookManage,
        Permission::IntegrationManage,
        Permission::ProjectRead,
        Permission::AuditRead,
        Permission::FlagWrite,
        Permission::FlagWriteProtected,
        Permission::ChangeApprove,
        Permission::SegmentWrite,
        Permission::ExperimentWrite,
        Permission::AnalyticsIngest,
        Permission::MembersManage,
        Permission::EnvironmentManage,
        Permission::SdkKeyManage,
        Permission::ProjectManage,
    ];

    /// The stable identifier (API, database, audit).
    pub(crate) fn id(self) -> &'static str {
        match self {
            Permission::WorkspaceUsersManage => "workspace.users.manage",
            Permission::WorkspaceRolesManage => "workspace.roles.manage",
            Permission::WorkspaceProjectsCreate => "workspace.projects.create",
            Permission::WorkspaceSsoManage => "workspace.sso.manage",
            Permission::WorkspaceGroupsManage => "workspace.groups.manage",
            Permission::WebhookManage => "webhook.manage",
            Permission::IntegrationManage => "integration.manage",
            Permission::ProjectRead => "project.read",
            Permission::AuditRead => "audit.read",
            Permission::FlagWrite => "flag.write",
            Permission::FlagWriteProtected => "flag.write_protected",
            Permission::ChangeApprove => "change.approve",
            Permission::SegmentWrite => "segment.write",
            Permission::ExperimentWrite => "experiment.write",
            Permission::AnalyticsIngest => "analytics.ingest",
            Permission::MembersManage => "project.members.manage",
            Permission::EnvironmentManage => "environment.manage",
            Permission::SdkKeyManage => "sdk_key.manage",
            Permission::ProjectManage => "project.manage",
        }
    }

    /// Parses an identifier; `None` for anything not in the catalog.
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub(crate) fn scope(self) -> Scope {
        match self {
            Permission::WorkspaceUsersManage
            | Permission::WorkspaceRolesManage
            | Permission::WorkspaceProjectsCreate
            | Permission::WorkspaceSsoManage
            | Permission::WorkspaceGroupsManage
            | Permission::WebhookManage
            | Permission::IntegrationManage => Scope::Workspace,
            Permission::ProjectRead
            | Permission::AuditRead
            | Permission::FlagWrite
            | Permission::FlagWriteProtected
            | Permission::ChangeApprove
            | Permission::SegmentWrite
            | Permission::ExperimentWrite
            | Permission::AnalyticsIngest
            | Permission::MembersManage
            | Permission::EnvironmentManage
            | Permission::SdkKeyManage
            | Permission::ProjectManage => Scope::Project,
        }
    }

    /// Whether a role may contain it: project permissions only.
    pub(crate) fn grantable(self) -> bool {
        self.scope() == Scope::Project
    }

    /// One line for the role editor.
    pub(crate) fn description(self) -> &'static str {
        match self {
            Permission::WorkspaceUsersManage => {
                "Create, disable and delete accounts; change workspace roles"
            }
            Permission::WorkspaceRolesManage => "Create, edit and delete custom roles",
            Permission::WorkspaceProjectsCreate => "Create projects",
            Permission::WorkspaceSsoManage => "Configure single sign-on and emergency access",
            Permission::WorkspaceGroupsManage => {
                "Create and edit groups; map identity provider groups to them"
            }
            Permission::WebhookManage => "Manage webhooks",
            Permission::IntegrationManage => "Manage chat integrations",
            Permission::ProjectRead => {
                "View flags, segments, experiments, analytics, members and environments"
            }
            Permission::AuditRead => "View the flag audit log",
            Permission::FlagWrite => "Change flags in unprotected environments",
            Permission::FlagWriteProtected => "Change flags and segments in protected environments",
            Permission::ChangeApprove => "Approve or reject other people's change requests",
            Permission::SegmentWrite => "Create, edit and delete segments",
            Permission::ExperimentWrite => "Create, edit and delete experiments",
            Permission::AnalyticsIngest => "Send impressions and events with a personal token",
            Permission::MembersManage => "Add, change and remove project members",
            Permission::EnvironmentManage => {
                "Create and delete environments; set approval and protection"
            }
            Permission::SdkKeyManage => "Create and revoke SDK keys",
            Permission::ProjectManage => "Rename and delete the project",
        }
    }

    fn bit(self) -> u32 {
        self.bit_const()
    }

    const fn bit_const(self) -> u32 {
        match self {
            Permission::WorkspaceUsersManage => 0x00001,
            Permission::WorkspaceRolesManage => 0x00002,
            Permission::WorkspaceProjectsCreate => 0x00004,
            Permission::WorkspaceSsoManage => 0x00008,
            Permission::WebhookManage => 0x00010,
            Permission::IntegrationManage => 0x00020,
            Permission::ProjectRead => 0x00040,
            Permission::AuditRead => 0x00080,
            Permission::FlagWrite => 0x00100,
            Permission::FlagWriteProtected => 0x00200,
            Permission::ChangeApprove => 0x00400,
            Permission::SegmentWrite => 0x00800,
            Permission::ExperimentWrite => 0x01000,
            Permission::AnalyticsIngest => 0x02000,
            Permission::MembersManage => 0x04000,
            Permission::EnvironmentManage => 0x08000,
            Permission::SdkKeyManage => 0x10000,
            Permission::ProjectManage => 0x20000,
            Permission::WorkspaceGroupsManage => 0x40000,
        }
    }
}

/// A set of permissions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PermissionSet(u32);

impl PermissionSet {
    pub(crate) const EMPTY: PermissionSet = PermissionSet(0);

    /// Every permission: a workspace admin.
    pub(crate) fn all() -> Self {
        Self::of(&Permission::ALL)
    }

    pub(crate) fn of(permissions: &[Permission]) -> Self {
        PermissionSet(permissions.iter().fold(0, |acc, p| acc | p.bit()))
    }

    /// Reads stored identifiers. Unknown ones and workspace-scope ones are
    /// ignored (a newer release's identifier after a rollback grants
    /// nothing), and a set without [`Permission::ProjectRead`] is empty:
    /// every role must include it.
    pub(crate) fn from_stored<'a>(ids: impl IntoIterator<Item = &'a str>) -> Self {
        let set = PermissionSet(
            ids.into_iter()
                .filter_map(Permission::from_id)
                .filter(|p| p.grantable())
                .fold(0, |acc, p| acc | p.bit()),
        );
        if set.contains(Permission::ProjectRead) {
            set
        } else {
            Self::EMPTY
        }
    }

    pub(crate) fn contains(self, permission: Permission) -> bool {
        self.0 & permission.bit() != 0
    }

    pub(crate) fn is_subset_of(self, other: PermissionSet) -> bool {
        self.0 & !other.0 == 0
    }

    /// What both sets hold.
    #[must_use]
    pub(crate) fn intersect(self, other: PermissionSet) -> PermissionSet {
        PermissionSet(self.0 & other.0)
    }

    /// Both sets: what a person holds through several grants.
    #[must_use]
    pub(crate) fn union(self, other: PermissionSet) -> PermissionSet {
        PermissionSet(self.0 | other.0)
    }

    #[cfg(test)]
    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Identifiers in catalog order.
    pub(crate) fn ids(self) -> Vec<&'static str> {
        Permission::ALL
            .into_iter()
            .filter(|p| self.contains(*p))
            .map(Permission::id)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Roles
// ---------------------------------------------------------------------------

/// The built-in project roles. Immutable: defined here only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuiltinRole {
    Viewer,
    Editor,
    /// Project admin. Stored as `admin`; in v0.2.1 a project `admin` had an
    /// editor's rights, and existing ones were migrated to `editor` (D-07).
    Admin,
}

impl BuiltinRole {
    pub(crate) const ALL: [BuiltinRole; 3] =
        [BuiltinRole::Viewer, BuiltinRole::Editor, BuiltinRole::Admin];

    /// The stored and API value (`project_members.role`, `roles.builtin_key`).
    pub(crate) fn key(self) -> &'static str {
        match self {
            BuiltinRole::Viewer => "viewer",
            BuiltinRole::Editor => "editor",
            BuiltinRole::Admin => "admin",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.key() == key)
    }

    pub(crate) fn permissions(self) -> PermissionSet {
        use Permission as P;
        const VIEWER: [Permission; 2] = [P::ProjectRead, P::AuditRead];
        const EDITOR: [Permission; 8] = [
            P::ProjectRead,
            P::AuditRead,
            P::FlagWrite,
            P::FlagWriteProtected,
            P::ChangeApprove,
            P::SegmentWrite,
            P::ExperimentWrite,
            P::AnalyticsIngest,
        ];
        const ADMIN: [Permission; 12] = [
            P::ProjectRead,
            P::AuditRead,
            P::FlagWrite,
            P::FlagWriteProtected,
            P::ChangeApprove,
            P::SegmentWrite,
            P::ExperimentWrite,
            P::AnalyticsIngest,
            P::MembersManage,
            P::EnvironmentManage,
            P::SdkKeyManage,
            P::ProjectManage,
        ];
        match self {
            BuiltinRole::Viewer => PermissionSet::of(&VIEWER),
            BuiltinRole::Editor => PermissionSet::of(&EDITOR),
            BuiltinRole::Admin => PermissionSet::of(&ADMIN),
        }
    }
}

/// SQL condition (roles aliased `r`) that holds exactly when
/// [`role_permissions`] of the row includes [`Permission::ProjectRead`]:
/// the built-in keys this binary knows (an unknown key reads as empty), and
/// a custom role whose stored set includes `project.read` (a set without it
/// reads as empty). Membership-based reads that list projects or
/// environments (project list, streams, SDK health) use it so that they
/// agree with [`env_access`] on who may read. Group grants (M4) change
/// the membership source of these queries too (they no longer join
/// `project_members` directly), not only this condition: they read
/// [`effective_grants_sql`].
macro_rules! role_reads_project_sql {
    () => {
        "(r.builtin_key IN ('viewer', 'editor', 'admin') \
          OR (r.builtin_key IS NULL AND 'project.read' = ANY (r.permissions)))"
    };
}
pub(crate) use role_reads_project_sql;

/// Every project grant as rows `(user_id, project_id, role_id, group_id)`:
/// direct memberships (`group_id` NULL), the group grants of every
/// unexpired group membership (manual, or from an identity provider until
/// its `expires_at`), and service-account grants (M5: `user_id` is then the
/// service account's id, from the same sequence as people's, so a filter on
/// a person's id never matches one). Use it as a derived table (`… FROM <this> g …`) and
/// filter on `g.user_id` and/or `g.project_id`: PostgreSQL pushes the
/// conditions into both branches (indexes `project_members` PK,
/// `group_members_user`, `group_project_roles` PK and `_project`). A person
/// in several groups has several rows for one project; their permissions
/// are OR-ed ([`PermissionSet::union`]). Count projects with `DISTINCT`.
macro_rules! effective_grants_sql {
    () => {
        "(SELECT pm.user_id, pm.project_id, pm.role_id, NULL::bigint AS group_id \
            FROM project_members pm \
          UNION ALL \
          SELECT gm.user_id, gpr.project_id, gpr.role_id, gpr.group_id \
            FROM group_members gm \
            JOIN group_project_roles gpr ON gpr.group_id = gm.group_id \
           WHERE gm.expires_at IS NULL OR gm.expires_at > NOW() \
          UNION ALL \
          SELECT sapr.service_account_id, sapr.project_id, sapr.role_id, NULL::bigint \
            FROM service_account_project_roles sapr)"
    };
}
pub(crate) use effective_grants_sql;

/// OR of the permissions of `(builtin_key, permissions)` rows.
fn fold_rows(rows: &[sqlx::postgres::PgRow]) -> PermissionSet {
    rows.iter().fold(PermissionSet::EMPTY, |acc, row| {
        let builtin: Option<String> = row.get("builtin_key");
        let stored: Option<Vec<String>> = row.get("permissions");
        stored.map_or(acc, |stored| {
            acc.union(role_permissions(builtin.as_deref(), &stored))
        })
    })
}

/// The permissions of a role row: built-in from code, custom from storage.
pub(crate) fn role_permissions(builtin_key: Option<&str>, stored: &[String]) -> PermissionSet {
    match builtin_key {
        Some(key) => {
            BuiltinRole::from_key(key).map_or(PermissionSet::EMPTY, BuiltinRole::permissions)
        }
        None => PermissionSet::from_stored(stored.iter().map(String::as_str)),
    }
}

/// The value written to `project_members.role` next to `role_id`: what an
/// older binary will read. A custom role reads as `viewer`, the smallest
/// 0.2.x role. A 0.2.x viewer also reads the audit log, so for a custom role
/// without [`Permission::AuditRead`] the label is more than the role: 0.3.0
/// never reads it, and the rollback script removes such memberships instead
/// of leaving them as viewers (M3-F). During a rolling upgrade a 0.2.x
/// instance shows them the audit log (documented: drain old instances).
pub(crate) fn legacy_role_label(builtin_key: Option<&str>) -> &'static str {
    builtin_key
        .and_then(BuiltinRole::from_key)
        .map_or(BuiltinRole::Viewer.key(), BuiltinRole::key)
}

// ---------------------------------------------------------------------------
// Workspace role
// ---------------------------------------------------------------------------

/// The workspace role. Stored as `users.role`: `admin`, or `editor` /
/// `viewer` (both mean member: they grant nothing at workspace scope, S-06).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceRole {
    Admin,
    Member,
}

impl WorkspaceRole {
    pub(crate) fn from_stored(role: &str) -> Self {
        if role == "admin" {
            WorkspaceRole::Admin
        } else {
            WorkspaceRole::Member
        }
    }
}

/// Whether the caller is a workspace admin (holds every permission). A
/// service account never is.
pub(crate) fn is_workspace_admin(claims: &SessionClaims) -> bool {
    !claims.is_service() && WorkspaceRole::from_stored(&claims.role) == WorkspaceRole::Admin
}

/// The most a service account can hold in a project, whatever its role
/// (decision M5-1): project permissions without
/// [`Permission::ChangeApprove`] (automation never approves),
/// [`Permission::MembersManage`] (no identity administration),
/// [`Permission::SdkKeyManage`] (no minting credentials),
/// [`Permission::EnvironmentManage`] and [`Permission::ProjectManage`] (no
/// removing approval or protection, no deleting what they guard).
pub(crate) const SERVICE_CEILING: PermissionSet = PermissionSet(
    Permission::ProjectRead.bit_const()
        | Permission::AuditRead.bit_const()
        | Permission::FlagWrite.bit_const()
        | Permission::FlagWriteProtected.bit_const()
        | Permission::SegmentWrite.bit_const()
        | Permission::ExperimentWrite.bit_const()
        | Permission::AnalyticsIngest.bit_const(),
);

/// `permissions` as the principal may use them: capped by
/// [`SERVICE_CEILING`] for a service account.
pub(crate) fn for_principal(permissions: PermissionSet, service: bool) -> PermissionSet {
    if service {
        permissions.intersect(SERVICE_CEILING)
    } else {
        permissions
    }
}

/// Workspace-scope check.
pub(crate) fn require_workspace(
    claims: &SessionClaims,
    permission: Permission,
) -> Result<(), StatusCode> {
    debug_assert_eq!(permission.scope(), Scope::Workspace);
    if is_workspace_admin(claims) {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

/// The grant ceiling: `actor` may assign (or take away) a role only when it
/// holds every permission the role grants. Workspace admins hold all.
pub(crate) fn may_grant(actor: PermissionSet, role: PermissionSet) -> bool {
    role.is_subset_of(actor)
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

/// Whether `s` is a UUID in the 8-4-4-4-12 hex form. Malformed ids answer
/// `404` instead of a `500` from a failed `::uuid` cast (finding S-12).
pub(crate) fn is_uuid(s: &str) -> bool {
    // Runs on every project and environment route: no allocation.
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn db_error(what: &'static str) -> impl Fn(sqlx::Error) -> StatusCode {
    move |e| {
        error!(error = %e, "{what}");
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

/// The caller's access to one environment. A missing environment gives a
/// workspace admin every permission (the handler answers `404` or an empty
/// list, as before M3) and anyone else none.
#[derive(Clone, Debug)]
pub(crate) struct EnvAccess {
    pub permissions: PermissionSet,
    /// `environments.protected` when read (not locked: writes check again
    /// under [`crate::api::flags::lock_environment_state`]).
    pub protected: bool,
}

impl EnvAccess {
    pub(crate) fn has(&self, permission: Permission) -> bool {
        self.permissions.contains(permission)
    }

    pub(crate) fn require(&self, permission: Permission) -> Result<(), StatusCode> {
        if self.has(permission) {
            Ok(())
        } else {
            Err(StatusCode::FORBIDDEN)
        }
    }

    /// Flag (and segment) writes: [`Permission::FlagWriteProtected`] in a
    /// protected environment, [`Permission::FlagWrite`] elsewhere.
    pub(crate) fn require_flag_write(&self, protected: bool) -> Result<(), StatusCode> {
        self.require(flag_write_permission(protected))
    }

    /// For writes that are not flag writes but change what a protected
    /// environment serves (segments, environment deletion): in a protected
    /// environment they also need [`Permission::FlagWriteProtected`].
    pub(crate) fn require_protected_write(&self, protected: bool) -> Result<(), StatusCode> {
        if protected {
            self.require(Permission::FlagWriteProtected)
        } else {
            Ok(())
        }
    }
}

/// Whether `permissions` allow destroying an environment's flags (deleting
/// the environment, or the project that holds it): the flag write the
/// environment needs, and, where changes need approval, the right to
/// approve. Otherwise deleting and re-creating an environment would bypass
/// its approval or protection (review F1).
pub(crate) fn may_destroy_environment(
    permissions: PermissionSet,
    protected: bool,
    require_approval: bool,
) -> bool {
    permissions.contains(flag_write_permission(protected))
        && (!require_approval || permissions.contains(Permission::ChangeApprove))
}

pub(crate) fn flag_write_permission(protected: bool) -> Permission {
    if protected {
        Permission::FlagWriteProtected
    } else {
        Permission::FlagWrite
    }
}

/// Resolves the caller's permissions in the project of `env_id` and requires
/// `needed`. SDK keys and anonymous callers get `403` (callers that accept
/// SDK keys check them before). One query.
pub(crate) async fn env_access(
    db: &sqlx::PgPool,
    ctx: &AuthContext,
    env_id: &str,
    needed: Permission,
) -> Result<EnvAccess, StatusCode> {
    let claims = get_session_claims(ctx).ok_or(StatusCode::FORBIDDEN)?;
    let access = env_access_of(db, &claims, env_id).await?;
    if !access.has(needed) {
        warn!(
            user_id = claims.user_id,
            env_id = %env_id,
            permission = needed.id(),
            "Forbidden: missing permission"
        );
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(access)
}

async fn env_access_of(
    db: &sqlx::PgPool,
    claims: &SessionClaims,
    env_id: &str,
) -> Result<EnvAccess, StatusCode> {
    let admin = is_workspace_admin(claims);
    if !is_uuid(env_id) {
        return if admin {
            Err(StatusCode::NOT_FOUND)
        } else {
            Err(StatusCode::FORBIDDEN)
        };
    }
    // One row per grant (direct and per group), or one row of NULLs when
    // the caller has none; no row when the environment does not exist.
    let rows = sqlx::query(concat!(
        "SELECT e.protected, r.builtin_key, r.permissions \
         FROM environments e \
         LEFT JOIN ",
        effective_grants_sql!(),
        " g ON g.project_id = e.project_id AND g.user_id = $2 \
         LEFT JOIN roles r ON r.id = g.role_id \
         WHERE e.id = $1::uuid"
    ))
    .bind(env_id)
    .bind(claims.user_id)
    .fetch_all(db)
    .await
    .map_err(db_error("Permission lookup failed"))?;
    let Some(row) = rows.first() else {
        // No such environment: only a workspace admin goes on (to the
        // handler's own 404 or empty answer), as before M3.
        return Ok(EnvAccess {
            permissions: if admin {
                PermissionSet::all()
            } else {
                PermissionSet::EMPTY
            },
            protected: false,
        });
    };
    let permissions = if admin {
        PermissionSet::all()
    } else {
        for_principal(fold_rows(&rows), claims.is_service())
    };
    Ok(EnvAccess {
        permissions,
        protected: row.get("protected"),
    })
}

/// The caller's permissions in a project. A workspace admin holds all of
/// them, even for a project id that does not exist (the handler answers).
pub(crate) async fn project_permissions(
    db: &sqlx::PgPool,
    claims: &SessionClaims,
    project_id: &str,
) -> Result<PermissionSet, StatusCode> {
    if is_workspace_admin(claims) {
        return if is_uuid(project_id) {
            Ok(PermissionSet::all())
        } else {
            Err(StatusCode::NOT_FOUND)
        };
    }
    if !is_uuid(project_id) {
        return Err(StatusCode::FORBIDDEN);
    }
    let rows = sqlx::query(concat!(
        "SELECT r.builtin_key, r.permissions FROM ",
        effective_grants_sql!(),
        " g JOIN roles r ON r.id = g.role_id \
         WHERE g.project_id = $1::uuid AND g.user_id = $2"
    ))
    .bind(project_id)
    .bind(claims.user_id)
    .fetch_all(db)
    .await
    .map_err(db_error("Permission lookup failed"))?;
    Ok(for_principal(fold_rows(&rows), claims.is_service()))
}

/// [`project_permissions`] and require `needed`.
pub(crate) async fn project_access(
    db: &sqlx::PgPool,
    ctx: &AuthContext,
    project_id: &str,
    needed: Permission,
) -> Result<(SessionClaims, PermissionSet), StatusCode> {
    let claims = get_session_claims(ctx).ok_or(StatusCode::FORBIDDEN)?;
    let permissions = project_permissions(db, &claims, project_id).await?;
    if !permissions.contains(needed) {
        warn!(
            user_id = claims.user_id,
            project_id = %project_id,
            permission = needed.id(),
            "Forbidden: missing permission"
        );
        return Err(StatusCode::FORBIDDEN);
    }
    Ok((claims, permissions))
}

/// The current permissions of `user_id` in `project_id`, read inside a
/// transaction and locking what they derive from (`FOR SHARE` on the
/// account, its membership, its group memberships, their group grants and
/// the roles), so a concurrent demotion, role edit, membership change, group
/// removal or group grant change waits for this transaction. Used to
/// re-check a privilege-sensitive change at commit time. A disabled or
/// deleted account holds nothing.
///
/// Lock order: users → project_members → group_members → group_project_roles
/// → roles. For a service account (no `users` row; M5): service_accounts →
/// service_account_project_roles → roles, capped by [`SERVICE_CEILING`].
pub(crate) async fn project_permissions_locked(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
    project_id: &str,
) -> Result<PermissionSet, sqlx::Error> {
    let role: Option<Option<String>> = sqlx::query_scalar(
        "SELECT CASE WHEN disabled_at IS NULL THEN role END FROM users WHERE id = $1 FOR SHARE",
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    let role = match role {
        Some(Some(role)) => role,
        // A disabled account holds nothing.
        Some(None) => return Ok(PermissionSet::EMPTY),
        None => return service_permissions_locked(conn, user_id, project_id).await,
    };
    if WorkspaceRole::from_stored(&role) == WorkspaceRole::Admin {
        return Ok(PermissionSet::all());
    }
    // FOR SHARE cannot lock through a UNION: the direct membership and the
    // group grants are read (and locked) in two statements.
    let direct = sqlx::query(
        "SELECT r.builtin_key, r.permissions FROM project_members pm \
         JOIN roles r ON r.id = pm.role_id \
         WHERE pm.project_id = $1::uuid AND pm.user_id = $2 \
         FOR SHARE OF pm, r",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    let groups = sqlx::query(
        "SELECT r.builtin_key, r.permissions FROM group_members gm \
         JOIN group_project_roles gpr ON gpr.group_id = gm.group_id \
         JOIN roles r ON r.id = gpr.role_id \
         WHERE gm.user_id = $2 AND gpr.project_id = $1::uuid \
           AND (gm.expires_at IS NULL OR gm.expires_at > NOW()) \
         ORDER BY gm.group_id \
         FOR SHARE OF gm, gpr, r",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(fold_rows(&direct).union(fold_rows(&groups)))
}

/// [`project_permissions_locked`] for a service account: nothing when it
/// does not exist or is disabled.
async fn service_permissions_locked(
    conn: &mut sqlx::PgConnection,
    service_account_id: i64,
    project_id: &str,
) -> Result<PermissionSet, sqlx::Error> {
    let enabled: Option<bool> = sqlx::query_scalar(
        "SELECT disabled_at IS NULL FROM service_accounts WHERE id = $1 FOR SHARE",
    )
    .bind(service_account_id)
    .fetch_optional(&mut *conn)
    .await?;
    if enabled != Some(true) {
        return Ok(PermissionSet::EMPTY);
    }
    let rows = sqlx::query(
        "SELECT r.builtin_key, r.permissions FROM service_account_project_roles s \
         JOIN roles r ON r.id = s.role_id \
         WHERE s.service_account_id = $1 AND s.project_id = $2::uuid \
         FOR SHARE OF s, r",
    )
    .bind(service_account_id)
    .bind(project_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(fold_rows(&rows).intersect(SERVICE_CEILING))
}

/// Commit-time check for writes that change what an environment serves
/// (flags, segments, scheduled changes): after the caller has locked the
/// environment row, re-reads the caller's permissions locked
/// ([`env_permissions_locked`]) and requires every permission in `needed`.
/// A demotion, membership removal or role edit therefore either commits
/// before the write (which then sees it) or waits for the write to commit.
/// Lock order: environments → users → project_members → roles, the same as
/// approvals and the scheduler. The unlocked entry check stays: it refuses
/// most requests before a transaction is opened.
pub(crate) async fn require_locked(
    conn: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    env_id: &str,
    needed: &[Permission],
) -> Result<(), StatusCode> {
    let claims = get_session_claims(ctx).ok_or(StatusCode::FORBIDDEN)?;
    let permissions = env_permissions_locked(conn, claims.user_id, env_id)
        .await
        .map_err(|e| {
            // Not expected with the documented lock order; answered like the
            // membership handlers' deadlocks: try again.
            if e.as_database_error()
                .and_then(|d| d.code())
                .is_some_and(|c| c == "40P01")
            {
                warn!(env_id = %env_id, "Permission re-check: deadlock; answered 409");
                return StatusCode::CONFLICT;
            }
            db_error("Permission re-check failed")(e)
        })?;
    if let Some(missing) = needed.iter().find(|p| !permissions.contains(**p)) {
        warn!(
            user_id = claims.user_id,
            env_id = %env_id,
            permission = missing.id(),
            "Forbidden at commit: permission no longer held"
        );
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

/// [`project_permissions_locked`] for the project of an environment.
pub(crate) async fn env_permissions_locked(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
    env_id: &str,
) -> Result<PermissionSet, sqlx::Error> {
    let project: Option<String> =
        sqlx::query_scalar("SELECT project_id::text FROM environments WHERE id = $1::uuid")
            .bind(env_id)
            .fetch_optional(&mut *conn)
            .await?;
    match project {
        Some(project) => project_permissions_locked(conn, user_id, &project).await,
        None => Ok(PermissionSet::EMPTY),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, reason = "test code")]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_unique_and_round_trip() {
        let mut ids: Vec<&str> = Permission::ALL.iter().map(|p| p.id()).collect();
        for p in Permission::ALL {
            assert_eq!(Permission::from_id(p.id()), Some(p));
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), Permission::ALL.len());
        let bits: std::collections::HashSet<u32> =
            Permission::ALL.iter().map(|p| p.bit()).collect();
        assert_eq!(bits.len(), Permission::ALL.len());
        assert_eq!(Permission::from_id("flag.write "), None);
        assert_eq!(Permission::from_id("FLAG.WRITE"), None);
    }

    #[test]
    fn workspace_permissions_are_not_grantable() {
        for p in [
            Permission::WorkspaceUsersManage,
            Permission::WorkspaceRolesManage,
            Permission::WorkspaceProjectsCreate,
            Permission::WorkspaceSsoManage,
            Permission::WorkspaceGroupsManage,
            Permission::WebhookManage,
            Permission::IntegrationManage,
        ] {
            assert!(!p.grantable(), "{}", p.id());
        }
        // A custom role naming the group permission does not get it.
        let stored = PermissionSet::from_stored(["project.read", "workspace.groups.manage"]);
        assert!(!stored.contains(Permission::WorkspaceGroupsManage));
        let stored = PermissionSet::from_stored(["project.read", "webhook.manage"]);
        assert!(!stored.contains(Permission::WebhookManage));
    }

    #[test]
    fn stored_sets_fail_closed() {
        // Unknown identifiers grant nothing; a set without project.read is empty.
        let s = PermissionSet::from_stored(["project.read", "flag.write", "flag.delete_all"]);
        assert_eq!(s.ids(), vec!["project.read", "flag.write"]);
        assert!(PermissionSet::from_stored(["flag.write"]).is_empty());
        assert!(PermissionSet::from_stored([]).is_empty());
    }

    #[test]
    fn builtin_roles_nest_and_match_v0_2_1() {
        let viewer = BuiltinRole::Viewer.permissions();
        let editor = BuiltinRole::Editor.permissions();
        let admin = BuiltinRole::Admin.permissions();
        assert!(viewer.is_subset_of(editor) && editor.is_subset_of(admin));
        // v0.2.1: an editor could write and approve in every environment.
        for p in [
            Permission::FlagWrite,
            Permission::FlagWriteProtected,
            Permission::ChangeApprove,
            Permission::SegmentWrite,
            Permission::ExperimentWrite,
            Permission::AnalyticsIngest,
        ] {
            assert!(editor.contains(p) && !viewer.contains(p), "{}", p.id());
        }
        // D-11: nobody but a workspace admin manages webhooks.
        assert!(!admin.contains(Permission::WebhookManage));
        assert!(!admin.contains(Permission::IntegrationManage));
        for role in BuiltinRole::ALL {
            assert!(role.permissions().contains(Permission::ProjectRead));
            assert!(
                role.permissions()
                    .ids()
                    .iter()
                    .all(|id| Permission::from_id(id).unwrap().grantable())
            );
        }
    }

    #[test]
    fn grant_ceiling() {
        let members_only = PermissionSet::of(&[Permission::ProjectRead, Permission::MembersManage]);
        assert!(!may_grant(members_only, BuiltinRole::Admin.permissions()));
        assert!(!may_grant(members_only, BuiltinRole::Editor.permissions()));
        assert!(may_grant(
            members_only,
            BuiltinRole::Viewer.permissions().intersect_read()
        ));
        assert!(may_grant(
            PermissionSet::all(),
            BuiltinRole::Admin.permissions()
        ));
        assert!(may_grant(
            BuiltinRole::Admin.permissions(),
            BuiltinRole::Admin.permissions()
        ));
    }

    impl PermissionSet {
        fn intersect_read(self) -> Self {
            PermissionSet(self.0 & Permission::ProjectRead.bit())
        }
    }

    #[test]
    fn destroying_an_environment_needs_what_writing_it_needs() {
        let manage = PermissionSet::of(&[Permission::ProjectRead, Permission::EnvironmentManage]);
        assert!(!may_destroy_environment(manage, false, false));
        let writer = PermissionSet::of(&[Permission::ProjectRead, Permission::FlagWrite]);
        assert!(may_destroy_environment(writer, false, false));
        assert!(!may_destroy_environment(writer, true, false));
        assert!(!may_destroy_environment(writer, false, true));
        let editor = BuiltinRole::Editor.permissions();
        for (protected, approval) in [(false, false), (true, false), (false, true), (true, true)] {
            assert!(may_destroy_environment(editor, protected, approval));
        }
    }

    #[test]
    fn legacy_labels_never_exceed_the_role() {
        assert_eq!(legacy_role_label(None), "viewer");
        assert_eq!(legacy_role_label(Some("editor")), "editor");
        assert_eq!(legacy_role_label(Some("admin")), "admin");
        assert_eq!(legacy_role_label(Some("owner")), "viewer");
    }

    #[test]
    fn uuid_shape() {
        assert!(is_uuid("0b7289b0-aaaa-4bbb-8ccc-0123456789ab"));
        assert!(is_uuid("0B7289B0-AAAA-4BBB-8CCC-0123456789AB"));
        for bad in [
            "",
            "not-a-uuid",
            "0b7289b0aaaa4bbb8ccc0123456789ab",
            "0b7289b0-aaaa-4bbb-8ccc-0123456789a",
            "0b7289b0-aaaa-4bbb-8ccc-0123456789abc",
            "0b7289b0-aaaa-4bbb-8ccc-0123456789ag",
            "{0b7289b0-aaaa-4bbb-8ccc-0123456789ab}",
        ] {
            assert!(!is_uuid(bad), "{bad}");
        }
    }

    #[test]
    fn read_predicate_matches_role_permissions() {
        // The SQL predicate must agree with role_permissions: built-ins read,
        // a custom set reads exactly when it includes project.read.
        let sql = role_reads_project_sql!();
        for role in BuiltinRole::ALL {
            assert!(role.permissions().contains(Permission::ProjectRead));
            assert!(sql.contains(&format!("'{}'", role.key())), "{}", role.key());
        }
        assert!(sql.contains("r.builtin_key IS NULL AND 'project.read' = ANY (r.permissions)"));
        assert!(role_permissions(Some("owner"), &[]).is_empty());
        let without = vec!["flag.write".to_string()];
        assert!(!role_permissions(None, &without).contains(Permission::ProjectRead));
        let with = vec!["project.read".to_string()];
        assert!(role_permissions(None, &with).contains(Permission::ProjectRead));
    }

    #[test]
    fn grants_union_never_drops_a_permission() {
        let viewer = BuiltinRole::Viewer.permissions();
        let writer = PermissionSet::from_stored(["project.read", "flag.write"]);
        let both = viewer.union(writer);
        assert!(viewer.is_subset_of(both) && writer.is_subset_of(both));
        assert!(both.contains(Permission::AuditRead) && both.contains(Permission::FlagWrite));
        // A role read as empty (no project.read) adds nothing.
        let unreadable = PermissionSet::from_stored(["flag.write"]);
        assert_eq!(viewer.union(unreadable), viewer);
        assert_eq!(
            PermissionSet::EMPTY.union(PermissionSet::EMPTY),
            PermissionSet::EMPTY
        );
    }

    #[test]
    fn effective_grants_cover_direct_and_unexpired_group_rows() {
        let sql = effective_grants_sql!();
        assert!(sql.contains("FROM project_members pm"));
        assert!(sql.contains("UNION ALL"));
        assert!(sql.contains("JOIN group_project_roles gpr ON gpr.group_id = gm.group_id"));
        assert!(sql.contains("gm.expires_at IS NULL OR gm.expires_at > NOW()"));
    }

    #[test]
    fn service_accounts_are_capped() {
        let admin = BuiltinRole::Admin.permissions();
        let capped = for_principal(admin, true);
        for p in [
            Permission::ChangeApprove,
            Permission::MembersManage,
            Permission::SdkKeyManage,
            Permission::EnvironmentManage,
            Permission::ProjectManage,
        ] {
            assert!(!capped.contains(p), "{}", p.id());
            assert!(!SERVICE_CEILING.contains(p), "{}", p.id());
        }
        for p in [
            Permission::ProjectRead,
            Permission::FlagWrite,
            Permission::FlagWriteProtected,
            Permission::SegmentWrite,
        ] {
            assert!(capped.contains(p), "{}", p.id());
        }
        // No workspace permission, ever.
        assert!(
            Permission::ALL
                .iter()
                .filter(|p| p.scope() == Scope::Workspace)
                .all(|p| !SERVICE_CEILING.contains(*p))
        );
        // People are not capped.
        assert_eq!(for_principal(admin, false), admin);
        // A service account is never a workspace admin, even if the stored
        // role said so.
        let claims = SessionClaims {
            user_id: 7,
            expires_at: i64::MAX,
            email: String::new(),
            name: String::new(),
            role: "admin".into(),
            session_id: None,
            principal: crate::auth::Principal::Service,
        };
        assert!(!is_workspace_admin(&claims));
    }

    #[test]
    fn effective_grants_include_service_accounts() {
        let sql = effective_grants_sql!();
        assert!(sql.contains("FROM service_account_project_roles sapr"));
    }

    #[test]
    fn role_permissions_ignore_stored_copy_of_builtins() {
        // A tampered built-in row cannot add permissions.
        let tampered = vec!["project.read".to_string(), "project.manage".to_string()];
        assert_eq!(
            role_permissions(Some("viewer"), &tampered),
            BuiltinRole::Viewer.permissions()
        );
    }
}
