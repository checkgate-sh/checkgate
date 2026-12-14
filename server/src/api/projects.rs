//! Projects and project membership.
//!
//! - `GET    /api/projects`                          projects the caller can read, with the
//!   caller's permissions in each
//! - `POST   /api/projects`                          workspace admin
//! - `GET    /api/projects/{id}`                     `project.read`
//! - `PATCH  /api/projects/{id}`                     `project.manage`
//! - `DELETE /api/projects/{id}`                     `project.manage` (+ `flag.write_protected`
//!   when the project has a protected environment)
//! - `GET    /api/projects/{id}/members`             `project.read`
//! - `POST   /api/projects/{id}/members`             `project.members.manage`
//! - `PATCH  /api/projects/{id}/members/{user_id}`   `project.members.manage`
//! - `DELETE /api/projects/{id}/members/{user_id}`   `project.members.manage`
//!
//! **Membership changes (v0.3.0 M3).** A member is given a role: a built-in
//! one (`role`: `viewer`, `editor`, `admin` = Project admin) or any role by
//! id (`role_id`, custom roles included). Three rules stop escalation:
//!
//! 1. **Grant ceiling**: the caller may give, change or take away only roles
//!    whose permissions it holds itself in this project (workspace admins
//!    hold all). A custom role with only `project.members.manage` cannot hand
//!    out Editor or Project admin.
//! 2. **No self-change**: only a workspace admin may change their own
//!    membership.
//! 3. **Checked at commit**: the caller's permissions are read again inside
//!    the transaction, locking the rows they come from, so a concurrent
//!    demotion or role edit cannot be raced.
//!
//! Every change writes an audit event in the same transaction.

use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, SessionClaims, get_session_claims};
use crate::authz::{self, BuiltinRole, Permission, PermissionSet, Scope};
use crate::client_ip::ClientIp;
use crate::sessions::ClientInfo;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, patch, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use tracing::{error, info, warn};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub created_at: String,
}

#[derive(Serialize)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub environment_count: i64,
    pub member_count: i64,
    pub created_at: String,
    /// The caller's project permissions here (M3), for showing only the
    /// controls that will work. The server checks every request regardless.
    pub permissions: Vec<&'static str>,
}

#[derive(Serialize)]
pub struct ProjectMemberInfo {
    pub user_id: i64,
    pub name: String,
    pub email: String,
    /// The built-in key (`viewer`, `editor`, `admin`), or `custom`.
    pub role: String,
    pub role_id: i64,
    pub role_name: String,
}

#[derive(Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
}

#[derive(Deserialize)]
pub struct RenameProjectRequest {
    pub name: String,
}

/// The role to give: `role` (a built-in key) or `role_id` (any role).
#[derive(Deserialize)]
pub struct RoleChoice {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub role_id: Option<i64>,
}

#[derive(Deserialize)]
pub struct AddMemberRequest {
    pub user_id: i64,
    #[serde(flatten)]
    pub choice: RoleChoice,
}

pub(crate) type ApiError = (StatusCode, Json<serde_json::Value>);

pub(crate) fn fail(status: StatusCode, msg: &str, code: &str) -> ApiError {
    (status, Json(json!({ "error": msg, "code": code })))
}

pub(crate) fn bare(status: StatusCode) -> ApiError {
    let msg = match status {
        StatusCode::FORBIDDEN => "You do not have permission to do this in this project.",
        StatusCode::NOT_FOUND => "Not found.",
        StatusCode::UNAUTHORIZED => "Sign in first.",
        _ => "Internal error.",
    };
    (status, Json(json!({ "error": msg })))
}

/// A database error. A deadlock between two concurrent membership changes
/// (two admins changing each other) aborts one of them: `409`, try again.
pub(crate) fn internal(what: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| {
        if e.as_database_error()
            .and_then(|d| d.code())
            .is_some_and(|c| c == "40P01")
        {
            warn!("{what}: deadlock with a concurrent change; answered 409");
            return fail(
                StatusCode::CONFLICT,
                "Another change to these permissions happened at the same time. Try again.",
                "concurrent_change",
            );
        }
        error!(error = %e, "{what}");
        bare(StatusCode::INTERNAL_SERVER_ERROR)
    }
}

// ---------------------------------------------------------------------------
// Access helpers
// ---------------------------------------------------------------------------

/// The caller's permissions in the project, requiring `needed`.
async fn require(
    db: &sqlx::PgPool,
    jar: &AuthContext,
    project_id: &str,
    needed: Permission,
) -> Result<(SessionClaims, PermissionSet), StatusCode> {
    authz::project_access(db, jar, project_id, needed).await
}

/// The caller's permissions read again inside `tx`, locking what they come
/// from; `403` without `needed`.
async fn locked_project(
    tx: &mut sqlx::PgTransaction<'_>,
    claims: &SessionClaims,
    project_id: &str,
    needed: Permission,
) -> Result<PermissionSet, StatusCode> {
    let permissions = authz::project_permissions_locked(tx, claims.user_id, project_id)
        .await
        .map_err(|e| {
            error!(error = %e, "Permission re-check failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    if permissions.contains(needed) {
        Ok(permissions)
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

async fn audit_project(
    tx: &mut sqlx::PgTransaction<'_>,
    who: (&AuthContext, &SessionClaims, &ClientInfo),
    action: Action,
    project_id: &str,
    details: serde_json::Value,
) -> Result<(), StatusCode> {
    audit::record_change(
        tx,
        who.0,
        who.1,
        who.2,
        action,
        ("project", project_id.to_string()),
        details,
        audit::Place {
            project_id: Some(project_id),
            environment_id: None,
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit project change");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

// ---------------------------------------------------------------------------
// Slug helpers
// ---------------------------------------------------------------------------

fn slugify(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn project_permission_ids(set: PermissionSet) -> Vec<&'static str> {
    set.ids()
        .into_iter()
        .filter(|id| Permission::from_id(id).is_some_and(|p| p.scope() == Scope::Project))
        .collect()
}

// ---------------------------------------------------------------------------
// Handlers — project CRUD
// ---------------------------------------------------------------------------

async fn list_projects(
    State(state): State<AppState>,
    jar: AuthContext,
) -> Result<Json<Vec<ProjectSummary>>, StatusCode> {
    let Some(claims) = get_session_claims(&jar) else {
        return Err(StatusCode::FORBIDDEN);
    };

    let admin = authz::is_workspace_admin(&claims);
    let rows = if admin {
        sqlx::query(
            "SELECT p.id::text, p.name, p.slug, p.created_at::text, \
             (SELECT COUNT(*) FROM environments e WHERE e.project_id = p.id) AS environment_count, \
             (SELECT COUNT(*) FROM project_members pm WHERE pm.project_id = p.id) AS member_count, \
             NULL::text AS builtin_key, NULL::text[] AS permissions \
             FROM projects p ORDER BY p.created_at ASC",
        )
        .fetch_all(&state.db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to list all projects");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
    } else {
        // Non-admin: projects the user can read through a direct membership
        // or a group grant. One row per readable grant; rows of one project
        // are adjacent (ordered by project) and merged below.
        sqlx::query(concat!(
            "SELECT p.id::text, p.name, p.slug, p.created_at::text, \
             (SELECT COUNT(*) FROM environments e WHERE e.project_id = p.id) AS environment_count, \
             (SELECT COUNT(*) FROM project_members pm2 WHERE pm2.project_id = p.id) AS member_count, \
             r.builtin_key, r.permissions \
             FROM projects p \
             JOIN ",
            authz::effective_grants_sql!(),
            " g ON g.project_id = p.id \
             JOIN roles r ON r.id = g.role_id \
             WHERE g.user_id = $1 AND ",
            authz::role_reads_project_sql!(),
            " ORDER BY p.created_at ASC, p.id"
        ))
        .bind(claims.user_id)
        .fetch_all(&state.db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to list user projects");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
    };

    let mut projects: Vec<(ProjectSummary, PermissionSet)> = Vec::with_capacity(rows.len());
    for r in &rows {
        let permissions = if admin {
            PermissionSet::all()
        } else {
            let builtin: Option<String> = r.get("builtin_key");
            let stored: Option<Vec<String>> = r.get("permissions");
            // A service account's role is capped (M5): report what it may use.
            authz::for_principal(
                authz::role_permissions(builtin.as_deref(), &stored.unwrap_or_default()),
                claims.is_service(),
            )
        };
        let id: String = r.get("id");
        if let Some((last, held)) = projects.last_mut()
            && last.id == id
        {
            // Another grant in the same project (a group's): OR it in.
            *held = held.union(permissions);
            continue;
        }
        projects.push((
            ProjectSummary {
                id,
                name: r.get("name"),
                slug: r.get("slug"),
                environment_count: r.get("environment_count"),
                member_count: r.get("member_count"),
                created_at: r.get("created_at"),
                permissions: Vec::new(),
            },
            permissions,
        ));
    }
    let projects = projects
        .into_iter()
        .map(|(mut summary, permissions)| {
            summary.permissions = project_permission_ids(permissions);
            summary
        })
        .collect();

    Ok(Json(projects))
}

async fn create_project(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Json(req): Json<CreateProjectRequest>,
) -> Result<Json<Project>, StatusCode> {
    // Only workspace admins can create projects.
    let claims = get_session_claims(&jar).ok_or(StatusCode::FORBIDDEN)?;
    authz::require_workspace(&claims, Permission::WorkspaceProjectsCreate)?;

    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 100 {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let slug = slugify(&name);
    if slug.is_empty() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let row = sqlx::query(
        "INSERT INTO projects (name, slug) VALUES ($1, $2) \
         RETURNING id::text, name, slug, created_at::text",
    )
    .bind(&name)
    .bind(&slug)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to create project");
        if e.to_string().to_lowercase().contains("unique") {
            StatusCode::CONFLICT
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    })?;

    let project = Project {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        created_at: row.get("created_at"),
    };
    audit_project(
        &mut tx,
        (&jar, &claims, &client),
        Action::ProjectCreate,
        &project.id,
        serde_json::json!({ "name": project.name, "slug": project.slug }),
    )
    .await?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit project create");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    info!(name = %project.name, slug = %project.slug, "Project created");
    Ok(Json(project))
}

async fn get_project(
    State(state): State<AppState>,
    jar: AuthContext,
    Path(project_id): Path<String>,
) -> Result<Json<Project>, StatusCode> {
    require(&state.db, &jar, &project_id, Permission::ProjectRead).await?;

    let row = sqlx::query(
        "SELECT id::text, name, slug, created_at::text FROM projects WHERE id = $1::uuid",
    )
    .bind(&project_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to fetch project");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;

    Ok(Json(Project {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        created_at: row.get("created_at"),
    }))
}

async fn rename_project(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<RenameProjectRequest>,
) -> Result<Json<Project>, StatusCode> {
    let (claims, _) = require(&state.db, &jar, &project_id, Permission::ProjectManage).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);

    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 100 {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let before: String =
        sqlx::query_scalar("SELECT name FROM projects WHERE id = $1::uuid FOR UPDATE")
            .bind(&project_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| {
                error!(error = %e, "Failed to lock project");
                StatusCode::INTERNAL_SERVER_ERROR
            })?
            .ok_or(StatusCode::NOT_FOUND)?;
    locked_project(&mut tx, &claims, &project_id, Permission::ProjectManage).await?;
    let row = sqlx::query(
        "UPDATE projects SET name = $1 WHERE id = $2::uuid \
         RETURNING id::text, name, slug, created_at::text",
    )
    .bind(&name)
    .bind(&project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to rename project");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    audit_project(
        &mut tx,
        (&jar, &claims, &client),
        Action::ProjectRename,
        &project_id,
        json!({ "before": before, "after": name }),
    )
    .await?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit project rename");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    info!(project_id = %project_id, name = %name, "Project renamed");
    Ok(Json(Project {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        created_at: row.get("created_at"),
    }))
}

async fn delete_project(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<StatusCode, StatusCode> {
    let (claims, _) = require(&state.db, &jar, &project_id, Permission::ProjectManage).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);

    // Wrap count + delete in a transaction with FOR UPDATE so that two concurrent
    // delete requests cannot both pass the "last project" check simultaneously.
    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin delete transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM (SELECT id FROM projects ORDER BY id FOR UPDATE) AS locked",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to count projects");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    if count <= 1 {
        let _ = tx.rollback().await;
        warn!(project_id = %project_id, "Rejected delete: cannot delete the last project");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    // Deleting the project deletes every environment's flags: for each, the
    // flag write it needs and, where changes need approval, the right to
    // approve (review F1). The row locks exclude concurrent policy changes,
    // and the caller's permissions are read again under them.
    let envs: Vec<(bool, bool)> = sqlx::query_as(
        "SELECT protected, require_approval FROM environments \
         WHERE project_id = $1::uuid ORDER BY id FOR UPDATE",
    )
    .bind(&project_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to lock environments");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let permissions =
        locked_project(&mut tx, &claims, &project_id, Permission::ProjectManage).await?;
    if !envs.iter().all(|(protected, approval)| {
        authz::may_destroy_environment(permissions, *protected, *approval)
    }) {
        warn!(project_id = %project_id, "Rejected delete: needs flag write and approval rights in every environment");
        return Err(StatusCode::FORBIDDEN);
    }

    let result = sqlx::query("DELETE FROM projects WHERE id = $1::uuid")
        .bind(&project_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to delete project");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    if result.rows_affected() == 0 {
        let _ = tx.rollback().await;
        return Err(StatusCode::NOT_FOUND);
    }
    audit_project(
        &mut tx,
        (&jar, &claims, &client),
        Action::ProjectDelete,
        &project_id,
        json!({ "environments": envs.len() }),
    )
    .await?;

    tx.commit().await.map_err(|e| {
        error!(error = %e, "Transaction commit failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    info!(project_id = %project_id, "Project deleted");
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Handlers — members
// ---------------------------------------------------------------------------

async fn list_members(
    State(state): State<AppState>,
    jar: AuthContext,
    Path(project_id): Path<String>,
) -> Result<Json<Vec<ProjectMemberInfo>>, StatusCode> {
    require(&state.db, &jar, &project_id, Permission::ProjectRead).await?;

    let rows = sqlx::query(
        "SELECT u.id, u.name, u.email, r.id AS role_id, r.builtin_key, r.name AS role_name \
         FROM project_members pm \
         JOIN users u ON u.id = pm.user_id \
         JOIN roles r ON r.id = pm.role_id \
         WHERE pm.project_id = $1::uuid \
         ORDER BY u.name ASC",
    )
    .bind(&project_id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list project members");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let members = rows
        .iter()
        .map(|r| {
            let builtin: Option<String> = r.get("builtin_key");
            ProjectMemberInfo {
                user_id: r.get("id"),
                name: r.get("name"),
                email: r.get("email"),
                role: builtin.unwrap_or_else(|| "custom".into()),
                role_id: r.get("role_id"),
                role_name: r.get("role_name"),
            }
        })
        .collect();

    Ok(Json(members))
}

#[derive(Serialize)]
pub struct MemberCandidate {
    pub id: i64,
    pub name: String,
    pub email: String,
}

/// `GET /api/projects/{id}/member-candidates`: enabled accounts that are not
/// members yet, for the "add member" picker of a project admin (who cannot
/// list users: `GET /api/users` stays workspace-admin only). Needs
/// `project.members.manage`; returns names and addresses only.
async fn member_candidates(
    State(state): State<AppState>,
    jar: AuthContext,
    Path(project_id): Path<String>,
) -> Result<Json<Vec<MemberCandidate>>, StatusCode> {
    require(&state.db, &jar, &project_id, Permission::MembersManage).await?;
    // The account directory, for a person at the dashboard: not for tokens
    // (review F7).
    if crate::auth::session(&jar).is_none() {
        return Err(StatusCode::FORBIDDEN);
    }
    let rows = sqlx::query(
        "SELECT u.id, u.name, u.email FROM users u \
         WHERE u.disabled_at IS NULL AND NOT EXISTS ( \
             SELECT 1 FROM project_members pm WHERE pm.project_id = $1::uuid AND pm.user_id = u.id) \
         ORDER BY u.name, u.id LIMIT 1000",
    )
    .bind(&project_id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list member candidates");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(
        rows.iter()
            .map(|r| MemberCandidate {
                id: r.get("id"),
                name: r.get("name"),
                email: r.get("email"),
            })
            .collect(),
    ))
}

/// A role row, locked `FOR SHARE` so it cannot be edited or deleted before
/// the assignment commits.
pub(crate) struct ResolvedRole {
    pub(crate) id: i64,
    pub(crate) builtin_key: Option<String>,
    pub(crate) name: String,
    pub(crate) permissions: PermissionSet,
}

pub(crate) async fn resolve_role(
    conn: &mut sqlx::PgConnection,
    choice: &RoleChoice,
) -> Result<ResolvedRole, ApiError> {
    let row = match (&choice.role, choice.role_id) {
        (Some(key), None) => {
            if BuiltinRole::from_key(key).is_none() {
                return Err(fail(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Unknown role. Use viewer, editor or admin, or give role_id.",
                    "unknown_role",
                ));
            }
            sqlx::query(
                "SELECT id, builtin_key, name, permissions FROM roles WHERE builtin_key = $1 FOR SHARE",
            )
            .bind(key)
            .fetch_optional(&mut *conn)
            .await
        }
        (None, Some(id)) => {
            sqlx::query("SELECT id, builtin_key, name, permissions FROM roles WHERE id = $1 FOR SHARE")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await
        }
        _ => {
            return Err(fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Give exactly one of role or role_id.",
                "unknown_role",
            ));
        }
    }
    .map_err(internal("Failed to read role"))?
    .ok_or_else(|| {
        fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "That role does not exist.",
            "unknown_role",
        )
    })?;
    let builtin_key: Option<String> = row.get("builtin_key");
    let stored: Vec<String> = row.get("permissions");
    let permissions = authz::role_permissions(builtin_key.as_deref(), &stored);
    Ok(ResolvedRole {
        id: row.get("id"),
        name: row.get("name"),
        builtin_key,
        permissions,
    })
}

/// The member's current role (locked), if any.
async fn current_member_role(
    conn: &mut sqlx::PgConnection,
    project_id: &str,
    user_id: i64,
) -> Result<Option<ResolvedRole>, ApiError> {
    let row = sqlx::query(
        "SELECT r.id, r.builtin_key, r.name, r.permissions FROM project_members pm \
         JOIN roles r ON r.id = pm.role_id \
         WHERE pm.project_id = $1::uuid AND pm.user_id = $2 FOR UPDATE OF pm",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to read membership"))?;
    Ok(row.map(|row| {
        let builtin_key: Option<String> = row.get("builtin_key");
        let stored: Vec<String> = row.get("permissions");
        ResolvedRole {
            id: row.get("id"),
            name: row.get("name"),
            permissions: authz::role_permissions(builtin_key.as_deref(), &stored),
            builtin_key,
        }
    }))
}

pub(crate) fn role_json(role: &ResolvedRole) -> serde_json::Value {
    json!({ "role_id": role.id, "role": role.name })
}

/// First step of every membership change, inside its transaction: refuses
/// a change of one's own membership (workspace admins excepted), then reads
/// the caller's permissions again, locking the rows they come from (lock
/// order: users → project_members → roles), and requires
/// `project.members.manage`.
async fn lock_actor(
    tx: &mut sqlx::PgTransaction<'_>,
    claims: &SessionClaims,
    project_id: &str,
    target_user: i64,
) -> Result<PermissionSet, ApiError> {
    if target_user == claims.user_id && !authz::is_workspace_admin(claims) {
        warn!(user_id = claims.user_id, project_id = %project_id, "Rejected change of own membership");
        return Err(fail(
            StatusCode::FORBIDDEN,
            "You cannot change your own membership. Ask another project admin or a workspace admin.",
            "self_change",
        ));
    }
    let actor = authz::project_permissions_locked(tx, claims.user_id, project_id)
        .await
        .map_err(internal("Permission re-check failed"))?;
    if !actor.contains(Permission::MembersManage) {
        return Err(bare(StatusCode::FORBIDDEN));
    }
    Ok(actor)
}

/// Permissions that administer a project. Giving or taking away a role that
/// holds any of them needs a dashboard session with a recent sign-in, never
/// a token (review F3): a leaked token must not mint a lasting administrator.
const ADMINISTRATION: [Permission; 4] = [
    Permission::MembersManage,
    Permission::EnvironmentManage,
    Permission::SdkKeyManage,
    Permission::ProjectManage,
];

pub(crate) async fn require_recent_for_admin_roles(
    state: &AppState,
    jar: &AuthContext,
    roles: &[&ResolvedRole],
) -> Result<(), ApiError> {
    let administrative = roles
        .iter()
        .any(|r| ADMINISTRATION.iter().any(|p| r.permissions.contains(*p)));
    if administrative {
        crate::identity::policy::require_recent_session(
            state,
            jar,
            "project administration roles",
            false,
        )
        .await?;
    }
    Ok(())
}

/// Marks this transaction's membership writes as 0.3.0's, so the
/// legacy-writer trigger (migration 036) leaves `role_id` alone.
async fn mark_writer(tx: &mut sqlx::PgTransaction<'_>) -> Result<(), ApiError> {
    sqlx::query("SELECT set_config('checkgate.rbac_writer', 'm3', true)")
        .execute(&mut **tx)
        .await
        .map(|_| ())
        .map_err(internal("Failed to mark the transaction"))
}

/// The grant ceiling over every role the change gives or takes away.
pub(crate) fn check_ceiling(
    claims: &SessionClaims,
    project_id: &str,
    actor: PermissionSet,
    roles: &[&ResolvedRole],
) -> Result<(), ApiError> {
    if let Some(role) = roles
        .iter()
        .find(|r| !authz::may_grant(actor, r.permissions))
    {
        warn!(
            user_id = claims.user_id,
            project_id = %project_id,
            role_id = role.id,
            "Rejected membership change above the grant ceiling"
        );
        return Err(fail(
            StatusCode::FORBIDDEN,
            "You can only give or take away roles whose permissions you have yourself in this project.",
            "grant_ceiling",
        ));
    }
    Ok(())
}

async fn audit_member(
    tx: &mut sqlx::PgTransaction<'_>,
    jar: &AuthContext,
    claims: &SessionClaims,
    client: &ClientInfo,
    project_id: &str,
    (action, target_user, details): (Action, i64, serde_json::Value),
) -> Result<(), ApiError> {
    audit::record_at(
        tx,
        audit::Event {
            action,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(jar, claims),
            client,
            target_type: Some("user"),
            target_id: Some(target_user.to_string()),
            details: Some(details),
        },
        audit::Place {
            project_id: Some(project_id),
            environment_id: None,
        },
    )
    .await
    .map_err(internal("Failed to audit membership change"))
}

/// Adds a member, or changes the role of an existing one (an upsert, as
/// before M3).
async fn add_member(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<AddMemberRequest>,
) -> Result<Json<ProjectMemberInfo>, ApiError> {
    let (claims, _) = require(&state.db, &jar, &project_id, Permission::MembersManage)
        .await
        .map_err(bare)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;

    let user_row = sqlx::query("SELECT id, name, email FROM users WHERE id = $1")
        .bind(req.user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(internal("Failed to fetch user for membership"))?
        .ok_or_else(|| bare(StatusCode::NOT_FOUND))?;

    let actor = lock_actor(&mut tx, &claims, &project_id, req.user_id).await?;
    let role = resolve_role(&mut tx, &req.choice).await?;
    let before = current_member_role(&mut tx, &project_id, req.user_id).await?;
    let mut checked = vec![&role];
    if let Some(before) = &before {
        checked.push(before);
    }
    check_ceiling(&claims, &project_id, actor, &checked)?;
    require_recent_for_admin_roles(&state, &jar, &checked).await?;
    mark_writer(&mut tx).await?;

    sqlx::query(
        "INSERT INTO project_members (project_id, user_id, role, role_id) \
         VALUES ($1::uuid, $2, $3, $4) \
         ON CONFLICT (project_id, user_id) DO UPDATE SET role = EXCLUDED.role, role_id = EXCLUDED.role_id",
    )
    .bind(&project_id)
    .bind(req.user_id)
    .bind(authz::legacy_role_label(role.builtin_key.as_deref()))
    .bind(role.id)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to add project member"))?;

    let (action, details) = match &before {
        Some(before) => (
            Action::MemberUpdate,
            json!({ "before": role_json(before), "after": role_json(&role) }),
        ),
        None => (Action::MemberAdd, json!({ "after": role_json(&role) })),
    };
    audit_member(
        &mut tx,
        &jar,
        &claims,
        &client,
        &project_id,
        (action, req.user_id, details),
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit membership change"))?;

    info!(project_id = %project_id, user_id = req.user_id, role_id = role.id, "Member added to project");
    Ok(Json(ProjectMemberInfo {
        user_id: user_row.get("id"),
        name: user_row.get("name"),
        email: user_row.get("email"),
        role: role.builtin_key.clone().unwrap_or_else(|| "custom".into()),
        role_id: role.id,
        role_name: role.name,
    }))
}

async fn update_member_role(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((project_id, user_id)): Path<(String, i64)>,
    Json(choice): Json<RoleChoice>,
) -> Result<StatusCode, ApiError> {
    let (claims, _) = require(&state.db, &jar, &project_id, Permission::MembersManage)
        .await
        .map_err(bare)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;

    let actor = lock_actor(&mut tx, &claims, &project_id, user_id).await?;
    let role = resolve_role(&mut tx, &choice).await?;
    let before = current_member_role(&mut tx, &project_id, user_id)
        .await?
        .ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    check_ceiling(&claims, &project_id, actor, &[&role, &before])?;
    require_recent_for_admin_roles(&state, &jar, &[&role, &before]).await?;
    mark_writer(&mut tx).await?;

    sqlx::query(
        "UPDATE project_members SET role = $1, role_id = $2 \
         WHERE project_id = $3::uuid AND user_id = $4",
    )
    .bind(authz::legacy_role_label(role.builtin_key.as_deref()))
    .bind(role.id)
    .bind(&project_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to update member role"))?;
    audit_member(
        &mut tx,
        &jar,
        &claims,
        &client,
        &project_id,
        (
            Action::MemberUpdate,
            user_id,
            json!({ "before": role_json(&before), "after": role_json(&role) }),
        ),
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit membership change"))?;

    info!(project_id = %project_id, user_id = %user_id, role_id = role.id, "Member role updated");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_member(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((project_id, user_id)): Path<(String, i64)>,
) -> Result<StatusCode, ApiError> {
    let (claims, _) = require(&state.db, &jar, &project_id, Permission::MembersManage)
        .await
        .map_err(bare)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let actor = lock_actor(&mut tx, &claims, &project_id, user_id).await?;
    let before = current_member_role(&mut tx, &project_id, user_id)
        .await?
        .ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    check_ceiling(&claims, &project_id, actor, &[&before])?;
    require_recent_for_admin_roles(&state, &jar, &[&before]).await?;

    // The canonical id, as streams record it (the path may spell the UUID
    // differently).
    let removed: Option<String> = sqlx::query_scalar(
        "DELETE FROM project_members WHERE project_id = $1::uuid AND user_id = $2 \
         RETURNING project_id::text",
    )
    .bind(&project_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to remove project member"))?;
    let Some(project_id) = removed else {
        return Err(bare(StatusCode::NOT_FOUND));
    };
    audit_member(
        &mut tx,
        &jar,
        &claims,
        &client,
        &project_id,
        (
            Action::MemberRemove,
            user_id,
            json!({ "before": role_json(&before) }),
        ),
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit membership removal"))?;

    info!(project_id = %project_id, user_id = %user_id, "Member removed from project");
    // Close the removed user's open streams for this project on every
    // instance (only theirs). If Redis does not take the signal, streams on
    // other instances close at their next access recheck
    // (`SSE_SESSION_RECHECK_SECS`) instead.
    state
        .metrics
        .resync(crate::metrics::ResyncTrigger::member_removed);
    let event = crate::sync::SyncEvent::revoke_member(project_id.clone(), user_id);
    if !crate::sync::publish_and_relay(&state, event).await {
        warn!(
            project_id = %project_id,
            user_id = %user_id,
            "Member removed, but the stream revocation could not be published to Redis: \
             their streams on other instances close at the next access recheck"
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// Read routes — any authenticated user (filtered by membership for non-admins).
pub fn read_router() -> Router<AppState> {
    Router::new()
        .route("/projects", get(list_projects))
        .route("/projects/{id}", get(get_project))
        .route("/projects/{id}/members", get(list_members))
        .route("/projects/{id}/member-candidates", get(member_candidates))
}

/// Write routes — the handlers check the project permission (`crate::authz`).
pub fn write_router() -> Router<AppState> {
    Router::new()
        .route("/projects", post(create_project))
        .route("/projects/{id}", patch(rename_project))
        .route("/projects/{id}", delete(delete_project))
        .route("/projects/{id}/members", post(add_member))
        .route(
            "/projects/{id}/members/{user_id}",
            patch(update_member_role),
        )
        .route("/projects/{id}/members/{user_id}", delete(remove_member))
}
