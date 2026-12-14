use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, SessionClaims, get_session_claims};
use crate::client_ip::ClientIp;
use crate::sessions::{self, ClientInfo, RevokeReason};
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use tracing::{error, info, warn};

use super::session::hash_password;
use crate::identity::admin_grants::{self, Filed, GrantKind};

/// Formats a timestamp as RFC 3339 for JSON responses. `OffsetDateTime`'s
/// `Display`/`to_string()` uses a proprietary space-separated, triple-colon-offset
/// format that JavaScript's `Date` cannot parse.
fn format_rfc3339(dt: time::OffsetDateTime) -> String {
    dt.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| dt.to_string())
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct UserInfo {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub role: String,
    pub created_at: String,
    /// When the account was disabled; `None` while it is active.
    pub disabled_at: Option<String>,
    /// Live dashboard sessions.
    pub active_sessions: i64,
    /// May sign in with a password while single sign-on is required (M2).
    pub emergency_access: bool,
    /// Identities linked at enabled providers (single sign-on).
    pub sso_identities: i64,
}

#[derive(Deserialize)]
pub struct CreateUserRequest {
    pub name: String,
    pub email: String,
    pub role: String,
    pub password: String,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Optional paging for `GET /api/users` (M7, [`super::listing`]): `q`
/// matches name or email; without `limit` every account is listed, as
/// before. A paged answer carries `X-Total-Count`.
#[derive(Debug, Default, Deserialize)]
pub struct ListUsersQuery {
    q: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

pub async fn list_users(
    State(state): State<AppState>,
    jar: AuthContext,
    Query(params): Query<ListUsersQuery>,
) -> Response {
    list_users_page(&state, &jar, &params)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn list_users_page(
    state: &AppState,
    jar: &AuthContext,
    params: &ListUsersQuery,
) -> Result<Response, StatusCode> {
    // Only workspace admins — editors/viewers cannot enumerate all workspace accounts.
    if get_session_claims(jar).is_none_or(|claims| !crate::authz::is_workspace_admin(&claims)) {
        return Err(StatusCode::FORBIDDEN);
    }
    let page = match super::listing::Page::parse(params.q.as_deref(), params.limit, params.offset) {
        Ok(page) => page,
        Err(msg) => return Ok(super::listing::bad_page(msg).into_response()),
    };
    let failed = |e: sqlx::Error| {
        error!(error = %e, "Failed to list users");
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let total: Option<i64> = if page.paged() {
        Some(
            sqlx::query_scalar(
                "SELECT count(*) FROM users u \
                 WHERE $1::text IS NULL OR u.name ILIKE $1 OR u.email ILIKE $1",
            )
            .bind(page.pattern.as_deref())
            .fetch_one(&state.db)
            .await
            .map_err(failed)?,
        )
    } else {
        None
    };

    let rows = sqlx::query(
        "SELECT u.id, u.name, u.email, u.role, u.created_at, u.disabled_at, \
                (SELECT count(*) FROM user_sessions s \
                  WHERE s.user_id = u.id AND s.revoked_at IS NULL AND s.expires_at > NOW() \
                    AND (s.idle_expires_at IS NULL OR s.idle_expires_at > NOW()) \
                    AND (u.sessions_valid_after IS NULL OR s.created_at >= u.sessions_valid_after) \
                ) AS active_sessions, u.emergency_access, \
                (SELECT count(*) FROM user_identities i JOIN identity_providers p \
                   ON p.id = i.provider_id WHERE i.user_id = u.id AND p.enabled) AS sso_identities \
         FROM users u \
         WHERE $1::text IS NULL OR u.name ILIKE $1 OR u.email ILIKE $1 \
         ORDER BY u.created_at ASC, u.id ASC LIMIT $2 OFFSET $3",
    )
    .bind(page.pattern.as_deref())
    .bind(page.limit)
    .bind(page.offset)
    .fetch_all(&state.db)
    .await
    .map_err(failed)?;

    let users = rows
        .iter()
        .map(|row| {
            let created_at: time::OffsetDateTime = row.get("created_at");
            UserInfo {
                id: row.get("id"),
                name: row.get("name"),
                email: row.get("email"),
                role: row.get("role"),
                created_at: format_rfc3339(created_at),
                disabled_at: row
                    .get::<Option<time::OffsetDateTime>, _>("disabled_at")
                    .map(format_rfc3339),
                active_sessions: if row
                    .get::<Option<time::OffsetDateTime>, _>("disabled_at")
                    .is_some()
                {
                    0
                } else {
                    row.get("active_sessions")
                },
                emergency_access: row.get("emergency_access"),
                sso_identities: row.get("sso_identities"),
            }
        })
        .collect::<Vec<_>>();

    Ok(match total {
        Some(total) => (super::listing::total_headers(total), Json(users)).into_response(),
        None => Json(users).into_response(),
    })
}

pub async fn create_user(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<CreateUserRequest>,
) -> Result<Response, StatusCode> {
    let claims = get_session_claims(&ctx).ok_or(StatusCode::UNAUTHORIZED)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let name = req.name.trim().to_string();
    let email = req.email.trim().to_lowercase();
    let role = req.role.trim().to_string();

    if name.is_empty() || name.len() > 100 || email.is_empty() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if !matches!(role.as_str(), "admin" | "editor" | "viewer") {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if req.password.len() < 8 {
        warn!(email = %email, "Rejected create_user: password too short");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let password_hash = hash_password(&req.password).await?;
    // M5-3: an administrator is created as a member, with a request that a
    // second administrator approves (or the operator's bootstrap path).
    let wants_admin = role == "admin";
    let recent = wants_admin && admin_grants::is_recent_session(&state, &ctx).await;
    let stored_role = if wants_admin { "viewer" } else { role.as_str() };

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let row = sqlx::query(
        "INSERT INTO users (name, email, role, password_hash) VALUES ($1, $2, $3, $4) \
         RETURNING id, created_at",
    )
    .bind(&name)
    .bind(&email)
    .bind(stored_role)
    .bind(&password_hash)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        if e.to_string().to_lowercase().contains("unique") {
            warn!(email = %email, "Rejected create_user: email already in use");
            // Return early with a JSON body — not expressible via StatusCode alone.
            // Caller checks the Option<Response> sentinel below.
            None::<()>
        } else {
            error!(error = %e, "Failed to create user");
            Some(())
        }
    });

    let row = match row {
        Ok(r) => r,
        Err(None) => {
            return Ok((
                StatusCode::CONFLICT,
                Json(json!({"error": "Email address is already in use."})),
            )
                .into_response());
        }
        Err(Some(_)) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
    };

    let id: i64 = row.get("id");
    let created_at: time::OffsetDateTime = row.get("created_at");
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::UserCreate,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&ctx, &claims),
            client: &client,
            target_type: Some("user"),
            target_id: Some(id.to_string()),
            details: Some(json!({ "role": stored_role, "requested_role": role })),
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit user creation");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let filed = if wants_admin {
        let kind = GrantKind::Promote;
        let filed = match admin_grants::file(&mut tx, &state, &claims, id, kind, recent).await {
            Ok(f) => f,
            // Nothing is created: the transaction rolls back.
            Err(refusal) => return Ok(refusal.into_response()),
        };
        let actor = audit::Actor::from_ctx(&ctx, &claims);
        if let Err(refusal) =
            admin_grants::audit_filed(&mut tx, &actor, &client, id, kind, &filed).await
        {
            return Ok(refusal.into_response());
        }
        Some(filed)
    } else {
        None
    };
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit user creation");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let (status, role, request) = match &filed {
        None => (StatusCode::OK, role, None),
        Some(f @ Filed::Requested(_)) => (
            StatusCode::ACCEPTED,
            stored_role.to_string(),
            Some(f.request_json(GrantKind::Promote)),
        ),
        Some(Filed::Bootstrapped(_)) => (StatusCode::OK, role, None),
    };
    info!(user_id = id, role = %role, pending_admin = request.is_some(), "User created");
    let user = UserInfo {
        id,
        name,
        email,
        role,
        created_at: format_rfc3339(created_at),
        disabled_at: None,
        active_sessions: 0,
        emergency_access: false,
        sso_identities: 0,
    };
    Ok(match request {
        None => (status, Json(user)).into_response(),
        Some(request) => {
            let mut body = serde_json::to_value(&user).unwrap_or_default();
            if let Some(map) = body.as_object_mut() {
                map.insert("admin_grant_request".into(), request);
            }
            (status, Json(body)).into_response()
        }
    })
}

/// Adds `fields` to a JSON object (no-op for any other value).
fn extend<const N: usize>(value: &mut serde_json::Value, fields: [(&str, serde_json::Value); N]) {
    if let Some(map) = value.as_object_mut() {
        for (k, v) in fields {
            map.insert(k.to_string(), v);
        }
    }
}

/// Incident response for a person (M8, review F1–F5), in the caller's
/// transaction: their pending change requests are rejected and their
/// scheduled changes deleted (each audited), what they left in flight as
/// an administrator (grant, retention and recovery requests; unused invites)
/// is closed, and so is what was pending for the account itself (grants,
/// recovery requests and unused invites to it; M9 review X1). Returns the counts for the disable or delete event.
async fn withdraw_person(
    tx: &mut sqlx::PgTransaction<'_>,
    (ctx, claims, client): (&AuthContext, &crate::auth::SessionClaims, &ClientInfo),
    id: i64,
    reason: &str,
) -> Result<serde_json::Value, StatusCode> {
    let (requests, schedules) = super::change_requests::withdraw_pending(
        tx,
        (ctx, claims, client),
        (super::change_requests::Author::Person, id),
        reason,
    )
    .await
    .map_err(lock_error(
        "Failed to withdraw the account's pending changes",
    ))?;
    let admin = crate::identity::admin_grants::withdraw_admin_work(tx, id)
        .await
        .map_err(lock_error("Failed to close the account's pending requests"))?;
    let for_account = crate::identity::admin_grants::withdraw_work_for_account(tx, id)
        .await
        .map_err(lock_error("Failed to close the requests for the account"))?;
    Ok(json!({
        "change_requests_withdrawn": requests,
        "scheduled_changes_cancelled": schedules,
        "admin_grant_requests_cancelled": admin.admin_grant_requests_cancelled,
        "sso_recovery_requests_cancelled": admin.sso_recovery_requests_cancelled,
        "sso_invites_deleted": admin.sso_invites_deleted,
        "requests_for_account_cancelled": for_account
            .admin_grant_requests_cancelled
            .saturating_add(for_account.sso_recovery_requests_cancelled),
        "invites_for_account_deleted": for_account.sso_invites_deleted,
    }))
}

pub async fn delete_user(
    State(state): State<AppState>,
    jar: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, StatusCode> {
    let claims = get_session_claims(&jar).ok_or(StatusCode::UNAUTHORIZED)?;
    // Prevent self-deletion — the client check can be bypassed via direct API calls.
    if claims.user_id == id {
        warn!(user_id = id, "Rejected self-delete attempt");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let client = ClientInfo::from_parts(Some(ip), &headers);

    // Use a transaction with FOR UPDATE so concurrent admin deletions cannot
    // both pass the "at least one admin remains" check simultaneously.
    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    // Single sign-on (M2): the last usable emergency administrator stays
    // while enforcement is on. Locks the policy row first (lock order).
    crate::identity::policy::protect_last_emergency(&mut tx, id)
        .await
        .map_err(|(status, _)| status)?;
    let user_row = sqlx::query(
        "SELECT role, disabled_at IS NOT NULL AS disabled FROM users WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(lock_error("Failed to fetch user for delete"))?
    .ok_or(StatusCode::NOT_FOUND)?;

    let role: String = user_row.get("role");
    let disabled: bool = user_row.get("disabled");

    if crate::authz::WorkspaceRole::from_stored(&role) == crate::authz::WorkspaceRole::Admin
        && !disabled
        && !another_enabled_admin(&mut tx, id).await?
    {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let mut details = withdraw_person(&mut tx, (&jar, &claims, &client), id, "deleted").await?;
    extend(&mut details, [("role", json!(role))]);
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to delete user");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::UserDelete,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&jar, &claims),
            client: &client,
            target_type: Some("user"),
            target_id: Some(id.to_string()),
            details: Some(details),
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit user deletion");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    tx.commit().await.map_err(|e| {
        error!(error = %e, "Transaction commit failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    info!(user_id = id, "User deleted");
    // Its sessions and tokens were deleted with it; close its streams now.
    super::account::signal_recheck(&state, id).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct UpdateUserRoleRequest {
    /// `admin`, or `editor` / `viewer` (both: workspace member).
    pub role: String,
}

/// `PATCH /api/users/{id}`: changes a workspace role (v0.3.0 M3, S-04).
///
/// Workspace admin, from a dashboard session with a password sign-in or
/// re-authentication in the last 15 minutes (not a token): granting or
/// removing workspace admin is the most sensitive change there is. Refused
/// for yourself, for the last enabled workspace admin, and (while single
/// sign-on is required) for the last usable emergency administrator. A
/// demotion takes away emergency access, closes the account's
/// workspace-wide streams on every instance, and applies to its next
/// request everywhere (roles are read per request). Audited in the same
/// transaction.
pub async fn update_user_role(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<UpdateUserRoleRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let fail = |status: StatusCode, msg: &str, code: &str| {
        (status, Json(json!({ "error": msg, "code": code })))
    };
    let (claims, _) =
        crate::identity::policy::require_recent_admin_for(&state, &ctx, "workspace roles").await?;
    let role = req.role.trim();
    if !matches!(role, "admin" | "editor" | "viewer") {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Role must be admin, editor or viewer.",
            "unknown_role",
        ));
    }
    if claims.user_id == id {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "You cannot change your own workspace role. Ask another administrator.",
            "self_change",
        ));
    }
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let status_only = |status: StatusCode| (status, Json(json!({ "error": "Internal error." })));
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| status_only(StatusCode::INTERNAL_SERVER_ERROR))?;

    // Lock order: policy row → users (as disable and delete).
    if role != "admin" {
        crate::identity::policy::protect_last_emergency(&mut tx, id).await?;
    }
    // The caller is still an enabled workspace admin at commit time: a
    // concurrent demotion of the caller waits for this transaction or is
    // seen here (lock order: policy row → caller → target → other admins).
    let caller: Option<String> = sqlx::query_scalar(
        "SELECT role FROM users WHERE id = $1 AND disabled_at IS NULL FOR SHARE",
    )
    .bind(claims.user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| status_only(lock_error("Failed to lock the caller")(e)))?;
    if !caller.is_some_and(|r| {
        crate::authz::WorkspaceRole::from_stored(&r) == crate::authz::WorkspaceRole::Admin
    }) {
        return Err(fail(
            StatusCode::FORBIDDEN,
            "Only workspace administrators can change workspace roles.",
            "not_admin",
        ));
    }
    let row = sqlx::query(
        "SELECT role, disabled_at IS NOT NULL AS disabled FROM users WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| status_only(lock_error("Failed to fetch user for role change")(e)))?
    .ok_or_else(|| fail(StatusCode::NOT_FOUND, "No such account.", "not_found"))?;
    let before: String = row.get("role");
    let disabled: bool = row.get("disabled");
    if before == role {
        return Ok((StatusCode::OK, Json(json!({ "id": id, "role": role }))));
    }
    // M5-3: becoming a workspace administrator needs a second administrator
    // (or the operator's bootstrap path): recorded as a request.
    if role == "admin" {
        let kind = GrantKind::Promote;
        let filed = admin_grants::file(&mut tx, &state, &claims, id, kind, true).await?;
        let actor = audit::Actor::from_ctx(&ctx, &claims);
        admin_grants::audit_filed(&mut tx, &actor, &client, id, kind, &filed).await?;
        tx.commit()
            .await
            .map_err(|_| status_only(StatusCode::INTERNAL_SERVER_ERROR))?;
        return Ok(match filed {
            Filed::Requested(request) => {
                info!(
                    user_id = id,
                    request_id = request,
                    "Promotion to administrator requested"
                );
                (
                    StatusCode::ACCEPTED,
                    Json(json!({ "id": id, "role": before,
                                 "admin_grant_request": filed.request_json(kind) })),
                )
            }
            Filed::Bootstrapped(applied) => {
                if applied.identities_unlinked > 0 {
                    super::account::signal_recheck(&state, id).await;
                }
                (
                    StatusCode::OK,
                    Json(json!({ "id": id, "role": "admin", "bootstrap": true,
                                 "identities_unlinked": applied.identities_unlinked })),
                )
            }
        });
    }
    let demotion =
        crate::authz::WorkspaceRole::from_stored(&before) == crate::authz::WorkspaceRole::Admin;
    if demotion
        && !disabled
        && !another_enabled_admin(&mut tx, id)
            .await
            .map_err(status_only)?
    {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "This is the last active workspace administrator.",
            "last_admin",
        ));
    }
    sqlx::query(
        "UPDATE users SET role = $1, \
             emergency_access = CASE WHEN $1 = 'admin' THEN emergency_access ELSE false END \
         WHERE id = $2",
    )
    .bind(role)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to update workspace role");
        status_only(StatusCode::INTERNAL_SERVER_ERROR)
    })?;
    // Promotions go through admin_grants (above): nothing to unlink here.
    let identities_unlinked = 0;
    // A demoted administrator's grant, retention and recovery requests and
    // unused invites are closed (M8): approving them, or redeeming an invite
    // they issued, needs them to still be an administrator.
    let withdrawn = if before == "admin" && role != "admin" {
        Some(
            crate::identity::admin_grants::withdraw_admin_work(&mut tx, id)
                .await
                .map_err(|e| {
                    error!(error = %e, "Failed to close the demoted administrator's requests");
                    status_only(StatusCode::INTERNAL_SERVER_ERROR)
                })?,
        )
    } else {
        None
    };
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::UserRoleUpdate,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&ctx, &claims),
            client: &client,
            target_type: Some("user"),
            target_id: Some(id.to_string()),
            details: Some(json!({ "before": before, "after": role,
                                  "identities_unlinked": identities_unlinked,
                                  "withdrawn": withdrawn })),
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit workspace role change");
        status_only(StatusCode::INTERNAL_SERVER_ERROR)
    })?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit workspace role change");
        status_only(StatusCode::INTERNAL_SERVER_ERROR)
    })?;
    info!(user_id = id, before = %before, after = %role, "Workspace role changed");
    if demotion {
        // Workspace-wide streams of a former admin close now on every
        // instance.
        super::account::signal_recheck(&state, id).await;
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "id": id, "role": role, "identities_unlinked": identities_unlinked })),
    ))
}

/// A database error while locking account rows. Two concurrent removals of
/// two different admins can deadlock (each holds its target and waits for
/// the other's); PostgreSQL aborts one, which is answered `409` (try again)
/// instead of `500`. The last-admin rule holds either way.
fn lock_error(what: &'static str) -> impl Fn(sqlx::Error) -> StatusCode {
    move |e| {
        if e.as_database_error()
            .and_then(|d| d.code())
            .is_some_and(|c| c == "40P01")
        {
            warn!("{what}: deadlock with a concurrent account change; answered 409");
            return StatusCode::CONFLICT;
        }
        error!(error = %e, "{what}");
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

/// Whether an enabled workspace admin other than `except` exists. Locks the
/// admin rows, so two concurrent removals (delete or disable) cannot both
/// pass and leave the workspace without one.
async fn another_enabled_admin(
    tx: &mut sqlx::PgTransaction<'_>,
    except: i64,
) -> Result<bool, StatusCode> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM (SELECT id FROM users \
          WHERE role = 'admin' AND disabled_at IS NULL AND id <> $1 ORDER BY id FOR UPDATE) AS a",
    )
    .bind(except)
    .fetch_one(&mut **tx)
    .await
    .map_err(lock_error("Failed to count admins"))?;
    Ok(count > 0)
}

fn admin_claims(ctx: &AuthContext) -> Result<SessionClaims, StatusCode> {
    get_session_claims(ctx).ok_or(StatusCode::UNAUTHORIZED)
}

/// `POST /api/users/{id}/disable`: the account can no longer sign in, and
/// its sessions, personal access tokens and streams stop working on every
/// instance. Its sessions are ended (they stay ended after reactivation);
/// its tokens are suspended, not deleted, and work again after reactivation.
/// Refused for yourself and for the last enabled workspace admin.
pub async fn disable_user(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let claims = admin_claims(&ctx)?;
    if claims.user_id == id {
        warn!(user_id = id, "Rejected self-disable attempt");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    // Single sign-on (M2): the last usable emergency administrator stays
    // while enforcement is on. Locks the policy row first (lock order).
    crate::identity::policy::protect_last_emergency(&mut tx, id)
        .await
        .map_err(|(status, _)| status)?;
    let row = sqlx::query(
        "SELECT role, disabled_at IS NOT NULL AS disabled FROM users WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(lock_error("Failed to fetch user for disable"))?
    .ok_or(StatusCode::NOT_FOUND)?;
    if row.get::<bool, _>("disabled") {
        return Ok(Json(json!({ "disabled": true, "sessions_ended": 0 })));
    }
    if crate::authz::WorkspaceRole::from_stored(&row.get::<String, _>("role"))
        == crate::authz::WorkspaceRole::Admin
        && !another_enabled_admin(&mut tx, id).await?
    {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    sqlx::query("UPDATE users SET disabled_at = NOW() WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to disable user");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let ended = sessions::revoke_all(&mut tx, id, RevokeReason::Disabled)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to end sessions of disabled user");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    // M4: external group memberships end with the account; after a
    // reactivation only a new sign-in brings them back.
    let groups_removed = crate::identity::groups::drop_user_memberships(&mut tx, id, None)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to remove external group memberships");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let mut details = withdraw_person(&mut tx, (&ctx, &claims, &client), id, "disabled").await?;
    extend(
        &mut details,
        [
            ("sessions_revoked", json!(ended)),
            ("external_group_memberships_removed", json!(groups_removed)),
        ],
    );
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::UserDisable,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&ctx, &claims),
            client: &client,
            target_type: Some("user"),
            target_id: Some(id.to_string()),
            details: Some(details),
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit disable");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit disable");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    info!(user_id = id, sessions_ended = ended, "User disabled");
    super::account::signal_recheck(&state, id).await;
    Ok(Json(json!({ "disabled": true, "sessions_ended": ended })))
}

/// `POST /api/users/{id}/enable`: reactivates a disabled account. Its
/// personal access tokens work again; its old sessions stay ended. A
/// disabled administrator or emergency administrator is reactivated only
/// with a second administrator's approval (M5-3): `202` with the request.
pub async fn enable_user(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, StatusCode> {
    let claims = admin_claims(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let recent = admin_grants::is_recent_session(&state, &ctx).await;
    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let state_row: Option<(bool, bool)> = sqlx::query_as(
        "SELECT disabled_at IS NOT NULL, disabled_at IS NOT NULL AND (role = 'admin' OR emergency_access) \
         FROM users WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to look up user");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let privileged = state_row.map(|(_, privileged)| privileged);
    // Whatever the account left pending was filed before it was disabled (a
    // disabled account files nothing): withdrawn before it is reactivated,
    // in case the disable skipped a row an approval held then (M8 review M1).
    if state_row.is_some_and(|(disabled, _)| disabled) {
        withdraw_person(&mut tx, (&ctx, &claims, &client), id, "disabled").await?;
    }
    if privileged == Some(true) {
        let kind = GrantKind::Reactivate;
        let filed = match admin_grants::file(&mut tx, &state, &claims, id, kind, recent).await {
            Ok(f) => f,
            Err(refusal) => return Ok(refusal.into_response()),
        };
        let actor = audit::Actor::from_ctx(&ctx, &claims);
        if let Err(refusal) =
            admin_grants::audit_filed(&mut tx, &actor, &client, id, kind, &filed).await
        {
            return Ok(refusal.into_response());
        }
        tx.commit().await.map_err(|e| {
            error!(error = %e, "Failed to commit the reactivation request");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        return Ok(match filed {
            Filed::Requested(_) => (
                StatusCode::ACCEPTED,
                Json(json!({ "disabled": true, "admin_grant_request": filed.request_json(kind) })),
            )
                .into_response(),
            Filed::Bootstrapped(_) => Json(json!({ "disabled": false })).into_response(),
        });
    }
    // An ID token issued while the account was disabled never restores
    // external group memberships (M4).
    let result = sqlx::query(
        "UPDATE users SET disabled_at = NULL, group_sync_not_before = NOW() \
         WHERE id = $1 AND disabled_at IS NOT NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to enable user");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    if result.rows_affected() == 0 {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| {
                error!(error = %e, "Failed to look up user");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        return if exists {
            Ok(Json(json!({ "disabled": false })).into_response())
        } else {
            Err(StatusCode::NOT_FOUND)
        };
    }
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::UserEnable,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&ctx, &claims),
            client: &client,
            target_type: Some("user"),
            target_id: Some(id.to_string()),
            details: None,
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit enable");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit enable");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    info!(user_id = id, "User reactivated");
    Ok(Json(json!({ "disabled": false })).into_response())
}

/// `GET /api/users/{id}/sessions`: an account's live sessions. Workspace
/// admins only, like `GET /api/users` (a read: an admin's read-only token may
/// list them too).
pub async fn list_user_sessions(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(id): Path<i64>,
) -> Result<Json<Vec<sessions::SessionInfo>>, StatusCode> {
    let claims = admin_claims(&ctx)?;
    if !crate::authz::is_workspace_admin(&claims) {
        return Err(StatusCode::FORBIDDEN);
    }
    let current = (claims.user_id == id)
        .then_some(claims.session_id)
        .flatten();
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to look up user");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    if !exists {
        return Err(StatusCode::NOT_FOUND);
    }
    let list = sessions::list(&state.db, id, current).await.map_err(|e| {
        error!(error = %e, "Failed to list sessions");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(list))
}

async fn admin_revoke(
    state: &AppState,
    ctx: &AuthContext,
    client: &ClientInfo,
    user_id: i64,
    session_id: Option<i64>,
) -> Result<u64, StatusCode> {
    let claims = admin_claims(ctx)?;
    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let ended = match session_id {
        Some(sid) => u64::from(
            sessions::revoke_one(&mut tx, user_id, sid, RevokeReason::Admin)
                .await
                .map_err(|e| {
                    error!(error = %e, "Failed to revoke session");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?,
        ),
        None => {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
                    .bind(user_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| {
                        error!(error = %e, "Failed to look up user");
                        StatusCode::INTERNAL_SERVER_ERROR
                    })?;
            if !exists {
                return Err(StatusCode::NOT_FOUND);
            }
            sessions::revoke_all(&mut tx, user_id, RevokeReason::Admin)
                .await
                .map_err(|e| {
                    error!(error = %e, "Failed to revoke sessions");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?
        }
    };
    if session_id.is_some() && ended == 0 {
        return Err(StatusCode::NOT_FOUND);
    }
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::AdminSessionRevoke,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(ctx, &claims),
            client,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            details: Some(json!({ "session_id": session_id, "sessions_revoked": ended })),
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit session revocation");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit session revocation");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    info!(
        user_id,
        ?session_id,
        sessions_ended = ended,
        "Sessions ended by an administrator"
    );
    super::account::signal_recheck(state, user_id).await;
    Ok(ended)
}

/// `DELETE /api/users/{id}/sessions`: signs the account out everywhere.
pub async fn revoke_user_sessions(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let ended = admin_revoke(&state, &ctx, &client, id, None).await?;
    Ok(Json(json!({ "sessions_ended": ended })))
}

/// `DELETE /api/users/{id}/sessions/{session_id}`: ends one session.
pub async fn revoke_user_session(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((id, session_id)): Path<(i64, i64)>,
) -> Result<StatusCode, StatusCode> {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    admin_revoke(&state, &ctx, &client, id, Some(session_id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// Read-only — any authenticated user reaches them; the handlers allow
/// workspace admins only.
pub fn read_router() -> Router<AppState> {
    Router::new()
        .route("/users", get(list_users))
        .route("/users/{id}/sessions", get(list_user_sessions))
}

// ---------------------------------------------------------------------------
// Routes: a refused change to an account is itself audited (M8, review Q4:
// last administrator, self-change, approver required, bootstrap consumed,
// re-authentication required). Outcome `denied`, with the refusal's code.
// ---------------------------------------------------------------------------

async fn create_user_route(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<CreateUserRequest>,
) -> Response {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let response = create_user(
        State(state.clone()),
        ctx.clone(),
        ClientIp(ip),
        headers,
        Json(req),
    )
    .await
    .into_response();
    audit::audit_refused_response(
        &state.db,
        Action::UserCreate,
        (&ctx, &client),
        ("user", None),
        response,
    )
    .await
}

async fn delete_user_route(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let response = delete_user(
        State(state.clone()),
        ctx.clone(),
        ClientIp(ip),
        headers,
        Path(id),
    )
    .await
    .into_response();
    audit::audit_refused_response(
        &state.db,
        Action::UserDelete,
        (&ctx, &client),
        ("user", Some(id.to_string())),
        response,
    )
    .await
}

async fn update_user_role_route(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<UpdateUserRoleRequest>,
) -> Response {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let response = update_user_role(
        State(state.clone()),
        ctx.clone(),
        ClientIp(ip),
        headers,
        Path(id),
        Json(req),
    )
    .await
    .into_response();
    audit::audit_refused_response(
        &state.db,
        Action::UserRoleUpdate,
        (&ctx, &client),
        ("user", Some(id.to_string())),
        response,
    )
    .await
}

async fn disable_user_route(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let response = disable_user(
        State(state.clone()),
        ctx.clone(),
        ClientIp(ip),
        headers,
        Path(id),
    )
    .await
    .into_response();
    audit::audit_refused_response(
        &state.db,
        Action::UserDisable,
        (&ctx, &client),
        ("user", Some(id.to_string())),
        response,
    )
    .await
}

async fn enable_user_route(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let response = enable_user(
        State(state.clone()),
        ctx.clone(),
        ClientIp(ip),
        headers,
        Path(id),
    )
    .await
    .into_response();
    audit::audit_refused_response(
        &state.db,
        Action::UserEnable,
        (&ctx, &client),
        ("user", Some(id.to_string())),
        response,
    )
    .await
}

/// Write routes — require admin role.
pub fn write_router() -> Router<AppState> {
    Router::new()
        .route("/users", post(create_user_route))
        .route("/users/{id}", delete(delete_user_route))
        .route("/users/{id}", patch(update_user_role_route))
        .route("/users/{id}/disable", post(disable_user_route))
        .route("/users/{id}/enable", post(enable_user_route))
        .route("/users/{id}/sessions", delete(revoke_user_sessions))
        .route(
            "/users/{id}/sessions/{session_id}",
            delete(revoke_user_session),
        )
}
