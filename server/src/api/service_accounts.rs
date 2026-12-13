//! Service accounts (v0.3.0 M5, decisions M5-1 and M5-4).
//!
//! Machine identities for CI/CD, Terraform, the Kubernetes operator, the MCP
//! server and backend automation. Workspace administrators only:
//!
//! - `GET    /api/service-accounts`                               every service account
//! - `POST   /api/service-accounts`                               create `{name, description}`
//! - `GET    /api/service-accounts/{id}`                          project roles, tokens
//! - `PATCH  /api/service-accounts/{id}`                          rename, describe
//! - `POST   /api/service-accounts/{id}/disable`                  disable; revokes every token
//! - `POST   /api/service-accounts/{id}/enable`                   reactivate (recent sign-in); no token comes back
//! - `DELETE /api/service-accounts/{id}`                          delete with its tokens and roles
//! - `PUT    /api/service-accounts/{id}/projects/{project_id}`    give or change a role `{role | role_id}` (recent sign-in)
//! - `DELETE /api/service-accounts/{id}/projects/{project_id}`    take it away
//! - `POST   /api/service-accounts/{id}/tokens`                   new token `{name, scope, expires_in_days}` (recent sign-in), shown once
//! - `POST   /api/service-accounts/{id}/tokens/{token_id}/rotate` replace it `{grace_minutes?, expires_in_days?}` (recent sign-in), shown once
//! - `DELETE /api/service-accounts/{id}/tokens/{token_id}`        revoke one
//! - `DELETE /api/service-accounts/{id}/tokens`                   revoke all
//!
//! **Rules.**
//! - A service account is not a person: no email, password, identity,
//!   session, group, workspace role or emergency access. Its permissions come
//!   only from its project roles, capped by [`authz::SERVICE_CEILING`]: it
//!   never approves, never manages members, SDK keys, environments or
//!   projects, and protected environments and approval requirements apply to
//!   it like to anyone.
//! - Tokens (`cgs_…`, 256 random bits) are stored as SHA-256, shown once,
//!   always expire (at most [`MAX_TOKEN_DAYS`]), are scoped like personal
//!   access tokens (`read_only`, `propose`, `read_write`), and number at most
//!   [`MAX_TOKENS`] live per account. Only an administrator's dashboard
//!   session with a recent sign-in creates or rotates them: no token (a
//!   service token, or an administrator's personal access token) can mint
//!   one, so no credential family escapes revocation.
//! - Revoking deletes the row: nothing brings it back. Disabling the account
//!   revokes every token (M5-4), so reactivating it restores none.
//! - Every change is audited in its transaction, and the account's open
//!   streams are re-checked on every instance when its access may have
//!   shrunk (`RECHECK_ACCESS`; service account ids never equal a person's).

use crate::api::account::signal_recheck;
use crate::api::projects::{ApiError, RoleChoice, bare, fail, internal, resolve_role};
use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, SessionClaims, get_session_claims};
use crate::authz::{self, PermissionSet};
use crate::client_ip::ClientIp;
use crate::sessions::ClientInfo;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post, put},
};
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use sqlx::Row;
use tracing::{info, warn};

/// Most service accounts a workspace may have.
pub(crate) const MAX_SERVICE_ACCOUNTS: i64 = 500;
/// Most live (unexpired) tokens per service account.
pub(crate) const MAX_TOKENS: i64 = 10;
/// Longest token lifetime, in days.
pub(crate) const MAX_TOKEN_DAYS: i64 = 365;
/// Longest overlap of a rotated token with its replacement.
const MAX_GRACE_MINUTES: i64 = 1440;
const NAME_MAX: usize = 64;
const TOKEN_NAME_MAX: usize = 100;
const DESCRIPTION_MAX: usize = 500;
/// Serializes creation (the count limit) across instances.
const COUNT_LOCK: i64 = 0x6367_7376_6163; // "cgsvac"

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct ServiceAccountSummary {
    pub id: i64,
    pub name: String,
    pub description: String,
    /// `active` or `disabled`.
    pub status: &'static str,
    pub disabled_at: Option<String>,
    pub created_at: String,
    pub created_by: Option<String>,
    pub updated_at: String,
    pub projects: i64,
    /// Live (unexpired) tokens.
    pub tokens: i64,
    pub last_used_at: Option<String>,
    /// The soonest expiry among live tokens.
    pub next_expiry: Option<String>,
}

#[derive(Serialize)]
pub struct ServiceAccountGrant {
    pub project_id: String,
    pub project_name: String,
    /// The built-in key (`viewer`, `editor`, `admin`), or `custom`.
    pub role: String,
    pub role_id: i64,
    pub role_name: String,
    /// What the account may do here: the role's permissions within the
    /// service-account ceiling.
    pub permissions: Vec<&'static str>,
    /// What the role holds that a service account never gets.
    pub withheld: Vec<&'static str>,
}

#[derive(Serialize)]
pub struct ServiceTokenInfo {
    pub id: i64,
    pub name: String,
    /// First 12 characters and "…": safe to display.
    pub prefix: String,
    pub scope: String,
    pub created_at: String,
    pub created_by: Option<String>,
    pub expires_at: String,
    pub expired: bool,
    pub last_used_at: Option<String>,
    /// The token this one replaced.
    pub rotated_from: Option<i64>,
    /// Set when it was rotated: it ends at `expires_at` (the grace period).
    pub replaced_at: Option<String>,
}

#[derive(Serialize)]
pub struct ServiceAccountDetail {
    #[serde(flatten)]
    pub account: ServiceAccountSummary,
    pub grants: Vec<ServiceAccountGrant>,
    pub token_list: Vec<ServiceTokenInfo>,
    /// The most any role can give a service account.
    pub ceiling: Vec<&'static str>,
}

/// Returned once, when a token is created or rotated.
#[derive(Serialize)]
pub struct NewServiceToken {
    pub id: i64,
    pub service_account_id: i64,
    pub name: String,
    /// The full value: shown now, never again.
    pub token: String,
    pub prefix: String,
    pub scope: String,
    pub created_at: String,
    pub expires_at: String,
    pub rotated_from: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceAccountInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTokenInput {
    pub name: String,
    /// `read_only`, `propose` or `read_write`.
    pub scope: String,
    /// Required: 1 to [`MAX_TOKEN_DAYS`].
    pub expires_in_days: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RotateInput {
    /// How long the replaced token keeps working (0, the default, ends it
    /// now; at most a day).
    #[serde(default)]
    pub grace_minutes: Option<i64>,
    /// The new token's lifetime; by default the replaced token's.
    #[serde(default)]
    pub expires_in_days: Option<i64>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn rfc3339(t: time::OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn workspace_admin(ctx: &AuthContext) -> Result<SessionClaims, ApiError> {
    get_session_claims(ctx)
        .filter(authz::is_workspace_admin)
        .ok_or_else(|| bare(StatusCode::FORBIDDEN))
}

/// The caller is still an enabled workspace admin at commit time (lock
/// order: caller → service account → its tokens and grants → roles).
async fn lock_admin(conn: &mut sqlx::PgConnection, claims: &SessionClaims) -> Result<(), ApiError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM users WHERE id = $1 AND disabled_at IS NULL FOR SHARE",
    )
    .bind(claims.user_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to re-check the administrator"))?;
    if role.as_deref().map(authz::WorkspaceRole::from_stored) == Some(authz::WorkspaceRole::Admin) {
        Ok(())
    } else {
        Err(bare(StatusCode::FORBIDDEN))
    }
}

/// Locks the service account; `Some(disabled)` when it exists.
async fn lock_account(conn: &mut sqlx::PgConnection, id: i64) -> Result<bool, ApiError> {
    let disabled: Option<bool> = sqlx::query_scalar(
        "SELECT disabled_at IS NOT NULL FROM service_accounts WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to lock the service account"))?;
    disabled.ok_or_else(|| bare(StatusCode::NOT_FOUND))
}

fn check_text(raw: &str, max: usize, what: &str, code: &str) -> Result<String, ApiError> {
    let text = raw.trim();
    if text.is_empty() || text.chars().count() > max || text.chars().any(char::is_control) {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("Give the {what} 1 to {max} characters."),
            code,
        ));
    }
    Ok(text.to_string())
}

fn check_description(raw: &str) -> Result<String, ApiError> {
    let d = raw.trim();
    if d.chars().count() > DESCRIPTION_MAX || d.chars().any(|c| c.is_control() && c != '\n') {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The description can be at most 500 characters.",
            "invalid_description",
        ));
    }
    Ok(d.to_string())
}

fn unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|c| c == "23505")
}

fn name_taken() -> ApiError {
    fail(
        StatusCode::CONFLICT,
        "A service account with this name already exists.",
        "name_taken",
    )
}

/// `cgs_` + 64 hex characters (256 bits from the thread-local CSPRNG, which
/// the operating system seeds), and its SHA-256.
fn generate_token() -> (String, [u8; 32]) {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let token = format!("{}{hex}", crate::auth::SERVICE_TOKEN_PREFIX);
    let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    (token, hash)
}

fn prefix_of(token: &str) -> String {
    format!("{}…", token.chars().take(12).collect::<String>())
}

fn valid_days(days: i64) -> Result<i64, ApiError> {
    if (1..=MAX_TOKEN_DAYS).contains(&days) {
        Ok(days)
    } else {
        Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Service-account tokens must expire within 1 to 365 days.",
            "invalid_expiry",
        ))
    }
}

async fn audit_account(
    conn: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    claims: &SessionClaims,
    client: &ClientInfo,
    (action, account_id, details): (Action, i64, serde_json::Value),
    project_id: Option<&str>,
) -> Result<(), ApiError> {
    audit::record_at(
        conn,
        audit::Event {
            action,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(ctx, claims),
            client,
            target_type: Some("service_account"),
            target_id: Some(account_id.to_string()),
            details: Some(details),
        },
        audit::Place {
            project_id,
            environment_id: None,
        },
    )
    .await
    .map_err(internal("Failed to audit the service-account change"))
}

/// Incident response (M6): what a disabled or deleted service account left
/// waiting is withdrawn in the same transaction, so nobody approves a change
/// that automation filed before it was stopped, and no schedule it set runs
/// if it is reactivated. Its pending change requests become `rejected`
/// (reviewer: the administrator who disabled it, with a reason), its pending
/// scheduled changes are deleted; each is audited. Returns the counts.
/// Reactivating restores none of them.
async fn withdraw_pending(
    conn: &mut sqlx::PgConnection,
    (ctx, claims, client): (&AuthContext, &SessionClaims, &ClientInfo),
    account_id: i64,
    reason: &str,
) -> Result<(usize, usize), ApiError> {
    let requests = sqlx::query(
        "UPDATE change_requests SET status = 'rejected', reviewed_by = $2, \
                reviewed_by_user_id = $3, reviewed_at = NOW(), reason = $4 \
         WHERE requested_by_user_id = $1 AND requester_id_verified AND status = 'pending' \
         RETURNING id, environment_id::text AS environment_id, flag_key, action",
    )
    .bind(account_id)
    .bind(&claims.email)
    .bind(claims.user_id)
    .bind(format!("Withdrawn: the service account was {reason}."))
    .fetch_all(&mut *conn)
    .await
    .map_err(internal(
        "Failed to withdraw the service account's change requests",
    ))?;
    let schedules = sqlx::query(
        "DELETE FROM scheduled_changes \
         WHERE created_by_user_id = $1 AND executed_at IS NULL \
         RETURNING id::text AS id, environment_id::text AS environment_id, flag_key, \
                   scheduled_at::text AS scheduled_at",
    )
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(internal(
        "Failed to cancel the service account's scheduled changes",
    ))?;
    let actor = audit::Actor::from_ctx(ctx, claims);
    for r in &requests {
        let env: String = r.get("environment_id");
        audit::record_at(
            conn,
            audit::Event {
                action: Action::ChangeRequestReject,
                outcome: Outcome::Success,
                actor: &actor,
                client,
                target_type: Some("change_request"),
                target_id: Some(r.get::<i64, _>("id").to_string()),
                details: Some(json!({
                    "flag_key": r.get::<String, _>("flag_key"),
                    "kind": r.get::<String, _>("action"),
                    "requested_by_service_account": account_id,
                    "reason": format!("service_account_{reason}"),
                })),
            },
            audit::Place::environment(&env),
        )
        .await
        .map_err(internal("Failed to audit a withdrawn change request"))?;
    }
    for r in &schedules {
        let env: String = r.get("environment_id");
        audit::record_at(
            conn,
            audit::Event {
                action: Action::ScheduleDelete,
                outcome: Outcome::Success,
                actor: &actor,
                client,
                target_type: Some("scheduled_change"),
                target_id: Some(r.get::<String, _>("id")),
                details: Some(json!({
                    "flag_key": r.get::<String, _>("flag_key"),
                    "scheduled_at": r.get::<String, _>("scheduled_at"),
                    "scheduled_by_user_id": account_id,
                    "reason": format!("service_account_{reason}"),
                })),
            },
            audit::Place::environment(&env),
        )
        .await
        .map_err(internal("Failed to audit a cancelled scheduled change"))?;
    }
    Ok((requests.len(), schedules.len()))
}

const SUMMARY_COLUMNS: &str = "sa.id, sa.name, sa.description, sa.created_at, sa.updated_at, \
     sa.disabled_at, cu.name AS created_by_name, \
     (SELECT count(*) FROM service_account_project_roles s WHERE s.service_account_id = sa.id) AS projects, \
     (SELECT count(*) FROM service_account_tokens t \
        WHERE t.service_account_id = sa.id AND t.expires_at > NOW()) AS tokens, \
     (SELECT max(t.last_used_at) FROM service_account_tokens t \
        WHERE t.service_account_id = sa.id) AS last_used_at, \
     (SELECT min(t.expires_at) FROM service_account_tokens t \
        WHERE t.service_account_id = sa.id AND t.expires_at > NOW()) AS next_expiry";

fn summary(row: &sqlx::postgres::PgRow) -> ServiceAccountSummary {
    let disabled_at: Option<time::OffsetDateTime> = row.get("disabled_at");
    ServiceAccountSummary {
        id: row.get("id"),
        name: row.get("name"),
        description: row.get("description"),
        status: if disabled_at.is_some() {
            "disabled"
        } else {
            "active"
        },
        disabled_at: disabled_at.map(rfc3339),
        created_at: rfc3339(row.get("created_at")),
        created_by: row.get("created_by_name"),
        updated_at: rfc3339(row.get("updated_at")),
        projects: row.get("projects"),
        tokens: row.get("tokens"),
        last_used_at: row
            .get::<Option<time::OffsetDateTime>, _>("last_used_at")
            .map(rfc3339),
        next_expiry: row
            .get::<Option<time::OffsetDateTime>, _>("next_expiry")
            .map(rfc3339),
    }
}

/// The role's permissions a service account gets, and those it never gets.
fn split_permissions(role: PermissionSet) -> (Vec<&'static str>, Vec<&'static str>) {
    let granted = role.intersect(authz::SERVICE_CEILING);
    let withheld: Vec<&'static str> = role
        .ids()
        .into_iter()
        .filter(|id| !granted.ids().contains(id))
        .collect();
    (granted.ids(), withheld)
}

async fn read_summary(
    db: &sqlx::PgPool,
    id: i64,
) -> Result<Option<ServiceAccountSummary>, ApiError> {
    let row = sqlx::query(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM service_accounts sa \
         LEFT JOIN users cu ON cu.id = sa.created_by WHERE sa.id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(internal("Failed to read the service account"))?;
    Ok(row.as_ref().map(summary))
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

async fn list(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Vec<ServiceAccountSummary>>, ApiError> {
    workspace_admin(&ctx)?;
    let rows = sqlx::query(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM service_accounts sa \
         LEFT JOIN users cu ON cu.id = sa.created_by \
         ORDER BY lower(sa.name) LIMIT $1"
    ))
    .bind(MAX_SERVICE_ACCOUNTS)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list service accounts"))?;
    Ok(Json(rows.iter().map(summary).collect()))
}

async fn detail(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(id): Path<i64>,
) -> Result<Json<ServiceAccountDetail>, ApiError> {
    workspace_admin(&ctx)?;
    let account = read_summary(&state.db, id)
        .await?
        .ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    let grants = sqlx::query(
        "SELECT s.project_id::text AS project_id, p.name AS project_name, r.id AS role_id, \
                r.name AS role_name, r.builtin_key, r.permissions \
         FROM service_account_project_roles s \
         JOIN projects p ON p.id = s.project_id JOIN roles r ON r.id = s.role_id \
         WHERE s.service_account_id = $1 ORDER BY p.name, s.project_id",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to read the service account's roles"))?
    .iter()
    .map(|r| {
        let key: Option<String> = r.get("builtin_key");
        let stored: Vec<String> = r.get("permissions");
        let (permissions, withheld) =
            split_permissions(authz::role_permissions(key.as_deref(), &stored));
        ServiceAccountGrant {
            project_id: r.get("project_id"),
            project_name: r.get("project_name"),
            role: key.unwrap_or_else(|| "custom".to_string()),
            role_id: r.get("role_id"),
            role_name: r.get("role_name"),
            permissions,
            withheld,
        }
    })
    .collect();
    let token_list = sqlx::query(
        "SELECT t.id, t.name, t.prefix, t.scope, t.created_at, t.expires_at, \
                t.expires_at <= NOW() AS expired, t.last_used_at, t.rotated_from, t.replaced_at, \
                cu.name AS created_by_name \
         FROM service_account_tokens t LEFT JOIN users cu ON cu.id = t.created_by \
         WHERE t.service_account_id = $1 ORDER BY t.created_at, t.id",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to read the service account's tokens"))?
    .iter()
    .map(|r| ServiceTokenInfo {
        id: r.get("id"),
        name: r.get("name"),
        prefix: r.get("prefix"),
        scope: r.get("scope"),
        created_at: rfc3339(r.get("created_at")),
        created_by: r.get("created_by_name"),
        expires_at: rfc3339(r.get("expires_at")),
        expired: r.get("expired"),
        last_used_at: r
            .get::<Option<time::OffsetDateTime>, _>("last_used_at")
            .map(rfc3339),
        rotated_from: r.get("rotated_from"),
        replaced_at: r
            .get::<Option<time::OffsetDateTime>, _>("replaced_at")
            .map(rfc3339),
    })
    .collect();
    Ok(Json(ServiceAccountDetail {
        account,
        grants,
        token_list,
        ceiling: authz::SERVICE_CEILING.ids(),
    }))
}

// ---------------------------------------------------------------------------
// The account
// ---------------------------------------------------------------------------

async fn create(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(input): Json<ServiceAccountInput>,
) -> Result<(StatusCode, Json<ServiceAccountSummary>), ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let name = check_text(
        input.name.as_deref().unwrap_or_default(),
        NAME_MAX,
        "service account a name of",
        "invalid_name",
    )?;
    let description = check_description(input.description.as_deref().unwrap_or_default())?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(COUNT_LOCK)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to lock service-account creation"))?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM service_accounts")
        .fetch_one(&mut *tx)
        .await
        .map_err(internal("Failed to count service accounts"))?;
    if count >= MAX_SERVICE_ACCOUNTS {
        return Err(fail(
            StatusCode::CONFLICT,
            "This workspace has the most service accounts it can have (500). Delete one first.",
            "service_account_limit",
        ));
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO service_accounts (name, description, created_by) VALUES ($1, $2, $3) \
         RETURNING id",
    )
    .bind(&name)
    .bind(&description)
    .bind(claims.user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        if unique_violation(&e) {
            name_taken()
        } else {
            internal("Failed to create the service account")(e)
        }
    })?;
    audit_account(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (Action::ServiceAccountCreate, id, json!({ "name": name })),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the service account"))?;
    info!(service_account_id = id, "Service account created");
    let account = read_summary(&state.db, id)
        .await?
        .ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    Ok((StatusCode::CREATED, Json(account)))
}

async fn update(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ServiceAccountInput>,
) -> Result<Json<ServiceAccountSummary>, ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let name = input
        .name
        .as_deref()
        .map(|n| check_text(n, NAME_MAX, "service account a name of", "invalid_name"))
        .transpose()?;
    let description = input
        .description
        .as_deref()
        .map(check_description)
        .transpose()?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    lock_account(&mut tx, id).await?;
    let before = sqlx::query("SELECT name, description FROM service_accounts WHERE id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(internal("Failed to read the service account"))?;
    sqlx::query(
        "UPDATE service_accounts SET name = COALESCE($2, name), \
             description = COALESCE($3, description), updated_at = NOW() WHERE id = $1",
    )
    .bind(id)
    .bind(&name)
    .bind(&description)
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        if unique_violation(&e) {
            name_taken()
        } else {
            internal("Failed to update the service account")(e)
        }
    })?;
    let before_name: String = before.get("name");
    audit_account(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::ServiceAccountUpdate,
            id,
            json!({ "before": { "name": before_name },
                    "after": { "name": name.as_deref().unwrap_or(&before_name) },
                    "description_changed": description.is_some() }),
        ),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the service account"))?;
    let account = read_summary(&state.db, id)
        .await?
        .ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    Ok(Json(account))
}

/// Disables the account and revokes every token it has (M5-4). Takes effect
/// on every instance at the next request (tokens are read per request) and
/// closes its streams at once.
async fn disable(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    let already = lock_account(&mut tx, id).await?;
    let revoked = sqlx::query("DELETE FROM service_account_tokens WHERE service_account_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to revoke the service account's tokens"))?
        .rows_affected();
    if !already {
        sqlx::query(
            "UPDATE service_accounts SET disabled_at = NOW(), updated_at = NOW() WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to disable the service account"))?;
    }
    let (requests, schedules) =
        withdraw_pending(&mut tx, (&ctx, &claims, &client), id, "disabled").await?;
    if !already || revoked > 0 || requests > 0 || schedules > 0 {
        audit_account(
            &mut tx,
            &ctx,
            &claims,
            &client,
            (
                Action::ServiceAccountDisable,
                id,
                json!({
                    "tokens_revoked": revoked,
                    "change_requests_withdrawn": requests,
                    "scheduled_changes_cancelled": schedules,
                }),
            ),
            None,
        )
        .await?;
    }
    tx.commit()
        .await
        .map_err(internal("Failed to commit the disable"))?;
    info!(
        service_account_id = id,
        tokens_revoked = revoked,
        "Service account disabled"
    );
    signal_recheck(&state, id).await;
    Ok(Json(json!({
        "status": "disabled",
        "tokens_revoked": revoked,
        "change_requests_withdrawn": requests,
        "scheduled_changes_cancelled": schedules,
    })))
}

/// Reactivates the account: its project roles apply again; it has no token
/// until an administrator creates one.
async fn enable(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (claims, _) =
        crate::identity::policy::require_recent_admin_for(&state, &ctx, "service accounts").await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    if lock_account(&mut tx, id).await? {
        sqlx::query(
            "UPDATE service_accounts SET disabled_at = NULL, updated_at = NOW() WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to enable the service account"))?;
        audit_account(
            &mut tx,
            &ctx,
            &claims,
            &client,
            (Action::ServiceAccountEnable, id, json!({})),
            None,
        )
        .await?;
    }
    tx.commit()
        .await
        .map_err(internal("Failed to commit the enable"))?;
    Ok(Json(json!({ "status": "active" })))
}

async fn delete_account(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    lock_account(&mut tx, id).await?;
    let row = sqlx::query(
        "SELECT sa.name, \
            (SELECT count(*) FROM service_account_tokens t WHERE t.service_account_id = sa.id) AS tokens, \
            (SELECT count(*) FROM service_account_project_roles s WHERE s.service_account_id = sa.id) AS projects \
         FROM service_accounts sa WHERE sa.id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(internal("Failed to read the service account"))?;
    let (requests, schedules) =
        withdraw_pending(&mut tx, (&ctx, &claims, &client), id, "deleted").await?;
    sqlx::query("DELETE FROM service_accounts WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to delete the service account"))?;
    let name: String = row.get("name");
    let tokens: i64 = row.get("tokens");
    let projects: i64 = row.get("projects");
    audit_account(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::ServiceAccountDelete,
            id,
            json!({
                "name": name,
                "tokens_revoked": tokens,
                "grants_removed": projects,
                "change_requests_withdrawn": requests,
                "scheduled_changes_cancelled": schedules,
            }),
        ),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the delete"))?;
    info!(service_account_id = id, "Service account deleted");
    signal_recheck(&state, id).await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Project roles
// ---------------------------------------------------------------------------

/// Gives the service account a role in a project, or changes it. Needs a
/// dashboard session with a recent sign-in: it is a privilege change.
async fn set_grant(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((id, project_id)): Path<(i64, String)>,
    Json(choice): Json<RoleChoice>,
) -> Result<Json<ServiceAccountGrant>, ApiError> {
    let (claims, _) =
        crate::identity::policy::require_recent_admin_for(&state, &ctx, "service-account access")
            .await?;
    if !authz::is_uuid(&project_id) {
        return Err(bare(StatusCode::NOT_FOUND));
    }
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    lock_account(&mut tx, id).await?;
    let project_name: Option<String> =
        sqlx::query_scalar("SELECT name FROM projects WHERE id = $1::uuid FOR KEY SHARE")
            .bind(&project_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal("Failed to read the project"))?;
    let project_name = project_name.ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    let before = sqlx::query(
        "SELECT r.id, r.name, r.builtin_key, r.permissions FROM service_account_project_roles s \
         JOIN roles r ON r.id = s.role_id \
         WHERE s.service_account_id = $1 AND s.project_id = $2::uuid FOR UPDATE OF s",
    )
    .bind(id)
    .bind(&project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to read the current role"))?;
    let role = resolve_role(&mut tx, &choice).await?;
    sqlx::query(
        "INSERT INTO service_account_project_roles \
             (service_account_id, project_id, role_id, created_by) \
         VALUES ($1, $2::uuid, $3, $4) \
         ON CONFLICT (service_account_id, project_id) \
         DO UPDATE SET role_id = EXCLUDED.role_id, updated_at = NOW()",
    )
    .bind(id)
    .bind(&project_id)
    .bind(role.id)
    .bind(claims.user_id)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to set the service account's role"))?;
    let before_permissions = before.as_ref().map(|r| {
        let key: Option<String> = r.get("builtin_key");
        let stored: Vec<String> = r.get("permissions");
        authz::role_permissions(key.as_deref(), &stored)
    });
    audit_account(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::ServiceAccountGrantSet,
            id,
            json!({
                "project_id": project_id,
                "before": before.as_ref().map(|r| json!({
                    "role_id": r.get::<i64, _>("id"),
                    "role": r.get::<String, _>("name"),
                })),
                "after": { "role_id": role.id, "role": role.name },
            }),
        ),
        Some(&project_id),
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the role"))?;
    // A role that gives less than before closes what it no longer allows.
    if before_permissions.is_some_and(|b| !b.is_subset_of(role.permissions)) {
        signal_recheck(&state, id).await;
    }
    let (permissions, withheld) = split_permissions(role.permissions);
    Ok(Json(ServiceAccountGrant {
        project_id,
        project_name,
        role: role
            .builtin_key
            .clone()
            .unwrap_or_else(|| "custom".to_string()),
        role_id: role.id,
        role_name: role.name,
        permissions,
        withheld,
    }))
}

async fn remove_grant(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((id, project_id)): Path<(i64, String)>,
) -> Result<StatusCode, ApiError> {
    let claims = workspace_admin(&ctx)?;
    if !authz::is_uuid(&project_id) {
        return Err(bare(StatusCode::NOT_FOUND));
    }
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    lock_account(&mut tx, id).await?;
    let removed: Option<i64> = sqlx::query_scalar(
        "DELETE FROM service_account_project_roles \
         WHERE service_account_id = $1 AND project_id = $2::uuid RETURNING role_id",
    )
    .bind(id)
    .bind(&project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to remove the service account's role"))?;
    let role_id = removed.ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    audit_account(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::ServiceAccountGrantRemove,
            id,
            json!({ "project_id": project_id, "before": { "role_id": role_id } }),
        ),
        Some(&project_id),
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the removal"))?;
    signal_recheck(&state, id).await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

/// Locks the account and refuses a disabled one.
async fn lock_enabled_account(conn: &mut sqlx::PgConnection, id: i64) -> Result<(), ApiError> {
    if lock_account(conn, id).await? {
        return Err(fail(
            StatusCode::CONFLICT,
            "This service account is disabled. Enable it first.",
            "service_account_disabled",
        ));
    }
    Ok(())
}

#[allow(
    clippy::arithmetic_side_effects,
    reason = "`days` is validated into 1..=365 by valid_days before it reaches the addition"
)]
async fn create_token(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CreateTokenInput>,
) -> Result<(StatusCode, Json<NewServiceToken>), ApiError> {
    let (claims, _) = crate::identity::policy::require_recent_admin_for(
        &state,
        &ctx,
        "service-account credentials",
    )
    .await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let name = check_text(
        &input.name,
        TOKEN_NAME_MAX,
        "token a name of",
        "invalid_name",
    )?;
    if !crate::auth::KNOWN_SCOPES.contains(&input.scope.as_str()) {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Scope must be read_only, propose or read_write.",
            "invalid_scope",
        ));
    }
    let days = valid_days(input.expires_in_days.ok_or_else(|| {
        fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Service-account tokens must expire: give expires_in_days (1 to 365).",
            "expiry_required",
        )
    })?)?;
    let expires_at = time::OffsetDateTime::now_utc() + time::Duration::days(days);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    lock_enabled_account(&mut tx, id).await?;
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM service_account_tokens \
         WHERE service_account_id = $1 AND expires_at > NOW()",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(internal("Failed to count tokens"))?;
    if live >= MAX_TOKENS {
        return Err(fail(
            StatusCode::CONFLICT,
            "This service account has the most tokens it can have (10). Revoke one first.",
            "token_limit",
        ));
    }
    let (token, hash) = generate_token();
    let new = insert_token(
        &mut tx,
        (id, &name, &input.scope),
        (&token, &hash, expires_at),
        (claims.user_id, None),
    )
    .await?;
    audit_account(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::ServiceTokenCreate,
            id,
            json!({ "token_id": new.id, "scope": input.scope, "expires_at": new.expires_at }),
        ),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the token"))?;
    info!(service_account_id = id, token_id = new.id, scope = %new.scope, "Service-account token created");
    Ok((StatusCode::CREATED, Json(new)))
}

async fn insert_token(
    conn: &mut sqlx::PgConnection,
    (account_id, name, scope): (i64, &str, &str),
    (token, hash, expires_at): (&str, &[u8; 32], time::OffsetDateTime),
    (created_by, rotated_from): (i64, Option<i64>),
) -> Result<NewServiceToken, ApiError> {
    let prefix = prefix_of(token);
    let row = sqlx::query(
        "INSERT INTO service_account_tokens \
             (service_account_id, name, token_hash, prefix, scope, expires_at, created_by, rotated_from) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id, created_at",
    )
    .bind(account_id)
    .bind(name)
    .bind(hash.as_slice())
    .bind(&prefix)
    .bind(scope)
    .bind(expires_at)
    .bind(created_by)
    .bind(rotated_from)
    .fetch_one(&mut *conn)
    .await
    .map_err(internal("Failed to create the token"))?;
    Ok(NewServiceToken {
        id: row.get("id"),
        service_account_id: account_id,
        name: name.to_string(),
        token: token.to_string(),
        prefix,
        scope: scope.to_string(),
        created_at: rfc3339(row.get("created_at")),
        expires_at: rfc3339(expires_at),
        rotated_from,
    })
}

/// Replaces a token with a new one of the same name and scope. The old one
/// ends now, or after `grace_minutes` (at most a day) so a deployment can
/// switch over. A token can be rotated once: a second, concurrent rotation
/// waits for the first (account row lock) and is then refused.
#[allow(
    clippy::arithmetic_side_effects,
    reason = "days and minutes are validated into small ranges before the additions"
)]
async fn rotate_token(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((id, token_id)): Path<(i64, i64)>,
    input: Option<Json<RotateInput>>,
) -> Result<(StatusCode, Json<NewServiceToken>), ApiError> {
    let (claims, _) = crate::identity::policy::require_recent_admin_for(
        &state,
        &ctx,
        "service-account credentials",
    )
    .await?;
    let input = input.map(|Json(i)| i).unwrap_or_default();
    let grace = input.grace_minutes.unwrap_or(0);
    if !(0..=MAX_GRACE_MINUTES).contains(&grace) {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The grace period can be 0 to 1440 minutes.",
            "invalid_grace",
        ));
    }
    let requested_days = input.expires_in_days.map(valid_days).transpose()?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    lock_enabled_account(&mut tx, id).await?;
    let old = sqlx::query(
        "SELECT name, scope, created_at, expires_at, replaced_at IS NOT NULL AS replaced, \
                expires_at <= NOW() AS expired \
         FROM service_account_tokens WHERE id = $1 AND service_account_id = $2 FOR UPDATE",
    )
    .bind(token_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to read the token"))?
    .ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    if old.get::<bool, _>("replaced") || old.get::<bool, _>("expired") {
        return Err(fail(
            StatusCode::CONFLICT,
            "This token was already rotated or has expired. Create a new token instead.",
            "token_not_rotatable",
        ));
    }
    // With a grace period both tokens live for a while: stay within the
    // limit (review L1). Without one, the old token ends in this
    // transaction.
    if grace > 0 {
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM service_account_tokens \
             WHERE service_account_id = $1 AND expires_at > NOW()",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(internal("Failed to count tokens"))?;
        if live >= MAX_TOKENS {
            return Err(fail(
                StatusCode::CONFLICT,
                "This service account has the most tokens it can have (10). Rotate without a grace period, or revoke a token first.",
                "token_limit",
            ));
        }
    }
    let name: String = old.get("name");
    let scope: String = old.get("scope");
    let days = match requested_days {
        Some(days) => days,
        None => {
            let created: time::OffsetDateTime = old.get("created_at");
            let expires: time::OffsetDateTime = old.get("expires_at");
            (expires - created).whole_days().clamp(1, MAX_TOKEN_DAYS)
        }
    };
    let now = time::OffsetDateTime::now_utc();
    let (token, hash) = generate_token();
    let new = insert_token(
        &mut tx,
        (id, &name, &scope),
        (&token, &hash, now + time::Duration::days(days)),
        (claims.user_id, Some(token_id)),
    )
    .await?;
    if grace == 0 {
        sqlx::query("DELETE FROM service_account_tokens WHERE id = $1")
            .bind(token_id)
            .execute(&mut *tx)
            .await
            .map_err(internal("Failed to revoke the replaced token"))?;
    } else {
        sqlx::query(
            "UPDATE service_account_tokens SET replaced_at = NOW(), \
                 expires_at = LEAST(expires_at, NOW() + $2 * interval '1 minute') WHERE id = $1",
        )
        .bind(token_id)
        .bind(grace)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to end the replaced token"))?;
    }
    audit_account(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::ServiceTokenRotate,
            id,
            json!({ "token_id": new.id, "replaced_token_id": token_id,
                    "grace_minutes": grace, "expires_at": new.expires_at }),
        ),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the rotation"))?;
    info!(
        service_account_id = id,
        token_id = new.id,
        replaced = token_id,
        grace_minutes = grace,
        "Service-account token rotated"
    );
    if grace == 0 {
        signal_recheck(&state, id).await;
    }
    Ok((StatusCode::CREATED, Json(new)))
}

async fn revoke_token(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((id, token_id)): Path<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    revoke(&state, &ctx, ip, &headers, id, Some(token_id)).await
}

async fn revoke_all_tokens(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    revoke(&state, &ctx, ip, &headers, id, None).await
}

/// Revokes one token, or all (`None`). Revoking never needs a recent
/// sign-in: it only takes access away.
async fn revoke(
    state: &AppState,
    ctx: &AuthContext,
    ip: std::net::IpAddr,
    headers: &HeaderMap,
    id: i64,
    token_id: Option<i64>,
) -> Result<StatusCode, ApiError> {
    let claims = workspace_admin(ctx)?;
    let client = ClientInfo::from_parts(Some(ip), headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    lock_account(&mut tx, id).await?;
    let revoked = sqlx::query(
        "DELETE FROM service_account_tokens \
         WHERE service_account_id = $1 AND ($2::bigint IS NULL OR id = $2)",
    )
    .bind(id)
    .bind(token_id)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to revoke the token"))?
    .rows_affected();
    if token_id.is_some() && revoked == 0 {
        return Err(bare(StatusCode::NOT_FOUND));
    }
    audit_account(
        &mut tx,
        ctx,
        &claims,
        &client,
        (
            Action::ServiceTokenRevoke,
            id,
            match token_id {
                Some(t) => json!({ "token_id": t }),
                None => json!({ "all": true, "count": revoked }),
            },
        ),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the revocation"))?;
    if revoked > 0 {
        warn!(
            service_account_id = id,
            tokens = revoked,
            "Service-account token(s) revoked"
        );
        signal_recheck(state, id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// Reads: workspace admin, checked in the handler (any authenticated caller
/// reaches the read router).
pub fn read_router() -> Router<AppState> {
    Router::new()
        .route("/service-accounts", get(list))
        .route("/service-accounts/{id}", get(detail))
}

/// Writes: behind `require_admin` (workspace admin, never a `propose` or
/// read-only token, never a service account).
pub fn admin_write_router() -> Router<AppState> {
    Router::new()
        .route("/service-accounts", post(create))
        .route(
            "/service-accounts/{id}",
            axum::routing::patch(update).delete(delete_account),
        )
        .route("/service-accounts/{id}/disable", post(disable))
        .route("/service-accounts/{id}/enable", post(enable))
        .route(
            "/service-accounts/{id}/projects/{project_id}",
            put(set_grant).delete(remove_grant),
        )
        .route(
            "/service-accounts/{id}/tokens",
            post(create_token).delete(revoke_all_tokens),
        )
        .route(
            "/service-accounts/{id}/tokens/{token_id}",
            delete(revoke_token),
        )
        .route(
            "/service-accounts/{id}/tokens/{token_id}/rotate",
            post(rotate_token),
        )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, reason = "test code")]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_prefixed_random_and_hashed() {
        let (a, ha) = generate_token();
        let (b, hb) = generate_token();
        assert!(a.starts_with("cgs_") && a.len() == 4 + 64, "{a}");
        assert_ne!(a, b);
        assert_ne!(ha, hb);
        assert_eq!(ha, <[u8; 32]>::from(Sha256::digest(a.as_bytes())));
        assert!(!a.starts_with(crate::auth::PAT_PREFIX));
        assert_eq!(prefix_of(&a).chars().count(), 13);
        assert!(!prefix_of(&a).contains(&a[12..]));
    }

    #[test]
    fn withheld_permissions_are_reported() {
        let (granted, withheld) = split_permissions(authz::BuiltinRole::Admin.permissions());
        assert!(granted.contains(&"flag.write"));
        assert!(withheld.contains(&"change.approve"));
        assert!(withheld.contains(&"sdk_key.manage"));
        assert!(!granted.contains(&"change.approve"));
        let (_, none) = split_permissions(authz::BuiltinRole::Viewer.permissions());
        assert!(none.is_empty());
    }

    #[test]
    fn expiry_is_bounded() {
        assert!(valid_days(0).is_err());
        assert!(valid_days(366).is_err());
        assert!(valid_days(-1).is_err());
        assert_eq!(valid_days(365).unwrap(), 365);
        assert_eq!(valid_days(1).unwrap(), 1);
    }
}
