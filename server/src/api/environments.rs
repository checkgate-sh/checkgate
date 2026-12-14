use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, SessionClaims};
use crate::authz::{self, Permission, PermissionSet};
use crate::client_ip::ClientIp;
use crate::sessions::ClientInfo;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tracing::{error, info, warn};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Environment {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub color: String,
    pub is_default: bool,
    pub created_at: String,
    pub require_approval: bool,
    /// Flag and segment writes need `flag.write_protected` (M3).
    pub protected: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateEnvironmentRequest {
    pub name: String,
    pub slug: String,
    pub color: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SetRequireApprovalRequest {
    pub require_approval: bool,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn is_valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_valid_hex_color(color: &str) -> bool {
    let Some(hex) = color.strip_prefix('#') else {
        return false;
    };
    (hex.len() == 3 || hex.len() == 6) && hex.chars().all(|c| c.is_ascii_hexdigit())
}

// ---------------------------------------------------------------------------
// Access helpers (project-level)
// ---------------------------------------------------------------------------

/// The caller's permissions in the project, requiring `needed`
/// ([`crate::authz`]). SDK keys never reach these routes.
/// The caller's permissions read again inside `tx`, locking what they come
/// from (`authz::project_permissions_locked`); `403` without `needed`.
async fn locked(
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

/// Audits an environment change in its transaction.
async fn audit_env(
    tx: &mut sqlx::PgTransaction<'_>,
    who: (&AuthContext, &SessionClaims, &ClientInfo),
    action: Action,
    (project_id, env_id): (&str, &str),
    details: serde_json::Value,
) -> Result<(), StatusCode> {
    audit::record_change(
        tx,
        who.0,
        who.1,
        who.2,
        action,
        ("environment", env_id.to_string()),
        details,
        audit::Place {
            project_id: Some(project_id),
            environment_id: Some(env_id),
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit environment change");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

async fn require_project(
    db: &sqlx::PgPool,
    jar: &AuthContext,
    project_id: &str,
    needed: Permission,
) -> Result<(SessionClaims, PermissionSet), StatusCode> {
    authz::project_access(db, jar, project_id, needed).await
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn list_environments(
    State(state): State<AppState>,
    jar: AuthContext,
    Path(project_id): Path<String>,
) -> Result<Json<Vec<Environment>>, StatusCode> {
    require_project(&state.db, &jar, &project_id, Permission::ProjectRead).await?;

    let rows = sqlx::query(
        "SELECT id::text, name, slug, color, is_default, created_at::text, require_approval, protected \
         FROM environments WHERE project_id = $1::uuid ORDER BY created_at ASC",
    )
    .bind(&project_id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list environments");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let envs = rows
        .iter()
        .map(|r| Environment {
            id: r.get("id"),
            name: r.get("name"),
            slug: r.get("slug"),
            color: r.get("color"),
            is_default: r.get("is_default"),
            created_at: r.get("created_at"),
            require_approval: r.get("require_approval"),
            protected: r.get("protected"),
        })
        .collect();

    Ok(Json(envs))
}

async fn create_environment(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<CreateEnvironmentRequest>,
) -> Result<Json<Environment>, StatusCode> {
    let (claims, _) =
        require_project(&state.db, &jar, &project_id, Permission::EnvironmentManage).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);

    let name = req.name.trim().to_string();
    let slug = req.slug.trim().to_lowercase();
    let color = req.color.unwrap_or_else(|| "#6366f1".to_string());

    if name.is_empty() || name.len() > 100 {
        warn!("Rejected create_environment: name empty or too long");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    if !is_valid_slug(&slug) {
        warn!(slug = %slug, "Rejected create_environment: invalid slug");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    if !is_valid_hex_color(&color) {
        warn!(color = %color, "Rejected create_environment: invalid hex color");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    locked(&mut tx, &claims, &project_id, Permission::EnvironmentManage).await?;
    let row = sqlx::query(
        "INSERT INTO environments (name, slug, color, project_id) VALUES ($1, $2, $3, $4::uuid) \
         RETURNING id::text, name, slug, color, is_default, created_at::text, require_approval, protected",
    )
    .bind(&name)
    .bind(&slug)
    .bind(&color)
    .bind(&project_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to create environment");
        if e.to_string().to_lowercase().contains("unique") {
            StatusCode::CONFLICT
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    })?;
    let env_id: String = row.get("id");
    audit_env(
        &mut tx,
        (&jar, &claims, &client),
        Action::EnvCreate,
        (&project_id, &env_id),
        serde_json::json!({ "name": name, "slug": slug }),
    )
    .await?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit environment create");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let env = Environment {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        color: row.get("color"),
        is_default: row.get("is_default"),
        created_at: row.get("created_at"),
        require_approval: row.get("require_approval"),
        protected: row.get("protected"),
    };

    info!(slug = %env.slug, project_id = %project_id, "Environment created");
    Ok(Json(env))
}

async fn delete_environment(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((project_id, env_id)): Path<(String, String)>,
) -> Result<StatusCode, StatusCode> {
    let (claims, _) =
        require_project(&state.db, &jar, &project_id, Permission::EnvironmentManage).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    if !authz::is_uuid(&env_id) {
        return Err(StatusCode::NOT_FOUND);
    }

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    // The row lock waits for in-flight flag writes and excludes a concurrent
    // protection change, so the check below sees the committed setting.
    let row = sqlx::query(
        "SELECT is_default, protected, require_approval, name FROM environments \
         WHERE id = $1::uuid AND project_id = $2::uuid FOR UPDATE",
    )
    .bind(&env_id)
    .bind(&project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to fetch environment for delete");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;

    // Deleting an environment deletes its flags: it needs the flag write the
    // environment needs, and the right to approve where changes need
    // approval (otherwise delete and re-create would bypass both). Checked
    // with the caller's permissions read again under the row lock.
    let permissions = locked(&mut tx, &claims, &project_id, Permission::EnvironmentManage).await?;
    if !authz::may_destroy_environment(
        permissions,
        row.get("protected"),
        row.get("require_approval"),
    ) {
        warn!(id = %env_id, "Rejected delete: needs the environment's flag write and approval rights");
        return Err(StatusCode::FORBIDDEN);
    }

    let is_default: bool = row.get("is_default");
    if is_default {
        warn!(id = %env_id, "Rejected delete: cannot delete the default environment");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    // Prevent deleting the last environment in the project.
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM environments WHERE project_id = $1::uuid")
            .bind(&project_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| {
                error!(error = %e, "Failed to count environments");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;

    if count <= 1 {
        warn!("Rejected delete: cannot delete the last environment in project");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let result =
        sqlx::query("DELETE FROM environments WHERE id = $1::uuid AND project_id = $2::uuid")
            .bind(&env_id)
            .bind(&project_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                // The cascade to scheduled changes can meet the scheduler
                // holding one (it locks the job, then this environment):
                // PostgreSQL breaks the cycle; the caller may simply retry
                // (M8, review C-A1).
                if e.as_database_error()
                    .and_then(|d| d.code())
                    .is_some_and(|c| c == "40P01")
                {
                    warn!(env_id = %env_id, "Environment delete: deadlock with the scheduler; answered 409");
                    return StatusCode::CONFLICT;
                }
                error!(error = %e, "Failed to delete environment");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;

    if result.rows_affected() == 0 {
        return Err(StatusCode::NOT_FOUND);
    }
    audit_env(
        &mut tx,
        (&jar, &claims, &client),
        Action::EnvDelete,
        (&project_id, &env_id),
        serde_json::json!({ "name": row.get::<String, _>("name") }),
    )
    .await?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit environment delete");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    info!(id = %env_id, project_id = %project_id, "Environment deleted");
    Ok(StatusCode::NO_CONTENT)
}

async fn set_default_environment(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((project_id, env_id)): Path<(String, String)>,
) -> Result<Json<Environment>, StatusCode> {
    let (claims, _) =
        require_project(&state.db, &jar, &project_id, Permission::EnvironmentManage).await?;
    if !authz::is_uuid(&env_id) {
        return Err(StatusCode::NOT_FOUND);
    }
    let client = ClientInfo::from_parts(Some(ip), &headers);

    // Verify env belongs to this project.
    let belongs: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM environments WHERE id = $1::uuid AND project_id = $2::uuid)",
    )
    .bind(&env_id)
    .bind(&project_id)
    .fetch_one(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "DB error checking environment ownership");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    if !belongs {
        return Err(StatusCode::NOT_FOUND);
    }

    let mut db_tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    // Serialize default changes within the project, so two concurrent requests
    // cannot both clear and then both set.
    sqlx::query("SELECT 1 FROM projects WHERE id = $1::uuid FOR UPDATE")
        .bind(&project_id)
        .execute(&mut *db_tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to lock project");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    // Clear the current default first: the unique index on (project_id) WHERE
    // is_default is checked per row, so setting the new default while the old
    // one is still marked would fail. Other transactions never see the gap.
    sqlx::query(
        "UPDATE environments SET is_default = false \
         WHERE project_id = $1::uuid AND id != $2::uuid AND is_default",
    )
    .bind(&project_id)
    .bind(&env_id)
    .execute(&mut *db_tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to clear other default environments");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let row = sqlx::query(
        "UPDATE environments SET is_default = true WHERE id = $1::uuid \
         RETURNING id::text, name, slug, color, is_default, created_at::text, require_approval, protected",
    )
    .bind(&env_id)
    .fetch_optional(&mut *db_tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to set default environment");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    locked(
        &mut db_tx,
        &claims,
        &project_id,
        Permission::EnvironmentManage,
    )
    .await?;
    audit_env(
        &mut db_tx,
        (&jar, &claims, &client),
        Action::EnvDefault,
        (&project_id, &env_id),
        serde_json::json!({}),
    )
    .await?;

    db_tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit set-default transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let env = Environment {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        color: row.get("color"),
        is_default: row.get("is_default"),
        created_at: row.get("created_at"),
        require_approval: row.get("require_approval"),
        protected: row.get("protected"),
    };

    info!(slug = %env.slug, project_id = %project_id, "Default environment updated");
    Ok(Json(env))
}

/// An environment policy setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    RequireApproval,
    Protected,
}

impl Setting {
    fn column(self) -> &'static str {
        match self {
            Setting::RequireApproval => "require_approval",
            Setting::Protected => "protected",
        }
    }
}

/// What a policy change needs besides [`Permission::EnvironmentManage`]:
/// nobody may loosen a control they could not pass themselves.
///
/// - Turning approval **off** lets flag writers apply changes directly:
///   [`Permission::ChangeApprove`].
/// - Turning protection **off**, or changing approval in a protected
///   environment: [`Permission::FlagWriteProtected`].
///
/// Tightening (turning either on) needs only `environment.manage`, except
/// approval in a protected environment.
fn policy_change_allowed(
    permissions: PermissionSet,
    setting: Setting,
    protected: bool,
    before: bool,
    after: bool,
) -> bool {
    let loosening = before && !after;
    let needs_approve = setting == Setting::RequireApproval && loosening;
    let needs_protected = protected && (setting == Setting::RequireApproval || loosening);
    (!needs_approve || permissions.contains(Permission::ChangeApprove))
        && (!needs_protected || permissions.contains(Permission::FlagWriteProtected))
}

/// Changes one policy setting: locks the environment row (excluding
/// concurrent flag writes, which hold it shared), checks the caller's
/// permissions again inside the transaction, and records the change with
/// its before/after value in the same transaction (S-07).
async fn set_policy(
    state: &AppState,
    jar: &AuthContext,
    client: &ClientInfo,
    (project_id, env_id): (&str, &str),
    setting: Setting,
    value: bool,
) -> Result<Json<Environment>, StatusCode> {
    let (claims, _) =
        require_project(&state.db, jar, project_id, Permission::EnvironmentManage).await?;
    if !authz::is_uuid(env_id) {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let (require_approval, protected): (bool, bool) = sqlx::query_as(
        "SELECT require_approval, protected FROM environments \
         WHERE id = $1::uuid AND project_id = $2::uuid FOR UPDATE",
    )
    .bind(env_id)
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to lock environment");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    let before = match setting {
        Setting::RequireApproval => require_approval,
        Setting::Protected => protected,
    };
    // Checked again at commit time: a concurrent demotion either waits for
    // this transaction or is seen here.
    let permissions = authz::project_permissions_locked(&mut tx, claims.user_id, project_id)
        .await
        .map_err(|e| {
            error!(error = %e, "Permission re-check failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    if !permissions.contains(Permission::EnvironmentManage)
        || !policy_change_allowed(permissions, setting, protected, before, value)
    {
        warn!(
            user_id = claims.user_id,
            env_id = %env_id,
            setting = setting.column(),
            value,
            "Forbidden: policy change exceeds the caller's permissions"
        );
        return Err(StatusCode::FORBIDDEN);
    }

    let sql = match setting {
        Setting::RequireApproval => {
            "UPDATE environments SET require_approval = $1 WHERE id = $2::uuid \
             RETURNING id::text, name, slug, color, is_default, created_at::text, require_approval, protected"
        }
        Setting::Protected => {
            "UPDATE environments SET protected = $1 WHERE id = $2::uuid \
             RETURNING id::text, name, slug, color, is_default, created_at::text, require_approval, protected"
        }
    };
    let row = sqlx::query(sql)
        .bind(value)
        .bind(env_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to update environment policy");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    if before != value {
        audit::record_at(
            &mut tx,
            audit::Event {
                action: Action::EnvPolicyUpdate,
                outcome: Outcome::Success,
                actor: &audit::Actor::from_ctx(jar, &claims),
                client,
                target_type: Some("environment"),
                target_id: Some(env_id.to_string()),
                details: Some(serde_json::json!({
                    "setting": setting.column(),
                    "before": before,
                    "after": value,
                })),
            },
            audit::Place {
                project_id: Some(project_id),
                environment_id: Some(env_id),
            },
        )
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to audit environment policy change");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    }
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit environment policy change");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let env = Environment {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        color: row.get("color"),
        is_default: row.get("is_default"),
        created_at: row.get("created_at"),
        require_approval: row.get("require_approval"),
        protected: row.get("protected"),
    };
    info!(
        slug = %env.slug,
        project_id = %project_id,
        setting = setting.column(),
        value,
        "Environment policy updated"
    );
    Ok(Json(env))
}

/// POST /api/projects/:project_id/environments/:env_id/require-approval
///
/// Whether flag changes in this environment must go through a change
/// request. Needs `environment.manage`; turning it off also needs
/// `change.approve`, and in a protected environment `flag.write_protected`.
async fn set_require_approval(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((project_id, env_id)): Path<(String, String)>,
    Json(req): Json<SetRequireApprovalRequest>,
) -> Result<Json<Environment>, StatusCode> {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    set_policy(
        &state,
        &jar,
        &client,
        (&project_id, &env_id),
        Setting::RequireApproval,
        req.require_approval,
    )
    .await
}

#[derive(Deserialize)]
pub struct SetProtectedRequest {
    pub protected: bool,
}

/// POST /api/projects/:project_id/environments/:env_id/protected
///
/// Whether flag and segment writes here need `flag.write_protected`.
/// Independent of approval. Needs `environment.manage`; turning it off also
/// needs `flag.write_protected`.
async fn set_protected(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((project_id, env_id)): Path<(String, String)>,
    Json(req): Json<SetProtectedRequest>,
) -> Result<Json<Environment>, StatusCode> {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    set_policy(
        &state,
        &jar,
        &client,
        (&project_id, &env_id),
        Setting::Protected,
        req.protected,
    )
    .await
}

// ---------------------------------------------------------------------------
// Routers  (nested under /projects/{project_id})
// ---------------------------------------------------------------------------

pub fn read_router() -> Router<AppState> {
    Router::new().route(
        "/projects/{project_id}/environments",
        get(list_environments),
    )
}

pub fn write_router() -> Router<AppState> {
    Router::new()
        .route(
            "/projects/{project_id}/environments",
            post(create_environment),
        )
        .route(
            "/projects/{project_id}/environments/{env_id}",
            delete(delete_environment),
        )
        .route(
            "/projects/{project_id}/environments/{env_id}/default",
            post(set_default_environment),
        )
        .route(
            "/projects/{project_id}/environments/{env_id}/require-approval",
            post(set_require_approval),
        )
        .route(
            "/projects/{project_id}/environments/{env_id}/protected",
            post(set_protected),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authz::BuiltinRole;

    #[test]
    fn policy_changes_respect_the_ceiling() {
        let manage = PermissionSet::of(&[Permission::ProjectRead, Permission::EnvironmentManage]);
        // Tightening needs only environment.manage.
        assert!(policy_change_allowed(
            manage,
            Setting::Protected,
            false,
            false,
            true
        ));
        assert!(policy_change_allowed(
            manage,
            Setting::RequireApproval,
            false,
            false,
            true
        ));
        // Loosening needs what the control guards.
        assert!(!policy_change_allowed(
            manage,
            Setting::Protected,
            true,
            true,
            false
        ));
        assert!(!policy_change_allowed(
            manage,
            Setting::RequireApproval,
            false,
            true,
            false
        ));
        // Approval in a protected environment, either way.
        assert!(!policy_change_allowed(
            manage,
            Setting::RequireApproval,
            true,
            false,
            true
        ));
        let admin = BuiltinRole::Admin.permissions();
        for (setting, protected, before, after) in [
            (Setting::Protected, true, true, false),
            (Setting::RequireApproval, false, true, false),
            (Setting::RequireApproval, true, true, false),
            (Setting::RequireApproval, true, false, true),
        ] {
            assert!(policy_change_allowed(
                admin, setting, protected, before, after
            ));
        }
    }
}
