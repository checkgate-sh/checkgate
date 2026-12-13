//! Personal access tokens — scoped, user-owned API credentials for CI/CD,
//! Terraform, and other automation. Unlike SDK keys (always admin-equivalent,
//! managed by an operator), a PAT acts *as its owning user* — same role, same
//! project memberships — and can be capped to `read_only` or `propose`
//! (reads plus proposing changes someone else must approve; see
//! `crate::auth::propose_route_allowed`).
//!
//! Tokens are self-service: a person lists, creates and revokes their own.
//! Since 0.3.0 M5 a workspace administrator can also list another person's
//! tokens (never their values) and revoke them permanently, one (with every
//! token it created) or all (`GET`/`DELETE /api/users/{id}/tokens[/{token_id}]`).
//! Disabling the account suspends its tokens; deleting it deletes them.
//! Service accounts have no personal access tokens (`auth::require_person`);
//! their own tokens are managed in `api::service_accounts`.
//!
//! **Token families (S-14, decision D-09).** A token may create another
//! (automation that rotates its own credential), never one with a higher
//! scope or a later expiry. The new token records its parent
//! (`parent_token_id`), and revoking a token revokes every token it created,
//! transitively, in one statement (`ON DELETE CASCADE`). A creation racing
//! with the revocation of its parent either fails (the parent row is gone
//! when the foreign key is checked: `401`) or commits first and is deleted
//! with it. Tokens created before 0.3.0 have no recorded parent: their
//! ancestry was never stored and cannot be reconstructed, so revoking one of
//! them revokes only itself.

use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, get_session_claims, hash_token};
use crate::client_ip::ClientIp;
use crate::sessions::ClientInfo;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
};
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tracing::{error, info, warn};

fn format_rfc3339(dt: time::OffsetDateTime) -> String {
    dt.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| dt.to_string())
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Safe to return in list responses — does NOT include the token value.
#[derive(Serialize)]
pub struct TokenInfo {
    pub id: i64,
    /// The token that created this one; `None` when it was created from a
    /// dashboard session (or before 0.3.0).
    pub parent_token_id: Option<i64>,
    pub name: String,
    /// First 12 chars of the token + "…" — safe to display.
    pub prefix: String,
    pub scope: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub expires_at: Option<String>,
}

/// Returned only once: when the token is first created.
#[derive(Serialize)]
pub struct NewTokenResponse {
    pub id: i64,
    pub name: String,
    /// Full token value — shown only once, never again.
    pub token: String,
    pub prefix: String,
    pub scope: String,
    pub created_at: String,
    pub expires_at: Option<String>,
}

#[derive(Deserialize)]
pub struct CreateTokenRequest {
    pub name: String,
    /// `"read_only"`, `"propose"` or `"read_write"`.
    pub scope: String,
    /// Number of days until expiry. `None` (or omitted) never expires.
    pub expires_in_days: Option<i64>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn generate_token() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("pat_{hex}")
}

fn prefix_of(token: &str) -> String {
    format!("{}…", token.chars().take(12).collect::<String>())
}

/// The calling user's id, from their session/PAT identity (which
/// `require_auth` resolved from the account row on this very request). Bare
/// SDK key auth (no per-user identity) cannot own tokens — there's no "self"
/// to scope them to.
fn current_user_id(ctx: &AuthContext) -> Result<i64, StatusCode> {
    get_session_claims(ctx)
        .map(|c| c.user_id)
        .ok_or(StatusCode::UNAUTHORIZED)
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub async fn list_tokens(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Vec<TokenInfo>>, StatusCode> {
    // A service account has no personal access tokens (M5): it sees only the
    // token it called with, so automation that learns its own scope here
    // (the MCP server) works with either kind of token. Its other tokens are
    // listed to administrators only.
    if let Some((crate::auth::Principal::Service, token_id)) = crate::auth::token(&ctx) {
        return own_service_token(&state, token_id).await.map(Json);
    }
    let user_id = current_user_id(&ctx)?;

    let rows = sqlx::query(
        "SELECT id, parent_token_id, name, prefix, scope, created_at, last_used_at, expires_at \
         FROM personal_access_tokens WHERE user_id = $1 ORDER BY created_at ASC",
    )
    .bind(user_id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list personal access tokens");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let tokens = rows
        .iter()
        .map(|row| TokenInfo {
            id: row.get("id"),
            parent_token_id: row.get("parent_token_id"),
            name: row.get("name"),
            prefix: row.get("prefix"),
            scope: row.get("scope"),
            created_at: format_rfc3339(row.get("created_at")),
            last_used_at: row
                .get::<Option<time::OffsetDateTime>, _>("last_used_at")
                .map(format_rfc3339),
            expires_at: row
                .get::<Option<time::OffsetDateTime>, _>("expires_at")
                .map(format_rfc3339),
        })
        .collect();

    Ok(Json(tokens))
}

/// The route of [`create_token`]: a refused token (a wider scope than the
/// caller's, outliving the caller's token, over the single sign-on cap) is
/// itself audited (M8).
async fn create_token_route(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<CreateTokenRequest>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let response = create_token(
        State(state.clone()),
        ctx.clone(),
        ClientIp(ip),
        headers,
        Json(req),
    )
    .await
    .into_response();
    crate::audit_events::audit_refused_response(
        &state.db,
        crate::audit_events::Action::TokenCreate,
        (&ctx, &client),
        ("token", None),
        response,
    )
    .await
}

#[allow(
    clippy::arithmetic_side_effects,
    reason = "`days` is validated into 1..=365 by the match arm guard before it reaches the addition"
)]
pub async fn create_token(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<CreateTokenRequest>,
) -> Result<Json<NewTokenResponse>, StatusCode> {
    // Defence in depth: the route is for people only (`require_person`).
    crate::auth::refuse_service(&ctx)?;
    let claims = get_session_claims(&ctx).ok_or(StatusCode::UNAUTHORIZED)?;
    let user_id = claims.user_id;
    let client = ClientInfo::from_parts(Some(ip), &headers);

    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 100 {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if !crate::auth::KNOWN_SCOPES.contains(&req.scope.as_str()) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    // A capped PAT may only mint tokens at most as capable as itself — a
    // leaked read-only or propose credential must not be able to self-escalate
    // by creating a more privileged replacement. Session cookies are uncapped;
    // a caller token with a scope this build does not know ranks as read-only.
    if let Some(caller_scope) = crate::auth::pat_scope(&ctx)
        && crate::auth::scope_rank(&req.scope) > crate::auth::scope_rank(caller_scope)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    // While single sign-on is required (D-10), every new token expires within
    // the policy's maximum (90 days by default); one without an expiry gets
    // the maximum.
    let policy = crate::identity::policy::current(&state.db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to read the sign-in policy");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let max_days = if policy.required() {
        i64::from(policy.pat_max_days)
    } else {
        365
    };
    let defaulted = req.expires_in_days.is_none() && policy.required();
    let requested = match req.expires_in_days {
        None if policy.required() => Some(max_days),
        other => other,
    };
    let mut expires_at = match requested {
        None => None,
        Some(days) if (1..=max_days).contains(&days) => {
            Some(time::OffsetDateTime::now_utc() + time::Duration::days(days))
        }
        Some(_) => return Err(StatusCode::UNPROCESSABLE_ENTITY),
    };
    // Nor may a token mint one that outlives it: an expiring PAT creating a
    // non-expiring one would turn a time-limited credential into a permanent one.
    if let Some(Some(caller_expiry)) = crate::auth::pat_expires_at(&ctx)
        && expires_at.is_none_or(|requested| requested > caller_expiry)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    // While single sign-on is required, the caller token's *effective*
    // expiry counts (D-10: an older token is capped at enforcement start +
    // the maximum), so a token minted by it cannot extend it (review F2).
    if policy.required()
        && let Some(caller) = crate::auth::pat_id(&ctx)
    {
        let effective: Option<time::OffsetDateTime> = sqlx::query_scalar(
            "SELECT LEAST(COALESCE(expires_at, 'infinity'::timestamptz), \
                          GREATEST(created_at, COALESCE($2, created_at)) \
                              + make_interval(days => $3)) \
               FROM personal_access_tokens WHERE id = $1",
        )
        .bind(caller)
        .bind(policy.enforced_since)
        .bind(policy.pat_max_days)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to read the calling token");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        match effective {
            Some(cap) if expires_at.is_some_and(|requested| requested <= cap) => {}
            // No expiry asked for: the token gets what the caller has left.
            Some(cap) if defaulted && cap > time::OffsetDateTime::now_utc() => {
                expires_at = Some(cap);
            }
            _ => return Err(StatusCode::FORBIDDEN),
        }
    }

    let token = generate_token();
    let hash = hash_token(&token);
    let prefix = prefix_of(&token);
    // The token that authenticated this request, if one did (D-09).
    let parent = crate::auth::pat_id(&ctx);

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let row = sqlx::query(
        "INSERT INTO personal_access_tokens \
             (user_id, name, token_hash, prefix, scope, expires_at, parent_token_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id, created_at",
    )
    .bind(user_id)
    .bind(&name)
    .bind(&hash)
    .bind(&prefix)
    .bind(&req.scope)
    .bind(expires_at)
    .bind(parent)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        // The account was deleted, or the parent token revoked, between
        // authentication and this insert.
        if e.as_database_error()
            .is_some_and(|d| d.is_foreign_key_violation())
        {
            return StatusCode::UNAUTHORIZED;
        }
        error!(error = %e, "Failed to create personal access token");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let id: i64 = row.get("id");
    let created_at: time::OffsetDateTime = row.get("created_at");
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::TokenCreate,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&ctx, &claims),
            client: &client,
            target_type: Some("token"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({
                "scope": req.scope,
                "expires_at": expires_at.map(format_rfc3339),
                "parent_token_id": parent,
            })),
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit token creation");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    tx.commit().await.map_err(|e| {
        if e.as_database_error()
            .is_some_and(|d| d.is_foreign_key_violation())
        {
            return StatusCode::UNAUTHORIZED;
        }
        error!(error = %e, "Failed to commit token creation");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    info!(token_id = id, user_id = user_id, scope = %req.scope, parent_token_id = ?parent, "Personal access token created");

    Ok(Json(NewTokenResponse {
        id,
        name,
        token,
        prefix,
        scope: req.scope,
        created_at: format_rfc3339(created_at),
        expires_at: expires_at.map(format_rfc3339),
    }))
}

/// Revokes a token and, through `ON DELETE CASCADE`, every token it created,
/// transitively. The descendants are counted first (for the audit event);
/// the cascade, not that count, is what guarantees none survives.
pub async fn revoke_token(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, StatusCode> {
    // Revoking is a write: a leaked read-only token must not be able to
    // delete the user's other (read-write) tokens.
    crate::auth::check_write_scope_ctx(&ctx)?;
    let claims = get_session_claims(&ctx).ok_or(StatusCode::UNAUTHORIZED)?;
    let user_id = claims.user_id;
    let client = ClientInfo::from_parts(Some(ip), &headers);

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let descendants: i64 = sqlx::query_scalar(
        "WITH RECURSIVE family AS ( \
             SELECT id FROM personal_access_tokens WHERE id = $1 AND user_id = $2 \
             UNION ALL \
             SELECT t.id FROM personal_access_tokens t JOIN family f ON t.parent_token_id = f.id \
         ) SELECT count(*) - 1 FROM family",
    )
    .bind(id)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to count descendant tokens");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let result = sqlx::query("DELETE FROM personal_access_tokens WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to revoke personal access token");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    if result.rows_affected() == 0 {
        return Err(StatusCode::NOT_FOUND);
    }
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::TokenRevoke,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&ctx, &claims),
            client: &client,
            target_type: Some("token"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({ "descendants_revoked": descendants.max(0) })),
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit token revocation");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit token revocation");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    info!(
        token_id = id,
        user_id = user_id,
        descendants_revoked = descendants,
        "Personal access token revoked"
    );
    super::account::signal_recheck(&state, user_id).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The calling service-account token, in the shape of the personal token
/// list (one entry).
async fn own_service_token(state: &AppState, token_id: i64) -> Result<Vec<TokenInfo>, StatusCode> {
    let row = sqlx::query(
        "SELECT id, name, prefix, scope, created_at, last_used_at, expires_at \
         FROM service_account_tokens WHERE id = $1",
    )
    .bind(token_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to read the service-account token");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(row
        .iter()
        .map(|row| TokenInfo {
            id: row.get("id"),
            parent_token_id: None,
            name: row.get("name"),
            prefix: row.get("prefix"),
            scope: row.get("scope"),
            created_at: format_rfc3339(row.get("created_at")),
            last_used_at: row
                .get::<Option<time::OffsetDateTime>, _>("last_used_at")
                .map(format_rfc3339),
            expires_at: Some(format_rfc3339(row.get("expires_at"))),
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Administrator inventory and revocation (M5)
// ---------------------------------------------------------------------------

/// `GET /api/users/{id}/tokens`: a person's tokens (never their values).
/// Workspace admins only; a read, so an admin's read-only token may too.
pub async fn admin_list_tokens(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(user_id): Path<i64>,
) -> Result<Json<Vec<TokenInfo>>, StatusCode> {
    let claims = get_session_claims(&ctx).ok_or(StatusCode::FORBIDDEN)?;
    if !crate::authz::is_workspace_admin(&claims) {
        return Err(StatusCode::FORBIDDEN);
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
        .bind(user_id)
        .fetch_one(&state.db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to look up the account");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    if !exists {
        return Err(StatusCode::NOT_FOUND);
    }
    let rows = sqlx::query(
        "SELECT id, parent_token_id, name, prefix, scope, created_at, last_used_at, expires_at \
         FROM personal_access_tokens WHERE user_id = $1 ORDER BY created_at ASC",
    )
    .bind(user_id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list personal access tokens");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(
        rows.iter()
            .map(|row| TokenInfo {
                id: row.get("id"),
                parent_token_id: row.get("parent_token_id"),
                name: row.get("name"),
                prefix: row.get("prefix"),
                scope: row.get("scope"),
                created_at: format_rfc3339(row.get("created_at")),
                last_used_at: row
                    .get::<Option<time::OffsetDateTime>, _>("last_used_at")
                    .map(format_rfc3339),
                expires_at: row
                    .get::<Option<time::OffsetDateTime>, _>("expires_at")
                    .map(format_rfc3339),
            })
            .collect(),
    ))
}

/// `DELETE /api/users/{id}/tokens/{token_id}`: revokes one of a person's
/// tokens and every token it created (the family cascade, D-09).
pub async fn admin_revoke_token(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((user_id, token_id)): Path<(i64, i64)>,
) -> Result<StatusCode, StatusCode> {
    admin_revoke(&state, &ctx, ip, &headers, user_id, Some(token_id)).await
}

/// `DELETE /api/users/{id}/tokens`: revokes all of a person's tokens.
pub async fn admin_revoke_all(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
) -> Result<StatusCode, StatusCode> {
    admin_revoke(&state, &ctx, ip, &headers, user_id, None).await
}

/// Behind `require_admin` (workspace admin; a session or `read_write`
/// token). Permanent: the rows are deleted, so neither reactivation, a
/// policy change, nor a rollback and re-upgrade brings them back.
async fn admin_revoke(
    state: &AppState,
    ctx: &AuthContext,
    ip: std::net::IpAddr,
    headers: &HeaderMap,
    user_id: i64,
    token_id: Option<i64>,
) -> Result<StatusCode, StatusCode> {
    let claims = get_session_claims(ctx).ok_or(StatusCode::FORBIDDEN)?;
    if !crate::authz::is_workspace_admin(&claims) {
        return Err(StatusCode::FORBIDDEN);
    }
    let client = ClientInfo::from_parts(Some(ip), headers);
    let db_err = |what: &'static str| {
        move |e: sqlx::Error| {
            error!(error = %e, "{what}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(db_err("Failed to begin transaction"))?;
    // Every token of the family, counted before the cascade (for the audit
    // event; the cascade is what guarantees none survives).
    let family: i64 = sqlx::query_scalar(
        "WITH RECURSIVE family AS ( \
             SELECT id FROM personal_access_tokens \
              WHERE user_id = $1 AND ($2::bigint IS NULL OR id = $2) \
             UNION \
             SELECT t.id FROM personal_access_tokens t JOIN family f ON t.parent_token_id = f.id \
         ) SELECT count(*) FROM family",
    )
    .bind(user_id)
    .bind(token_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(db_err("Failed to count the token family"))?;
    let deleted = sqlx::query(
        "DELETE FROM personal_access_tokens WHERE user_id = $1 AND ($2::bigint IS NULL OR id = $2)",
    )
    .bind(user_id)
    .bind(token_id)
    .execute(&mut *tx)
    .await
    .map_err(db_err("Failed to revoke personal access tokens"))?
    .rows_affected();
    if token_id.is_some() && deleted == 0 {
        return Err(StatusCode::NOT_FOUND);
    }
    let deleted = i64::try_from(deleted).unwrap_or(i64::MAX);
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::AdminTokenRevoke,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(ctx, &claims),
            client: &client,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            details: Some(serde_json::json!({
                "token_id": token_id,
                "all": token_id.is_none(),
                "revoked": family,
                "descendants_revoked": family.saturating_sub(deleted).max(0),
            })),
        },
    )
    .await
    .map_err(db_err("Failed to audit token revocation"))?;
    tx.commit()
        .await
        .map_err(db_err("Failed to commit token revocation"))?;
    warn!(
        user_id,
        by = claims.user_id,
        token_id = ?token_id,
        revoked = family,
        "Personal access token(s) revoked by an administrator"
    );
    if family > 0 {
        super::account::signal_recheck(state, user_id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// Read-only — any authenticated user (self-scoped inside the handler;
/// another person's tokens for workspace admins only).
pub fn read_router() -> Router<AppState> {
    Router::new()
        .route("/tokens", get(list_tokens))
        .route("/users/{id}/tokens", get(admin_list_tokens))
}

/// Administrator revocation — behind `require_admin`.
pub fn admin_write_router() -> Router<AppState> {
    Router::new()
        .route("/users/{id}/tokens", delete(admin_revoke_all))
        .route("/users/{id}/tokens/{token_id}", delete(admin_revoke_token))
}

/// Create/revoke — self-service, no elevated role required (self-scoped
/// inside the handler; a viewer can create their own read-only token).
pub fn self_service_router() -> Router<AppState> {
    Router::new()
        .route("/tokens", post(create_token_route))
        .route("/tokens/{id}", delete(revoke_token))
}
