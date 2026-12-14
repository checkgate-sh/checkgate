//! Roles and the permission catalog (v0.3.0 M3).
//!
//! - `GET    /api/permissions`              the catalog (any signed-in user)
//! - `GET    /api/roles`                    built-in and custom roles (any signed-in user;
//!   `assignments` counts for workspace admins only)
//! - `GET    /api/roles/{id}/assignments`   who has the role, in which project (workspace admin)
//! - `POST   /api/roles`                    create a custom role
//! - `POST   /api/roles/{id}/duplicate`     copy any role (built-in included) as a new custom role
//! - `PATCH  /api/roles/{id}`               change a custom role
//! - `DELETE /api/roles/{id}`               delete a custom role nobody has
//!
//! Writes: workspace admin, from a dashboard session with a password sign-in
//! or re-authentication in the last 15 minutes (a role edit changes what
//! every holder may do). Built-in roles cannot be changed or deleted. A
//! custom role holds project permissions only, always includes
//! `project.read` (added when missing), and there are at most
//! [`MAX_CUSTOM_ROLES`]. A change applies to the next request of every
//! holder on every instance: permissions are read per request, never cached.

use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, SessionClaims, get_session_claims};
use crate::authz::{self, Permission, PermissionSet};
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

/// Most custom roles a workspace may have.
pub(crate) const MAX_CUSTOM_ROLES: i64 = 50;
const NAME_MAX: usize = 64;
const DESCRIPTION_MAX: usize = 500;
/// Serializes custom-role creation (the count limit) across instances.
const ROLE_COUNT_LOCK: i64 = 0x6367_726f_6c65; // "cgrole"

type ApiError = (StatusCode, Json<serde_json::Value>);

fn fail(status: StatusCode, msg: &str, code: &str) -> ApiError {
    (status, Json(json!({ "error": msg, "code": code })))
}

fn internal(what: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| {
        if e.as_database_error()
            .and_then(|d| d.code())
            .is_some_and(|c| c == "23505")
        {
            return fail(
                StatusCode::CONFLICT,
                "A role with this name already exists.",
                "name_taken",
            );
        }
        error!(error = %e, "{what}");
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal error.",
            "internal",
        )
    }
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct PermissionInfo {
    pub id: &'static str,
    /// `workspace` or `project`.
    pub scope: &'static str,
    /// Whether a role may contain it.
    pub grantable: bool,
    pub description: &'static str,
}

#[derive(Serialize)]
pub struct RoleInfo {
    pub id: i64,
    /// `viewer`, `editor` or `admin` for a built-in role; `None` for custom.
    pub key: Option<String>,
    pub builtin: bool,
    pub name: String,
    pub description: String,
    pub permissions: Vec<&'static str>,
    /// How many memberships and group grants use it (workspace admins only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignments: Option<i64>,
    pub updated_at: String,
}

#[derive(Serialize)]
pub struct Assignment {
    pub project_id: String,
    pub project_name: String,
    /// A person's direct membership (`None` for a group's).
    pub user_id: Option<i64>,
    pub email: Option<String>,
    pub name: Option<String>,
    /// A group's role in the project (M4).
    pub group_id: Option<i64>,
    pub group_name: Option<String>,
    /// A service account's role in the project (M5).
    pub service_account_id: Option<i64>,
    pub service_account_name: Option<String>,
}

#[derive(Deserialize)]
pub struct CreateRoleRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub permissions: Vec<String>,
}

#[derive(Deserialize)]
pub struct UpdateRoleRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub permissions: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct DuplicateRoleRequest {
    pub name: Option<String>,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn validate_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX || name.chars().any(char::is_control) {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Give the role a name of 1 to 64 characters.",
            "invalid_name",
        ));
    }
    Ok(name.to_string())
}

fn validate_description(description: &str) -> Result<String, ApiError> {
    let description = description.trim();
    if description.chars().count() > DESCRIPTION_MAX {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The description can be at most 500 characters.",
            "invalid_description",
        ));
    }
    Ok(description.to_string())
}

/// Parses requested identifiers: each must be a project permission of the
/// catalog. `project.read` is always included.
fn validate_permissions(ids: &[String]) -> Result<PermissionSet, ApiError> {
    if ids.len() > Permission::ALL.len() {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Too many permissions.",
            "invalid_permission",
        ));
    }
    let mut permissions = vec![Permission::ProjectRead];
    for id in ids {
        match Permission::from_id(id) {
            Some(p) if p.grantable() => permissions.push(p),
            Some(p) => {
                return Err(fail(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &format!(
                        "{} is held by workspace administrators only and cannot be in a role.",
                        p.id()
                    ),
                    "invalid_permission",
                ));
            }
            None => {
                return Err(fail(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Unknown permission. See GET /api/permissions.",
                    "invalid_permission",
                ));
            }
        }
    }
    Ok(PermissionSet::of(&permissions))
}

fn row_to_role(row: &sqlx::postgres::PgRow, with_assignments: bool) -> RoleInfo {
    let key: Option<String> = row.get("builtin_key");
    let stored: Vec<String> = row.get("permissions");
    let permissions = authz::role_permissions(key.as_deref(), &stored);
    RoleInfo {
        id: row.get("id"),
        builtin: key.is_some(),
        key,
        name: row.get("name"),
        description: row.get("description"),
        permissions: permissions.ids(),
        assignments: with_assignments.then(|| row.get("assignments")),
        updated_at: row.get("updated_at"),
    }
}

const ROLE_COLUMNS: &str = "r.id, r.builtin_key, r.name, r.description, r.permissions, \
     r.updated_at::text AS updated_at, \
     (SELECT count(*) FROM project_members pm WHERE pm.role_id = r.id) \
       + (SELECT count(*) FROM group_project_roles gpr WHERE gpr.role_id = r.id) \
       + (SELECT count(*) FROM service_account_project_roles s WHERE s.role_id = r.id) AS assignments";

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

async fn list_permissions(ctx: AuthContext) -> Result<Json<Vec<PermissionInfo>>, StatusCode> {
    get_session_claims(&ctx).ok_or(StatusCode::FORBIDDEN)?;
    Ok(Json(
        Permission::ALL
            .into_iter()
            .map(|p| PermissionInfo {
                id: p.id(),
                scope: match p.scope() {
                    authz::Scope::Workspace => "workspace",
                    authz::Scope::Project => "project",
                },
                grantable: p.grantable(),
                description: p.description(),
            })
            .collect(),
    ))
}

async fn list_roles(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Vec<RoleInfo>>, StatusCode> {
    let claims = get_session_claims(&ctx).ok_or(StatusCode::FORBIDDEN)?;
    let admin = authz::is_workspace_admin(&claims);
    let rows = sqlx::query(&format!(
        "SELECT {ROLE_COLUMNS} FROM roles r \
         ORDER BY r.builtin_key IS NULL, \
                  array_position(ARRAY['viewer','editor','admin'], r.builtin_key), lower(r.name)"
    ))
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list roles");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(rows.iter().map(|r| row_to_role(r, admin)).collect()))
}

async fn list_assignments(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(id): Path<i64>,
) -> Result<Json<Vec<Assignment>>, StatusCode> {
    let claims = get_session_claims(&ctx).ok_or(StatusCode::FORBIDDEN)?;
    authz::require_workspace(&claims, Permission::WorkspaceRolesManage)?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM roles WHERE id = $1)")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to read role");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    if !exists {
        return Err(StatusCode::NOT_FOUND);
    }
    // People with the role directly, then groups with it (M4), then service
    // accounts (M5): one row per assignment, so the count matches
    // `assignments`.
    let rows = sqlx::query(
        "SELECT p.id::text AS project_id, p.name AS project_name, u.id AS user_id, u.email, \
                u.name, NULL::bigint AS group_id, NULL::text AS group_name, \
                NULL::bigint AS service_account_id, NULL::text AS service_account_name \
         FROM project_members pm \
         JOIN projects p ON p.id = pm.project_id \
         JOIN users u ON u.id = pm.user_id \
         WHERE pm.role_id = $1 \
         UNION ALL \
         SELECT p.id::text, p.name, NULL, NULL, NULL, g.id, g.name, NULL, NULL \
         FROM group_project_roles gpr \
         JOIN projects p ON p.id = gpr.project_id \
         JOIN groups g ON g.id = gpr.group_id \
         WHERE gpr.role_id = $1 \
         UNION ALL \
         SELECT p.id::text, p.name, NULL, NULL, NULL, NULL, NULL, sa.id, sa.name \
         FROM service_account_project_roles s \
         JOIN projects p ON p.id = s.project_id \
         JOIN service_accounts sa ON sa.id = s.service_account_id \
         WHERE s.role_id = $1 \
         ORDER BY 2, 7 NULLS FIRST, 9 NULLS FIRST, 5",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list role assignments");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(
        rows.iter()
            .map(|r| Assignment {
                project_id: r.get("project_id"),
                project_name: r.get("project_name"),
                user_id: r.get("user_id"),
                email: r.get("email"),
                name: r.get("name"),
                group_id: r.get("group_id"),
                group_name: r.get("group_name"),
                service_account_id: r.get("service_account_id"),
                service_account_name: r.get("service_account_name"),
            })
            .collect(),
    ))
}

// ---------------------------------------------------------------------------
// Writes
// ---------------------------------------------------------------------------

async fn audit_role(
    tx: &mut sqlx::PgTransaction<'_>,
    ctx: &AuthContext,
    claims: &SessionClaims,
    client: &ClientInfo,
    (action, id, details): (Action, i64, serde_json::Value),
) -> Result<(), ApiError> {
    audit::record(
        tx,
        audit::Event {
            action,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(ctx, claims),
            client,
            target_type: Some("role"),
            target_id: Some(id.to_string()),
            details: Some(details),
        },
    )
    .await
    .map_err(internal("Failed to audit role change"))
}

/// The caller is still an enabled workspace admin at commit time. A
/// concurrent demotion or disable of the caller waits for this transaction or
/// is seen here, so a role cannot be widened by someone who just lost the
/// right to (M3-F). Lock order: users → roles (as membership changes).
async fn lock_caller(tx: &mut sqlx::PgTransaction<'_>, user_id: i64) -> Result<(), ApiError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM users WHERE id = $1 AND disabled_at IS NULL FOR SHARE",
    )
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal("Failed to lock the caller"))?;
    if role.is_some_and(|r| {
        crate::authz::WorkspaceRole::from_stored(&r) == crate::authz::WorkspaceRole::Admin
    }) {
        Ok(())
    } else {
        Err(fail(
            StatusCode::FORBIDDEN,
            "Only workspace administrators can change roles.",
            "forbidden",
        ))
    }
}

/// Inserts a custom role under the count limit.
async fn insert_role(
    tx: &mut sqlx::PgTransaction<'_>,
    name: &str,
    description: &str,
    permissions: PermissionSet,
) -> Result<RoleInfo, ApiError> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(ROLE_COUNT_LOCK)
        .execute(&mut **tx)
        .await
        .map_err(internal("Failed to lock roles"))?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM roles WHERE builtin_key IS NULL")
        .fetch_one(&mut **tx)
        .await
        .map_err(internal("Failed to count roles"))?;
    if count >= MAX_CUSTOM_ROLES {
        return Err(fail(
            StatusCode::CONFLICT,
            "This workspace already has 50 custom roles. Delete one first.",
            "role_limit",
        ));
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO roles (name, description, permissions) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(name)
    .bind(description)
    .bind(permissions.ids())
    .fetch_one(&mut **tx)
    .await
    .map_err(internal("Failed to create role"))?;
    let row = sqlx::query(&format!(
        "SELECT {ROLE_COLUMNS} FROM roles r WHERE r.id = $1"
    ))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(internal("Failed to read role"))?;
    Ok(row_to_role(&row, true))
}

async fn create_role(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<CreateRoleRequest>,
) -> Result<(StatusCode, Json<RoleInfo>), ApiError> {
    let (claims, _) =
        crate::identity::policy::require_recent_admin_for(&state, &ctx, "roles").await?;
    let name = validate_name(&req.name)?;
    let description = validate_description(&req.description)?;
    let permissions = validate_permissions(&req.permissions)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_caller(&mut tx, claims.user_id).await?;
    let role = insert_role(&mut tx, &name, &description, permissions).await?;
    audit_role(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::RoleCreate,
            role.id,
            json!({ "name": role.name, "permissions": role.permissions }),
        ),
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit role"))?;
    info!(role_id = role.id, name = %role.name, "Custom role created");
    Ok((StatusCode::CREATED, Json(role)))
}

async fn duplicate_role(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<DuplicateRoleRequest>,
) -> Result<(StatusCode, Json<RoleInfo>), ApiError> {
    let (claims, _) =
        crate::identity::policy::require_recent_admin_for(&state, &ctx, "roles").await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_caller(&mut tx, claims.user_id).await?;
    let source = sqlx::query(
        "SELECT builtin_key, name, description, permissions FROM roles WHERE id = $1 FOR SHARE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to read role"))?
    .ok_or_else(|| fail(StatusCode::NOT_FOUND, "No such role.", "not_found"))?;
    let source_name: String = source.get("name");
    let key: Option<String> = source.get("builtin_key");
    let stored: Vec<String> = source.get("permissions");
    let permissions = authz::role_permissions(key.as_deref(), &stored);
    let name = match &req.name {
        Some(name) => validate_name(name)?,
        None => {
            let base: String = format!("Copy of {source_name}")
                .chars()
                .take(NAME_MAX)
                .collect();
            base
        }
    };
    let description: String = source.get("description");
    let role = insert_role(&mut tx, &name, &description, permissions).await?;
    audit_role(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::RoleCreate,
            role.id,
            json!({ "name": role.name, "permissions": role.permissions, "copied_from": id }),
        ),
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit role"))?;
    info!(role_id = role.id, source = id, "Role duplicated");
    Ok((StatusCode::CREATED, Json(role)))
}

/// Locks a custom role for change; built-in roles are refused.
async fn lock_custom(
    tx: &mut sqlx::PgTransaction<'_>,
    id: i64,
) -> Result<sqlx::postgres::PgRow, ApiError> {
    let row = sqlx::query(&format!(
        "SELECT {ROLE_COLUMNS} FROM roles r WHERE r.id = $1 FOR UPDATE OF r"
    ))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal("Failed to lock role"))?
    .ok_or_else(|| fail(StatusCode::NOT_FOUND, "No such role.", "not_found"))?;
    if row.get::<Option<String>, _>("builtin_key").is_some() {
        return Err(fail(
            StatusCode::CONFLICT,
            "Built-in roles cannot be changed or deleted. Duplicate it to make a custom role.",
            "builtin_role",
        ));
    }
    Ok(row)
}

async fn update_role(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<UpdateRoleRequest>,
) -> Result<Json<RoleInfo>, ApiError> {
    let (claims, _) =
        crate::identity::policy::require_recent_admin_for(&state, &ctx, "roles").await?;
    let name = req.name.as_deref().map(validate_name).transpose()?;
    let description = req
        .description
        .as_deref()
        .map(validate_description)
        .transpose()?;
    let permissions = req
        .permissions
        .as_deref()
        .map(validate_permissions)
        .transpose()?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_caller(&mut tx, claims.user_id).await?;
    let before = row_to_role(&lock_custom(&mut tx, id).await?, true);
    sqlx::query(
        "UPDATE roles SET name = COALESCE($2, name), description = COALESCE($3, description), \
             permissions = COALESCE($4, permissions), updated_at = NOW() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(name.as_deref())
    .bind(description.as_deref())
    .bind(permissions.map(PermissionSet::ids))
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to update role"))?;
    let row = sqlx::query(&format!(
        "SELECT {ROLE_COLUMNS} FROM roles r WHERE r.id = $1"
    ))
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(internal("Failed to read role"))?;
    let after = row_to_role(&row, true);
    audit_role(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::RoleUpdate,
            id,
            json!({
                "before": { "name": before.name, "permissions": before.permissions },
                "after": { "name": after.name, "permissions": after.permissions },
                "assignments": after.assignments,
            }),
        ),
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit role"))?;
    info!(role_id = id, "Custom role updated");
    Ok(Json(after))
}

async fn delete_role(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let (claims, _) =
        crate::identity::policy::require_recent_admin_for(&state, &ctx, "roles").await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_caller(&mut tx, claims.user_id).await?;
    let role = row_to_role(&lock_custom(&mut tx, id).await?, true);
    // The role row is locked: no assignment can be added (it takes the row
    // FOR SHARE) before this commits. ON DELETE RESTRICT backs it up.
    let assignments = role.assignments.unwrap_or(0);
    if assignments > 0 {
        warn!(
            role_id = id,
            assignments, "Rejected delete of a role in use"
        );
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "This role is still assigned. Give its members another role first.",
                "code": "role_in_use",
                "assignments": assignments,
            })),
        ));
    }
    sqlx::query("DELETE FROM roles WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to delete role"))?;
    audit_role(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::RoleDelete,
            id,
            json!({ "name": role.name, "permissions": role.permissions }),
        ),
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit role delete"))?;
    info!(role_id = id, "Custom role deleted");
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

pub fn read_router() -> Router<AppState> {
    Router::new()
        .route("/permissions", get(list_permissions))
        .route("/roles", get(list_roles))
        .route("/roles/{id}/assignments", get(list_assignments))
}

/// Workspace-admin routes (layer added in main.rs).
pub fn write_router() -> Router<AppState> {
    Router::new()
        .route("/roles", post(create_role))
        .route("/roles/{id}", patch(update_role))
        .route("/roles/{id}", delete(delete_role))
        .route("/roles/{id}/duplicate", post(duplicate_role))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_are_validated() {
        let ok = validate_permissions(&["flag.write".into()]).ok();
        assert_eq!(
            ok.map(PermissionSet::ids),
            Some(vec!["project.read", "flag.write"])
        );
        for bad in [
            "flag.writes",
            "webhook.manage",
            "workspace.users.manage",
            "",
        ] {
            assert!(validate_permissions(&[bad.into()]).is_err(), "{bad}");
        }
        let too_many: Vec<String> = (0..40).map(|_| "flag.write".to_string()).collect();
        assert!(validate_permissions(&too_many).is_err());
    }

    #[test]
    fn names_are_bounded() {
        assert!(validate_name("  Release manager ").is_ok_and(|n| n == "Release manager"));
        assert!(validate_name("").is_err());
        assert!(validate_name("   ").is_err());
        assert!(validate_name(&"x".repeat(65)).is_err());
        assert!(validate_name("bad\nname").is_err());
        assert!(validate_description(&"d".repeat(501)).is_err());
    }
}
