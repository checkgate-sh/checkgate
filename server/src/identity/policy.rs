//! Workspace single sign-on policy (v0.3.0 M2): enforcement, emergency
//! (break-glass) access, link invites and re-authentication.
//!
//! - `GET  /api/sso/policy`                         policy and readiness (admin)
//! - `PUT  /api/sso/policy`                         change it (admin, recent sign-in)
//! - `PUT  /api/users/{id}/emergency-access`        grant or remove (admin, recent sign-in)
//! - `POST /api/users/{id}/sso-invites`             single-use link invite (admin, recent sign-in)
//! - `POST /api/auth/sso-invite/start`              redeem one: `{code, provider}` (public)
//! - `GET  /api/sso-recovery-requests`              administrator recoveries (admin)
//! - `POST /api/sso-recovery-requests/{id}/approve` another admin approves the requester's link (recent sign-in)
//! - `POST /api/sso-recovery-requests/{id}/reject`  reject, or cancel one's own
//! - `POST /api/account/reauthenticate`             `{password}` (session)
//! - `POST /api/account/reauthenticate/sso`         `{provider}` (session)
//! - `POST /api/identity-providers/{id}/test-sign-in` (admin session)
//! - `GET  /api/identity-providers/test-result`     the claim preview (admin session)
//!
//! **Enforcement.** With `mode = required`, password sign-in is refused for
//! every account except emergency administrators (and, while the operator
//! sets `CHECKGATE_SSO_RECOVERY=admin-password`, administrators). Turning it
//! on needs a provider verified by a test sign-in since its last change, a
//! usable emergency administrator, and a way for the acting administrator to
//! sign in afterwards; it revokes every non-SSO session of the other
//! accounts. Personal access tokens get the D-10 limits while it is on (see
//! `auth::resolve_pat`). The policy row is locked first by every change that
//! could break these rules, so concurrent changes on any instance serialize.
//!
//! **Sensitive changes** (the policy, emergency access, invites, provider
//! settings) need a dashboard session, not a token, with a password sign-in
//! or a re-authentication in the last 15 minutes.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum_extra::extract::cookie::{Cookie, PrivateCookieJar};
use base64::Engine as _;
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sqlx::Row;
use time::OffsetDateTime;
use tracing::{error, info, warn};

use super::flow::{self, Begin, Intent};
use super::providers;
use crate::api::account::{session_of, signal_recheck, user_actor};
use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, SessionClaims};
use crate::client_ip::ClientIp;
use crate::sessions::{ClientInfo, RevokeReason};
use crate::state::AppState;

/// A password sign-in or re-authentication at most this old allows a
/// sensitive single sign-on change.
pub(crate) const RECENT_ADMIN_SECS: i64 = 15 * 60;
/// How long a link invite stays valid.
const INVITE_LIFETIME_HOURS: i64 = 24;
const MAX_DAYS: i32 = 90;

type ApiError = (StatusCode, Json<serde_json::Value>);

/// SQL condition on an invite `i` (`sso_link_invites`): whoever vouched for
/// it is still an enabled administrator — its issuer, and for a recovery
/// invite also the request's requester and approver (M8, review F1/F2). An
/// invite whose issuer was disabled, demoted or deleted (`created_by` NULL)
/// is void, so a stopped administrator cannot redeem a code they hold.
macro_rules! invite_vouched_sql {
    () => {
        "(EXISTS (SELECT 1 FROM users c WHERE c.id = i.created_by \
                    AND c.role = 'admin' AND c.disabled_at IS NULL) \
          AND (i.recovery_request_id IS NULL OR EXISTS ( \
                SELECT 1 FROM sso_recovery_requests r \
                  JOIN users rq ON rq.id = r.requested_by \
                  JOIN users ap ON ap.id = r.decided_by \
                 WHERE r.id = i.recovery_request_id \
                   AND rq.role = 'admin' AND rq.disabled_at IS NULL \
                   AND ap.role = 'admin' AND ap.disabled_at IS NULL)))"
    };
}
pub(crate) use invite_vouched_sql;

fn fail(status: StatusCode, msg: &str) -> ApiError {
    (status, Json(serde_json::json!({ "error": msg })))
}

fn fail_code(status: StatusCode, msg: &str, code: &str) -> ApiError {
    (
        status,
        Json(serde_json::json!({ "error": msg, "code": code })),
    )
}

fn internal(what: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| {
        // A deadlock with a concurrent change (e.g. disabling an
        // administrator while their request is approved): retryable, as in
        // admin_grants (M8 review M2).
        if e.as_database_error()
            .and_then(|d| d.code())
            .is_some_and(|c| c == "40P01")
        {
            warn!("{what}: deadlock with a concurrent change; answered 409");
            return fail_code(
                StatusCode::CONFLICT,
                "Another change happened at the same time. Try again.",
                "concurrent_change",
            );
        }
        error!(error = %e, "{what}");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
    }
}

fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

// ── The policy row ──────────────────────────────────────────────────────────

/// `sso_policy`.
#[derive(Debug, Clone)]
pub(crate) struct Policy {
    pub mode: String,
    pub enforced_since: Option<OffsetDateTime>,
    pub pat_max_days: i32,
    pub pat_idle_days: i32,
    /// Decision M5-2 (D-10 reconciled): a person's token also needs a single
    /// sign-on sign-in within this many days.
    pub sso_fresh_days: i32,
}

impl Policy {
    pub(crate) fn required(&self) -> bool {
        self.mode == "required"
    }
}

const POLICY_COLUMNS: &str = "mode, enforced_since, pat_max_days, pat_idle_days, sso_fresh_days";

fn policy_of(row: Option<sqlx::postgres::PgRow>) -> Policy {
    // Migration 035 inserts the row; without it, the default applies.
    row.map_or(
        Policy {
            mode: "optional".to_string(),
            enforced_since: None,
            pat_max_days: MAX_DAYS,
            pat_idle_days: 30,
            sso_fresh_days: 30,
        },
        |r| Policy {
            mode: r.get("mode"),
            enforced_since: r.get("enforced_since"),
            pat_max_days: r.get("pat_max_days"),
            pat_idle_days: r.get("pat_idle_days"),
            sso_fresh_days: r.get("sso_fresh_days"),
        },
    )
}

/// The policy, read without a lock.
pub(crate) async fn current(db: &sqlx::PgPool) -> Result<Policy, sqlx::Error> {
    let row = sqlx::query(&format!("SELECT {POLICY_COLUMNS} FROM sso_policy"))
        .fetch_optional(db)
        .await?;
    Ok(policy_of(row))
}

/// The policy under a share lock: a concurrent change waits for this
/// transaction (password sign-in, unlink).
pub(crate) async fn lock_shared(conn: &mut sqlx::PgConnection) -> Result<Policy, sqlx::Error> {
    let row = sqlx::query(&format!(
        "SELECT {POLICY_COLUMNS} FROM sso_policy FOR SHARE"
    ))
    .fetch_optional(&mut *conn)
    .await?;
    Ok(policy_of(row))
}

/// The policy under an exclusive lock (changes of the policy, of emergency
/// access, and of accounts that may be the last emergency administrator).
pub(crate) async fn lock_update(conn: &mut sqlx::PgConnection) -> Result<Policy, sqlx::Error> {
    let row = sqlx::query(&format!(
        "SELECT {POLICY_COLUMNS} FROM sso_policy FOR UPDATE"
    ))
    .fetch_optional(&mut *conn)
    .await?;
    Ok(policy_of(row))
}

/// Whether a password sign-in that passed the password check may get a
/// session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PasswordRule {
    Allowed,
    /// Allowed only by the operator's recovery override (audited).
    Recovery,
    SsoRequired,
}

/// Decides [`PasswordRule`] for `user_id` under a share lock on the policy.
pub(crate) async fn password_sign_in(
    conn: &mut sqlx::PgConnection,
    state: &AppState,
    user_id: i64,
) -> Result<PasswordRule, sqlx::Error> {
    let policy = lock_shared(conn).await?;
    if !policy.required() {
        return Ok(PasswordRule::Allowed);
    }
    let account: Option<(bool, String)> =
        sqlx::query_as("SELECT emergency_access, role FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(match account {
        // Deleted meanwhile: start_session refuses it.
        None => PasswordRule::Allowed,
        Some((true, role)) if is_admin_role(&role) => PasswordRule::Allowed,
        Some((_, role)) if is_admin_role(&role) && state.identity.cfg.sso_recovery => {
            PasswordRule::Recovery
        }
        Some(_) => PasswordRule::SsoRequired,
    })
}

fn is_admin_role(stored: &str) -> bool {
    crate::authz::WorkspaceRole::from_stored(stored) == crate::authz::WorkspaceRole::Admin
}

/// SQL: an emergency administrator who can actually sign in with a password.
const USABLE_EMERGENCY: &str = "u.role = 'admin' AND u.emergency_access AND u.disabled_at IS NULL \
     AND u.password_hash IS NOT NULL AND u.password_hash NOT LIKE 'cg-disabled:%'";

/// Usable emergency administrators other than `excluding`.
async fn usable_emergency(
    conn: &mut sqlx::PgConnection,
    excluding: Option<i64>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "SELECT count(*) FROM users u WHERE {USABLE_EMERGENCY} \
           AND ($1::bigint IS NULL OR u.id <> $1)"
    ))
    .bind(excluding)
    .fetch_one(&mut *conn)
    .await
}

/// Called (in the caller's transaction) before disabling, deleting or
/// demoting `target`: refuses when single sign-on is required and `target`
/// is the last usable emergency administrator. Locks the policy row, so two
/// such changes on different instances cannot both pass.
pub(crate) async fn protect_last_emergency(
    conn: &mut sqlx::PgConnection,
    target: i64,
) -> Result<(), ApiError> {
    let policy = lock_update(conn)
        .await
        .map_err(internal("Failed to lock the sign-in policy"))?;
    if !policy.required() {
        return Ok(());
    }
    let target_usable: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM users u WHERE u.id = $1 AND {USABLE_EMERGENCY})"
    ))
    .bind(target)
    .fetch_one(&mut *conn)
    .await
    .map_err(internal("Failed to read emergency access"))?;
    if target_usable
        && usable_emergency(conn, Some(target))
            .await
            .map_err(internal("Failed to count emergency administrators"))?
            == 0
    {
        return Err(fail_code(
            StatusCode::CONFLICT,
            "This is the last emergency administrator while single sign-on is required. Give another administrator emergency access first, or turn enforcement off.",
            "last_emergency_admin",
        ));
    }
    Ok(())
}

/// A dashboard session (not a token) of an administrator, with a password
/// sign-in or a re-authentication in the last [`RECENT_ADMIN_SECS`].
pub(crate) async fn require_recent_admin(
    state: &AppState,
    ctx: &AuthContext,
) -> Result<(SessionClaims, i64), ApiError> {
    require_recent_admin_for(state, ctx, "single sign-on settings").await
}

/// [`require_recent_admin`] for another sensitive change; `subject` names it
/// in the messages ("roles", "workspace roles", …).
pub(crate) async fn require_recent_admin_for(
    state: &AppState,
    ctx: &AuthContext,
    subject: &str,
) -> Result<(SessionClaims, i64), ApiError> {
    require_recent_session(state, ctx, subject, true).await
}

/// A dashboard session (not a token) with a password sign-in or a
/// re-authentication in the last [`RECENT_ADMIN_SECS`]; with `admin_only`,
/// of a workspace administrator.
pub(crate) async fn require_recent_session(
    state: &AppState,
    ctx: &AuthContext,
    subject: &str,
    admin_only: bool,
) -> Result<(SessionClaims, i64), ApiError> {
    let mut chars = subject.chars();
    let capitalized: String = chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default();
    let (claims, session_id) = session_of(ctx).map_err(|_| {
        fail_code(
            StatusCode::FORBIDDEN,
            &format!("{capitalized} can only be changed from the dashboard, not with a token."),
            "session_required",
        )
    })?;
    if admin_only && !crate::authz::is_workspace_admin(&claims) {
        return Err(fail(
            StatusCode::FORBIDDEN,
            &format!("Only workspace administrators can change {subject}."),
        ));
    }
    let recent: bool = sqlx::query_scalar(
        "SELECT (created_at > NOW() - $2 * interval '1 second' \
                 AND auth_method IN ('password', 'setup', 'break_glass')) \
             OR COALESCE(reauthenticated_at > NOW() - $2 * interval '1 second', false) \
         FROM user_sessions WHERE id = $1",
    )
    .bind(session_id)
    .bind(RECENT_ADMIN_SECS)
    .fetch_optional(&state.db)
    .await
    .map_err(internal("Failed to read session age"))?
    .unwrap_or(false);
    if !recent {
        return Err(fail_code(
            StatusCode::FORBIDDEN,
            &format!("Confirm it is you before changing {subject}."),
            "reauthentication_required",
        ));
    }
    Ok((claims, session_id))
}

// ── GET/PUT /api/sso/policy ─────────────────────────────────────────────────

#[derive(Serialize)]
struct EmergencyAdmin {
    id: i64,
    email: String,
    name: String,
    usable: bool,
}

#[derive(Serialize)]
struct VerifiedProvider {
    id: i64,
    slug: String,
    display_name: String,
}

#[derive(Serialize)]
pub struct PolicyView {
    mode: String,
    enforced_since: Option<String>,
    pat_max_days: i32,
    pat_idle_days: i32,
    /// Personal access tokens stop working once their owner has not signed
    /// in through single sign-on for this many days (M5-2).
    sso_fresh_days: i32,
    /// `CHECKGATE_SSO_RECOVERY` is set on the instance that answered.
    recovery_override_active: bool,
    verified_providers: Vec<VerifiedProvider>,
    emergency_admins: Vec<EmergencyAdmin>,
    /// Enabled accounts that could not sign in if enforcement were on: no
    /// identity at an enabled provider and no emergency access.
    accounts_without_sso: i64,
    /// Why enforcement cannot be turned on now (empty: it can).
    blockers: Vec<String>,
}

async fn verified_providers(
    conn: &mut sqlx::PgConnection,
    state: &AppState,
) -> Result<Vec<VerifiedProvider>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        "SELECT {} FROM identity_providers WHERE enabled ORDER BY display_name, id",
        providers::SELECT_COLUMNS
    ))
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .filter_map(providers::Provider::from_row)
        .filter(|p| p.verified() && p.client_secret(&state.identity.cfg).is_ok())
        .map(|p| VerifiedProvider {
            id: p.id,
            slug: p.slug,
            display_name: p.display_name,
        })
        .collect())
}

/// Everything enabling enforcement checks, read in `conn`'s transaction.
async fn readiness(
    conn: &mut sqlx::PgConnection,
    state: &AppState,
    actor: i64,
) -> Result<(Vec<VerifiedProvider>, Vec<EmergencyAdmin>, i64, Vec<String>), sqlx::Error> {
    let verified = verified_providers(conn, state).await?;
    let admins: Vec<EmergencyAdmin> = sqlx::query(&format!(
        "SELECT u.id, u.email, u.name, ({USABLE_EMERGENCY}) AS usable FROM users u \
          WHERE u.emergency_access ORDER BY u.email"
    ))
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(|r| EmergencyAdmin {
        id: r.get("id"),
        email: r.get("email"),
        name: r.get("name"),
        usable: r.get("usable"),
    })
    .collect();
    let verified_ids: Vec<i64> = verified.iter().map(|p| p.id).collect();
    let without: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users u WHERE u.disabled_at IS NULL AND NOT u.emergency_access \
           AND NOT EXISTS (SELECT 1 FROM user_identities i WHERE i.user_id = u.id \
                            AND i.provider_id = ANY($1))",
    )
    .bind(&verified_ids)
    .fetch_one(&mut *conn)
    .await?;
    let actor_ok: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM users u WHERE u.id = $1 AND {USABLE_EMERGENCY}) \
             OR EXISTS (SELECT 1 FROM user_identities i WHERE i.user_id = $1 \
                         AND i.provider_id = ANY($2))"
    ))
    .bind(actor)
    .bind(&verified_ids)
    .fetch_one(&mut *conn)
    .await?;
    let mut blockers = Vec::new();
    if verified.is_empty() {
        blockers.push(
            "No enabled provider is verified. Run a test sign-in on a provider (after its last change)."
                .to_string(),
        );
    }
    if !admins.iter().any(|a| a.usable) {
        blockers.push(
            "No usable emergency administrator. Give at least one administrator with a password emergency access."
                .to_string(),
        );
    }
    if !actor_ok {
        blockers.push(
            "You could not sign in afterwards. Link your account to a verified provider, or use an emergency administrator account."
                .to_string(),
        );
    }
    Ok((verified, admins, without, blockers))
}

async fn view(
    conn: &mut sqlx::PgConnection,
    state: &AppState,
    policy: &Policy,
    actor: i64,
) -> Result<PolicyView, sqlx::Error> {
    let (verified, admins, without, blockers) = readiness(conn, state, actor).await?;
    Ok(PolicyView {
        mode: policy.mode.clone(),
        enforced_since: policy.enforced_since.map(rfc3339),
        pat_max_days: policy.pat_max_days,
        pat_idle_days: policy.pat_idle_days,
        sso_fresh_days: policy.sso_fresh_days,
        recovery_override_active: state.identity.cfg.sso_recovery,
        verified_providers: verified,
        emergency_admins: admins,
        accounts_without_sso: without,
        blockers,
    })
}

/// `GET /api/sso/policy`.
pub async fn get_policy(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<PolicyView>, ApiError> {
    let claims = crate::auth::get_session_claims(&ctx)
        .filter(crate::authz::is_workspace_admin)
        .ok_or_else(|| {
            fail(
                StatusCode::FORBIDDEN,
                "Only workspace administrators can view single sign-on settings.",
            )
        })?;
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(internal("Failed to acquire a connection"))?;
    let policy = current(&state.db)
        .await
        .map_err(internal("Failed to read the sign-in policy"))?;
    Ok(Json(
        view(&mut conn, &state, &policy, claims.user_id)
            .await
            .map_err(internal("Failed to read the sign-in policy"))?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyInput {
    mode: Option<String>,
    pat_max_days: Option<i32>,
    pat_idle_days: Option<i32>,
    sso_fresh_days: Option<i32>,
}

/// `PUT /api/sso/policy`.
///
/// Before anything changes, every personal access token the current policy
/// refuses is given an expiry of now (M5): relaxing a limit or turning
/// enforcement off never brings a refused token back.
pub async fn put_policy(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(input): Json<PolicyInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (claims, session_id) = require_recent_admin(&state, &ctx).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let before = lock_update(&mut tx)
        .await
        .map_err(internal("Failed to lock the sign-in policy"))?;
    let mode = match input.mode.as_deref() {
        None => before.mode.clone(),
        Some(m @ ("optional" | "required")) => m.to_string(),
        Some(_) => {
            return Err(fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "mode must be optional or required.",
            ));
        }
    };
    let max_days = input.pat_max_days.unwrap_or(before.pat_max_days);
    let idle_days = input.pat_idle_days.unwrap_or(before.pat_idle_days);
    let fresh_days = input.sso_fresh_days.unwrap_or(before.sso_fresh_days);
    if !(1..=MAX_DAYS).contains(&max_days)
        || !(1..=MAX_DAYS).contains(&idle_days)
        || !(1..=MAX_DAYS).contains(&fresh_days)
    {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Token lifetimes must be 1 to 90 days.",
        ));
    }
    let enabling = mode == "required" && !before.required();
    if enabling {
        let (_, _, _, blockers) = readiness(&mut tx, &state, claims.user_id)
            .await
            .map_err(internal("Failed to check readiness"))?;
        if !blockers.is_empty() {
            return Err((
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "Single sign-on cannot be required yet.",
                    "code": "not_ready",
                    "blockers": blockers,
                })),
            ));
        }
    }
    // Under the policy row lock, with the policy still as it was.
    let tokens_ended = crate::auth::expire_refused_tokens(&mut tx, None)
        .await
        .map_err(internal("Failed to end refused tokens"))?;
    sqlx::query(
        "UPDATE sso_policy SET mode = $1, pat_max_days = $2, pat_idle_days = $3, \
             sso_fresh_days = $5, \
             enforced_since = CASE WHEN $1 = 'required' AND mode <> 'required' THEN NOW() \
                                   WHEN $1 = 'required' THEN enforced_since ELSE NULL END, \
             updated_at = NOW(), updated_by = $4",
    )
    .bind(&mode)
    .bind(max_days)
    .bind(idle_days)
    .bind(claims.user_id)
    .bind(fresh_days)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to update the sign-in policy"))?;
    // Turning enforcement on ends every password, setup and converted
    // legacy session of accounts without emergency access, on every
    // instance at its next request. SSO sessions continue.
    let ended: Vec<i64> = if enabling {
        sqlx::query_scalar(
            "WITH ended AS ( \
                 UPDATE user_sessions s SET revoked_at = NOW(), revoked_reason = $1 \
                   FROM users u \
                  WHERE u.id = s.user_id AND s.revoked_at IS NULL AND s.auth_method <> 'oidc' \
                    AND NOT u.emergency_access \
                 RETURNING s.user_id) \
             SELECT DISTINCT user_id FROM ended",
        )
        .bind(RevokeReason::SsoEnforced.as_str())
        .fetch_all(&mut *tx)
        .await
        .map_err(internal("Failed to end password sessions"))?
    } else {
        Vec::new()
    };
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::SsoPolicyUpdate,
            outcome: Outcome::Success,
            actor: &user_actor(&claims, session_id),
            client: &client,
            target_type: Some("workspace"),
            target_id: None,
            details: Some(serde_json::json!({
                "mode": mode, "previous_mode": before.mode,
                "pat_max_days": max_days, "pat_idle_days": idle_days,
                "sso_fresh_days": fresh_days,
                "accounts_signed_out": ended.len(),
                "tokens_ended": tokens_ended,
            })),
        },
    )
    .await
    .map_err(internal("Failed to audit the policy change"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the policy change"))?;
    for user_id in &ended {
        signal_recheck(&state, *user_id).await;
    }
    info!(by = claims.user_id, mode = %mode, accounts_signed_out = ended.len(), "Single sign-on policy updated");
    Ok(Json(serde_json::json!({
        "mode": mode,
        "pat_max_days": max_days,
        "pat_idle_days": idle_days,
        "sso_fresh_days": fresh_days,
        "tokens_ended": tokens_ended,
        "accounts_signed_out": ended.len(),
        "you_were_signed_out": ended.contains(&claims.user_id),
    })))
}

// ── Emergency access ────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmergencyInput {
    enabled: bool,
}

/// `PUT /api/users/{id}/emergency-access`.
///
/// A refusal (last emergency administrator, approver required,
/// re-authentication required) is itself audited (M8, outcome `denied`).
pub async fn set_emergency_route(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<EmergencyInput>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let response = set_emergency(
        State(state.clone()),
        ctx.clone(),
        ClientIp(ip),
        headers,
        Path(id),
        Json(input),
    )
    .await
    .into_response();
    audit::audit_refused_response(
        &state.db,
        Action::EmergencyAccess,
        (&ctx, &client),
        ("user", Some(id.to_string())),
        response,
    )
    .await
}

/// The change behind [`set_emergency_route`].
pub(crate) async fn set_emergency(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<EmergencyInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let (claims, session_id) = require_recent_admin(&state, &ctx).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let policy = lock_update(&mut tx)
        .await
        .map_err(internal("Failed to lock the sign-in policy"))?;
    let target: Option<(String, bool, bool, bool)> = sqlx::query_as(
        "SELECT role, disabled_at IS NULL, \
                password_hash IS NOT NULL AND password_hash NOT LIKE 'cg-disabled:%', \
                emergency_access \
           FROM users WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to load the account"))?;
    let Some((role, enabled, has_password, current)) = target else {
        return Err(fail(StatusCode::NOT_FOUND, "Not found."));
    };
    if input.enabled == current {
        return Ok((
            StatusCode::OK,
            Json(serde_json::json!({ "emergency_access": current })),
        ));
    }
    if input.enabled && (!is_admin_role(&role) || !enabled || !has_password) {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Emergency access is for enabled workspace administrators with a password.",
        ));
    }
    // M5-3: granting emergency access needs a second administrator (or the
    // operator's bootstrap path).
    if input.enabled {
        let kind = super::admin_grants::GrantKind::EmergencyAccess;
        let filed = super::admin_grants::file(&mut tx, &state, &claims, id, kind, true).await?;
        super::admin_grants::audit_filed(
            &mut tx,
            &user_actor(&claims, session_id),
            &client,
            id,
            kind,
            &filed,
        )
        .await?;
        tx.commit()
            .await
            .map_err(internal("Failed to commit the emergency access request"))?;
        return Ok(match filed {
            super::admin_grants::Filed::Requested(_) => (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({
                    "emergency_access": false,
                    "admin_grant_request": filed.request_json(kind),
                })),
            ),
            super::admin_grants::Filed::Bootstrapped(applied) => {
                if applied.identities_unlinked > 0 {
                    signal_recheck(&state, id).await;
                }
                (
                    StatusCode::OK,
                    Json(serde_json::json!({ "emergency_access": true, "bootstrap": true })),
                )
            }
        });
    }
    if !input.enabled
        && policy.required()
        && usable_emergency(&mut tx, Some(id))
            .await
            .map_err(internal("Failed to count emergency administrators"))?
            == 0
    {
        return Err(fail_code(
            StatusCode::CONFLICT,
            "This is the last emergency administrator while single sign-on is required. Give another administrator emergency access first.",
            "last_emergency_admin",
        ));
    }
    sqlx::query("UPDATE users SET emergency_access = $2 WHERE id = $1")
        .bind(id)
        .bind(input.enabled)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to update emergency access"))?;
    // Granting goes through admin_grants (above), which unlinks invite
    // identities (M4); removing unlinks nothing.
    let identities_unlinked = 0_u64;
    // Losing emergency access under enforcement ends its password sessions.
    let ended: u64 = if !input.enabled && policy.required() {
        sqlx::query(
            "UPDATE user_sessions SET revoked_at = NOW(), revoked_reason = $2 \
             WHERE user_id = $1 AND revoked_at IS NULL AND auth_method <> 'oidc'",
        )
        .bind(id)
        .bind(RevokeReason::SsoEnforced.as_str())
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to end password sessions"))?
        .rows_affected()
    } else {
        0
    };
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::EmergencyAccess,
            outcome: Outcome::Success,
            actor: &user_actor(&claims, session_id),
            client: &client,
            target_type: Some("user"),
            target_id: Some(id.to_string()),
            details: Some(
                serde_json::json!({ "enabled": input.enabled, "sessions_revoked": ended,
                                    "identities_unlinked": identities_unlinked }),
            ),
        },
    )
    .await
    .map_err(internal("Failed to audit emergency access"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit emergency access"))?;
    if ended > 0 || identities_unlinked > 0 {
        signal_recheck(&state, id).await;
    }
    info!(
        by = claims.user_id,
        user_id = id,
        enabled = input.enabled,
        "Emergency access changed"
    );
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({ "emergency_access": input.enabled })),
    ))
}

// ── Link invites ────────────────────────────────────────────────────────────

fn invite_hash(code: &str) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(b"checkgate sso invite\0");
    h.update(code.as_bytes());
    h.finalize().to_vec()
}

/// Whether the account is a workspace administrator or holds emergency
/// access: recovering its sign-in needs a second administrator (M4).
pub(crate) async fn is_privileged(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
) -> Result<bool, sqlx::Error> {
    Ok(
        sqlx::query_scalar("SELECT role = 'admin' OR emergency_access FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?
            .unwrap_or(false),
    )
}

/// Replaces the account's unused invites with a new one; returns the code
/// (shown once) and its expiry.
async fn issue_invite(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
    created_by: i64,
    recovery_request: Option<i64>,
) -> Result<(String, OffsetDateTime), ApiError> {
    sqlx::query("DELETE FROM sso_link_invites WHERE user_id = $1 AND used_at IS NULL")
        .bind(user_id)
        .execute(&mut *conn)
        .await
        .map_err(internal("Failed to replace invites"))?;
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    let code = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let expires_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO sso_link_invites (token_hash, user_id, created_by, expires_at, \
             recovery_request_id) \
         VALUES ($1, $2, $3, NOW() + $4 * interval '1 hour', $5) RETURNING expires_at",
    )
    .bind(invite_hash(&code))
    .bind(user_id)
    .bind(created_by)
    .bind(INVITE_LIFETIME_HOURS)
    .bind(recovery_request)
    .fetch_one(&mut *conn)
    .await
    .map_err(internal("Failed to create the invite"))?;
    Ok((code, expires_at))
}

/// Enabled administrators other than `excluding` (requester and target):
/// who could approve a recovery.
async fn other_admins(
    conn: &mut sqlx::PgConnection,
    excluding: [i64; 2],
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL \
           AND id <> $1 AND id <> $2",
    )
    .bind(excluding[0])
    .bind(excluding[1])
    .fetch_one(&mut *conn)
    .await
}

/// Records a recovery request for a privileged account (pending requests
/// for it are cancelled). Refused when no other administrator could approve
/// it: the operator's audited override is then the way.
async fn request_recovery(
    conn: &mut sqlx::PgConnection,
    (claims, session_id): (&SessionClaims, i64),
    client: &ClientInfo,
    target: i64,
) -> Result<serde_json::Value, ApiError> {
    if other_admins(conn, [claims.user_id, target])
        .await
        .map_err(internal("Failed to count administrators"))?
        == 0
    {
        return Err(fail_code(
            StatusCode::CONFLICT,
            "Recovering an administrator's sign-in needs another administrator to approve it, and there is none. \
             Ask the server operator to set CHECKGATE_SSO_RECOVERY=admin-password: the administrator can then \
             sign in with their password and link their identity from My account. Every such sign-in is recorded.",
            "approver_required",
        ));
    }
    sqlx::query(
        "UPDATE sso_recovery_requests SET outcome = 'cancelled', decided_at = NOW(), decided_by = $2 \
         WHERE user_id = $1 AND outcome IS NULL",
    )
    .bind(target)
    .bind(claims.user_id)
    .execute(&mut *conn)
    .await
    .map_err(internal("Failed to replace recovery requests"))?;
    // Unused invites of the account (one made before it became privileged
    // included) are replaced by the request's own (`issue_invite`).
    let (request_id, expires_at): (i64, OffsetDateTime) = sqlx::query_as(
        "INSERT INTO sso_recovery_requests (user_id, requested_by, expires_at) \
         VALUES ($1, $2, NOW() + $3 * interval '1 hour') RETURNING id, expires_at",
    )
    .bind(target)
    .bind(claims.user_id)
    .bind(INVITE_LIFETIME_HOURS)
    .fetch_one(&mut *conn)
    .await
    .map_err(internal("Failed to record the recovery request"))?;
    // Maker–checker: the requester holds the code, and it works only after
    // an independent administrator approves. The approver never sees it, so
    // neither of them can use it alone.
    let (code, _) = issue_invite(conn, target, claims.user_id, Some(request_id)).await?;
    audit::record(
        conn,
        audit::Event {
            action: Action::RecoveryRequest,
            outcome: Outcome::Success,
            actor: &user_actor(claims, session_id),
            client,
            target_type: Some("user"),
            target_id: Some(target.to_string()),
            details: Some(serde_json::json!({ "request_id": request_id })),
        },
    )
    .await
    .map_err(internal("Failed to audit the recovery request"))?;
    info!(
        target,
        request_id,
        by = claims.user_id,
        "Administrator recovery requested"
    );
    Ok(serde_json::json!({
        "status": "approval_required",
        "request_id": request_id,
        "code": code,
        "expires_at": rfc3339(expires_at),
    }))
}

#[derive(Serialize)]
pub struct RecoveryRequestView {
    id: i64,
    user_id: i64,
    user_email: String,
    user_name: String,
    requested_by: Option<i64>,
    requested_by_email: Option<String>,
    created_at: String,
    expires_at: String,
    /// `pending`, `approved`, `rejected`, `cancelled` or `expired`.
    status: String,
    decided_by_email: Option<String>,
    /// Whether the caller may approve it (not the requester or the target).
    can_approve: bool,
}

/// `GET /api/sso-recovery-requests`: pending ones and those decided in the
/// last 7 days (workspace admin).
pub async fn list_recovery_requests(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Vec<RecoveryRequestView>>, ApiError> {
    let claims = crate::auth::get_session_claims(&ctx)
        .filter(crate::authz::is_workspace_admin)
        .ok_or_else(|| {
            fail(
                StatusCode::FORBIDDEN,
                "Only workspace administrators can see this.",
            )
        })?;
    let rows = sqlx::query(
        "SELECT r.id, r.user_id, u.email, u.name, r.requested_by, q.email AS requested_by_email, \
                r.created_at, r.expires_at, r.outcome, d.email AS decided_by_email, \
                r.expires_at <= NOW() AS expired \
         FROM sso_recovery_requests r JOIN users u ON u.id = r.user_id \
         LEFT JOIN users q ON q.id = r.requested_by \
         LEFT JOIN users d ON d.id = r.decided_by \
         WHERE r.outcome IS NULL OR r.decided_at > NOW() - interval '7 days' \
         ORDER BY r.created_at DESC LIMIT 100",
    )
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list recovery requests"))?;
    Ok(Json(
        rows.iter()
            .map(|r| {
                let outcome: Option<String> = r.get("outcome");
                let expired: bool = r.get("expired");
                let user_id: i64 = r.get("user_id");
                let requested_by: Option<i64> = r.get("requested_by");
                let status = match outcome {
                    Some(o) => o,
                    None if expired => "expired".to_string(),
                    None => "pending".to_string(),
                };
                RecoveryRequestView {
                    id: r.get("id"),
                    user_id,
                    user_email: r.get("email"),
                    user_name: r.get("name"),
                    requested_by,
                    requested_by_email: r.get("requested_by_email"),
                    created_at: rfc3339(r.get("created_at")),
                    expires_at: rfc3339(r.get("expires_at")),
                    can_approve: status == "pending"
                        && claims.user_id != user_id
                        && requested_by != Some(claims.user_id),
                    status,
                    decided_by_email: r.get("decided_by_email"),
                }
            })
            .collect(),
    ))
}

/// The request, locked, with its target account locked first (the order
/// `create_invite` and the invite redemption use: account, then invite).
async fn lock_request(
    conn: &mut sqlx::PgConnection,
    id: i64,
) -> Result<(i64, Option<i64>, bool, OffsetDateTime), ApiError> {
    let target: Option<i64> =
        sqlx::query_scalar("SELECT user_id FROM sso_recovery_requests WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(internal("Failed to read the recovery request"))?;
    let target = target.ok_or_else(|| fail(StatusCode::NOT_FOUND, "Not found."))?;
    let enabled: Option<bool> =
        sqlx::query_scalar("SELECT disabled_at IS NULL FROM users WHERE id = $1 FOR UPDATE")
            .bind(target)
            .fetch_optional(&mut *conn)
            .await
            .map_err(internal("Failed to load the account"))?;
    let row: Option<(i64, Option<i64>, bool, OffsetDateTime)> = sqlx::query_as(
        "SELECT user_id, requested_by, outcome IS NULL AND expires_at > NOW(), created_at \
         FROM sso_recovery_requests WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to lock the recovery request"))?;
    let Some((user_id, requested_by, pending, created_at)) = row else {
        return Err(fail(StatusCode::NOT_FOUND, "Not found."));
    };
    if !pending {
        return Err(fail_code(
            StatusCode::CONFLICT,
            "This request was already decided or has expired.",
            "not_pending",
        ));
    }
    Ok((user_id, requested_by, enabled == Some(true), created_at))
}

/// An approver must have been an administrator, unchanged, since well
/// before the request: an account created, promoted, reactivated or given
/// emergency access in the day before the request (or after it) is not
/// independent of whoever made it. Since M5 this reads
/// `users.privileged_since` (maintained by a database trigger), not the
/// audit log, so audit retention can never make a new administrator look
/// tenured.
async fn recently_made_admin(
    conn: &mut sqlx::PgConnection,
    approver: i64,
    request_created: OffsetDateTime,
) -> Result<bool, sqlx::Error> {
    Ok(!super::admin_grants::tenured(conn, approver, request_created).await?)
}

/// `POST /api/sso-recovery-requests/{id}/approve`: another administrator
/// (not the requester, not the account itself, an administrator for at
/// least a day before the request), from a dashboard session with a recent
/// sign-in. Makes the requester's link usable; the approver never sees it.
///
/// A refused approval is itself audited (M8, outcome `denied`).
pub async fn approve_recovery_route(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let result = approve_recovery(
        State(state.clone()),
        ctx.clone(),
        ClientIp(ip),
        headers,
        Path(id),
    )
    .await;
    audit::audit_if_refused(
        &state.db,
        Action::RecoveryApprove,
        (&ctx, &client),
        ("sso_recovery_request", id.to_string()),
        audit::Place::default(),
        &result,
    )
    .await;
    result
}

/// The approval behind [`approve_recovery_route`].
pub(crate) async fn approve_recovery(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let (claims, session_id) = require_recent_admin_for(&state, &ctx, "recovery approvals").await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let (target, requested_by, enabled, created_at) = lock_request(&mut tx, id).await?;
    if claims.user_id == target || requested_by == Some(claims.user_id) {
        warn!(
            request_id = id,
            by = claims.user_id,
            "Recovery approval by requester or target refused"
        );
        return Err(fail_code(
            StatusCode::FORBIDDEN,
            "Another administrator must approve this: not the one who asked, and not the account being recovered.",
            "independent_approver_required",
        ));
    }
    if !enabled {
        return Err(fail(
            StatusCode::CONFLICT,
            "This account is disabled. Reactivate it first.",
        ));
    }
    // The approver is still an enabled administrator at commit time.
    let approver: Option<String> = sqlx::query_scalar(
        "SELECT role FROM users WHERE id = $1 AND disabled_at IS NULL FOR SHARE",
    )
    .bind(claims.user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to re-check the approver"))?;
    if approver.as_deref() != Some("admin") {
        return Err(fail(
            StatusCode::FORBIDDEN,
            "Only workspace administrators can approve this.",
        ));
    }
    // The requester holds the recovery code: they must still be an enabled
    // administrator (M8, review F1). Locked, so a concurrent disable or
    // demotion is either seen or waits. Lock order: approver → requester.
    let requester_role: Option<String> = match requested_by {
        Some(requester) => sqlx::query_scalar(
            "SELECT role FROM users WHERE id = $1 AND disabled_at IS NULL FOR SHARE",
        )
        .bind(requester)
        .fetch_optional(&mut *tx)
        .await
        .map_err(internal("Failed to re-check the requester"))?,
        None => None,
    };
    if requester_role.as_deref() != Some("admin") {
        warn!(
            request_id = id,
            by = claims.user_id,
            "Recovery approval refused: the requester is no longer an enabled administrator"
        );
        // Closed here, not left pending (M8 review M1).
        sqlx::query(
            "UPDATE sso_recovery_requests SET outcome = 'cancelled', decided_at = NOW() \
             WHERE id = $1 AND outcome IS NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to cancel the recovery request"))?;
        audit::record(
            &mut tx,
            audit::Event {
                action: Action::RecoveryReject,
                outcome: Outcome::Success,
                actor: &audit::Actor::system("approval"),
                client: &client,
                target_type: Some("user"),
                target_id: Some(target.to_string()),
                details: Some(
                    serde_json::json!({ "request_id": id, "reason": "requester_not_admin" }),
                ),
            },
        )
        .await
        .map_err(internal("Failed to audit the cancellation"))?;
        tx.commit()
            .await
            .map_err(internal("Failed to commit the cancellation"))?;
        return Err(fail_code(
            StatusCode::CONFLICT,
            "Whoever asked for this recovery is no longer an enabled administrator. Reject it, and ask again if it is still needed.",
            "requester_not_admin",
        ));
    }
    if recently_made_admin(&mut tx, claims.user_id, created_at)
        .await
        .map_err(internal("Failed to check the approver"))?
    {
        warn!(
            request_id = id,
            by = claims.user_id,
            "Recovery approval by a new administrator refused"
        );
        return Err(fail_code(
            StatusCode::FORBIDDEN,
            "Your administrator account is too new to approve this: it must have been an administrator, unchanged, for a day before the request.",
            "independent_approver_required",
        ));
    }
    sqlx::query(
        "UPDATE sso_recovery_requests SET outcome = 'approved', decided_at = NOW(), decided_by = $2 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(claims.user_id)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to approve the request"))?;
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::RecoveryApprove,
            outcome: Outcome::Success,
            actor: &user_actor(&claims, session_id),
            client: &client,
            target_type: Some("user"),
            target_id: Some(target.to_string()),
            details: Some(serde_json::json!({ "request_id": id, "requested_by": requested_by })),
        },
    )
    .await
    .map_err(internal("Failed to audit the approval"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the approval"))?;
    info!(
        request_id = id,
        target,
        by = claims.user_id,
        "Administrator recovery approved"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/sso-recovery-requests/{id}/reject`: any administrator (the
/// requester's own is recorded as cancelled).
pub async fn reject_recovery(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let claims = crate::auth::get_session_claims(&ctx)
        .filter(crate::authz::is_workspace_admin)
        .ok_or_else(|| {
            fail(
                StatusCode::FORBIDDEN,
                "Only workspace administrators can do this.",
            )
        })?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let (target, requested_by, _, _) = lock_request(&mut tx, id).await?;
    sqlx::query("DELETE FROM sso_link_invites WHERE recovery_request_id = $1 AND used_at IS NULL")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to remove the request's invite"))?;
    let outcome = if requested_by == Some(claims.user_id) {
        "cancelled"
    } else {
        "rejected"
    };
    sqlx::query(
        "UPDATE sso_recovery_requests SET outcome = $3, decided_at = NOW(), decided_by = $2 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(claims.user_id)
    .bind(outcome)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to decide the request"))?;
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::RecoveryReject,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&ctx, &claims),
            client: &client,
            target_type: Some("user"),
            target_id: Some(target.to_string()),
            details: Some(serde_json::json!({ "request_id": id, "outcome": outcome })),
        },
    )
    .await
    .map_err(internal("Failed to audit the decision"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the decision"))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/users/{id}/sso-invites`: a single-use link, valid 24 hours,
/// shown once. Replaces the account's unused invites. For an administrator
/// or emergency administrator it records a recovery request (`202`): the
/// link is returned to the requester but works only after another
/// administrator approves (M4).
pub async fn create_invite(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let (claims, session_id) = require_recent_admin(&state, &ctx).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let public = state.identity.cfg.public_url.as_ref().ok_or_else(|| {
        fail(
            StatusCode::CONFLICT,
            "Set CHECKGATE_PUBLIC_URL before creating sign-in invites.",
        )
    })?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let enabled: Option<bool> =
        sqlx::query_scalar("SELECT disabled_at IS NULL FROM users WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal("Failed to load the account"))?;
    match enabled {
        None => return Err(fail(StatusCode::NOT_FOUND, "Not found.")),
        Some(false) => {
            return Err(fail(
                StatusCode::CONFLICT,
                "This account is disabled. Reactivate it first.",
            ));
        }
        Some(true) => {}
    }
    // M4: recovering an administrator's sign-in needs a second
    // administrator. The request is recorded; the code is made at approval
    // and shown to the approver only, so the requester never holds it.
    if is_privileged(&mut tx, id)
        .await
        .map_err(internal("Failed to read the account"))?
    {
        let mut body = request_recovery(&mut tx, (&claims, session_id), &client, id).await?;
        tx.commit()
            .await
            .map_err(internal("Failed to commit the recovery request"))?;
        // The code leaves only inside the link (fragment), shown once.
        if let Some(obj) = body.as_object_mut()
            && let Some(serde_json::Value::String(code)) = obj.remove("code")
        {
            let url = format!(
                "{}/sso-invite#{code}",
                public.as_str().trim_end_matches('/')
            );
            obj.insert("url".into(), serde_json::Value::String(url));
        }
        return Ok((StatusCode::ACCEPTED, Json(body)));
    }
    let (code, expires_at) = issue_invite(&mut tx, id, claims.user_id, None).await?;
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::SsoInviteCreate,
            outcome: Outcome::Success,
            actor: &user_actor(&claims, session_id),
            client: &client,
            target_type: Some("user"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({ "expires_at": rfc3339(expires_at) })),
        },
    )
    .await
    .map_err(internal("Failed to audit the invite"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the invite"))?;
    // The code travels in the fragment: browsers never send it to a server.
    let url = format!(
        "{}/sso-invite#{code}",
        public.as_str().trim_end_matches('/')
    );
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "url": url, "expires_at": rfc3339(expires_at) })),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteStart {
    code: String,
    provider: String,
}

/// `POST /api/auth/sso-invite/start`: checks the invite (not used yet) and
/// starts a link at the provider; the callback links the identity, uses up
/// the invite and signs in.
pub async fn start_invite(
    State(state): State<AppState>,
    jar: PrivateCookieJar,
    Json(input): Json<InviteStart>,
) -> Result<(PrivateCookieJar, Json<serde_json::Value>), ApiError> {
    let invalid = || {
        fail_code(
            StatusCode::NOT_FOUND,
            "This invite is not valid or has expired. Ask a workspace administrator for a new one.",
            "invite_invalid",
        )
    };
    if input.code.is_empty() || input.code.len() > 128 || !flow::valid_slug(&input.provider) {
        return Err(invalid());
    }
    let hash = invite_hash(&input.code);
    let user_id: Option<i64> = sqlx::query_scalar(
        concat!(
            "SELECT i.user_id FROM sso_link_invites i JOIN users u ON u.id = i.user_id \
              WHERE i.token_hash = $1 AND i.used_at IS NULL AND i.expires_at > NOW() \
                AND u.disabled_at IS NULL \
                AND CASE WHEN i.recovery_request_id IS NOT NULL \
                         THEN EXISTS (SELECT 1 FROM sso_recovery_requests r \
                                       WHERE r.id = i.recovery_request_id AND r.outcome = 'approved') \
                         ELSE NOT (u.role = 'admin' OR u.emergency_access) END \
                AND ",
            invite_vouched_sql!()
        ),
    )
    .bind(&hash)
    .fetch_optional(&state.db)
    .await
    .map_err(internal("Failed to read the invite"))?;
    let user_id = user_id.ok_or_else(invalid)?;
    let provider = providers::by_slug(&state.db, &input.provider)
        .await
        .map_err(internal("Provider lookup failed"))?
        .filter(|p| p.enabled && p.has_client_secret())
        .ok_or_else(|| {
            fail(
                StatusCode::NOT_FOUND,
                "That sign-in method is not available.",
            )
        })?;
    let meta = state.identity.metadata(&provider).await.map_err(|e| {
        warn!(provider = %provider.slug, reason = e.code(), "Invite start: provider unavailable");
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "The identity provider cannot be reached right now. Try again later.",
        )
    })?;
    // The browser's previous session ends with the invite sign-in (L-5).
    let replaces = crate::sessions::presented_hash(&state.sessions, &jar);
    let b = Begin {
        intent: Intent::Invite,
        return_to: "/".to_string(),
        user_id: Some(user_id),
        session_id: None,
        replaces,
        invite: Some(hash),
    };
    let (jar, url) = flow::begin(&state, jar, &provider, &meta, b).map_err(|f| {
        warn!(reason = f.reason, "Invite start failed");
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "Sign-in is not available right now.",
        )
    })?;
    Ok((jar, Json(serde_json::json!({ "authorize_url": url }))))
}

// ── Re-authentication ───────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct PasswordReauth {
    password: String,
}

/// `POST /api/account/reauthenticate`: the password, under the sign-in
/// lockout limits. While single sign-on is required only emergency
/// administrators may use it; everyone else re-authenticates at the provider.
pub async fn reauthenticate_password(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(input): Json<PasswordReauth>,
) -> Result<StatusCode, ApiError> {
    let (claims, session_id) =
        session_of(&ctx).map_err(|s| fail(s, "Sign in to the dashboard first."))?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let policy = current(&state.db)
        .await
        .map_err(internal("Failed to read the sign-in policy"))?;
    if policy.required() {
        let emergency: bool =
            sqlx::query_scalar("SELECT emergency_access FROM users WHERE id = $1")
                .bind(claims.user_id)
                .fetch_optional(&state.db)
                .await
                .map_err(internal("Failed to read the account"))?
                .unwrap_or(false);
        if !emergency {
            return Err(fail_code(
                StatusCode::FORBIDDEN,
                "This workspace requires single sign-on. Confirm it is you with your sign-in provider.",
                "use_sso",
            ));
        }
    }
    super::account::verify_current_password(
        &state,
        &claims,
        session_id,
        &client,
        ip,
        &input.password,
        Action::Reauthenticate,
    )
    .await?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    sqlx::query(
        "UPDATE user_sessions SET reauthenticated_at = NOW() WHERE id = $1 AND user_id = $2",
    )
    .bind(session_id)
    .bind(claims.user_id)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to record re-authentication"))?;
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::Reauthenticate,
            outcome: Outcome::Success,
            actor: &user_actor(&claims, session_id),
            client: &client,
            target_type: Some("session"),
            target_id: Some(session_id.to_string()),
            details: Some(serde_json::json!({ "method": "password" })),
        },
    )
    .await
    .map_err(internal("Failed to audit re-authentication"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit re-authentication"))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SsoReauth {
    provider: String,
    return_to: Option<String>,
}

/// `POST /api/account/reauthenticate/sso`: `{ authorize_url }` at a provider
/// the account is linked to (`prompt=login`, `max_age=0`).
pub async fn reauthenticate_sso(
    State(state): State<AppState>,
    ctx: AuthContext,
    jar: PrivateCookieJar,
    Json(input): Json<SsoReauth>,
) -> Result<(PrivateCookieJar, Json<serde_json::Value>), ApiError> {
    let (claims, session_id) =
        session_of(&ctx).map_err(|s| fail(s, "Sign in to the dashboard first."))?;
    let provider = providers::by_slug(&state.db, &input.provider)
        .await
        .map_err(internal("Provider lookup failed"))?
        .filter(|p| p.enabled && p.has_client_secret())
        .ok_or_else(|| {
            fail(
                StatusCode::NOT_FOUND,
                "That sign-in method is not available.",
            )
        })?;
    let linked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_identities WHERE user_id = $1 AND provider_id = $2)",
    )
    .bind(claims.user_id)
    .bind(provider.id)
    .fetch_one(&state.db)
    .await
    .map_err(internal("Failed to check linked identities"))?;
    if !linked {
        return Err(fail(
            StatusCode::CONFLICT,
            "Your account is not linked to this sign-in method.",
        ));
    }
    let meta = state.identity.metadata(&provider).await.map_err(|e| {
        warn!(provider = %provider.slug, reason = e.code(), "Re-authentication: provider unavailable");
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "The identity provider cannot be reached right now. Try again later.",
        )
    })?;
    let return_to = flow::safe_return_to(Some(input.return_to.as_deref().unwrap_or("/account")));
    let (jar, url) = flow::begin(
        &state,
        jar,
        &provider,
        &meta,
        Begin::for_session(Intent::Reauth, &return_to, claims.user_id, session_id),
    )
    .map_err(|f| {
        warn!(reason = f.reason, "Re-authentication start failed");
        fail(StatusCode::SERVICE_UNAVAILABLE, "Not available right now.")
    })?;
    Ok((jar, Json(serde_json::json!({ "authorize_url": url }))))
}

// ── Test sign-in ────────────────────────────────────────────────────────────

/// `POST /api/identity-providers/{id}/test-sign-in`: an administrator signs
/// in at the provider (fresh authentication). Nothing is linked or signed
/// in; the callback shows the mapped claims and marks the provider verified.
/// Works before the provider is enabled.
pub async fn start_test(
    State(state): State<AppState>,
    ctx: AuthContext,
    jar: PrivateCookieJar,
    Path(id): Path<i64>,
) -> Result<(PrivateCookieJar, Json<serde_json::Value>), ApiError> {
    let (claims, session_id) = session_of(&ctx).map_err(|_| {
        fail(
            StatusCode::FORBIDDEN,
            "A test sign-in runs from the dashboard, not with a token.",
        )
    })?;
    if !crate::authz::is_workspace_admin(&claims) {
        return Err(fail(
            StatusCode::FORBIDDEN,
            "Only workspace administrators can test sign-in providers.",
        ));
    }
    let provider = providers::by_id(&state.db, id)
        .await
        .map_err(internal("Provider lookup failed"))?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Not found."))?;
    if state.identity.cfg.public_url.is_none() {
        return Err(fail(
            StatusCode::CONFLICT,
            "Set CHECKGATE_PUBLIC_URL on every server first.",
        ));
    }
    if let Err(why) = provider.client_secret(&state.identity.cfg) {
        return Err(fail(
            StatusCode::CONFLICT,
            &format!("The client secret is not available: {why}."),
        ));
    }
    let meta = state.identity.metadata(&provider).await.map_err(|e| {
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!(
                "The provider cannot be reached ({}). Run the connection test for details.",
                e.code()
            ),
        )
    })?;
    let (jar, url) = flow::begin(
        &state,
        jar,
        &provider,
        &meta,
        Begin::for_session(Intent::Test, "/settings/sso", claims.user_id, session_id),
    )
    .map_err(|f| {
        warn!(reason = f.reason, "Test sign-in start failed");
        fail(StatusCode::SERVICE_UNAVAILABLE, "Not available right now.")
    })?;
    Ok((jar, Json(serde_json::json!({ "authorize_url": url }))))
}

/// `GET /api/identity-providers/test-result`: the claim preview of the last
/// test sign-in in this browser, once.
pub async fn test_result(
    State(state): State<AppState>,
    ctx: AuthContext,
    jar: PrivateCookieJar,
) -> Result<(PrivateCookieJar, Json<flow::Preview>), ApiError> {
    let (claims, _) = session_of(&ctx).map_err(|s| fail(s, "Sign in to the dashboard first."))?;
    if !crate::authz::is_workspace_admin(&claims) {
        return Err(fail(StatusCode::FORBIDDEN, "Administrators only."));
    }
    let preview: Option<flow::Preview> = jar
        .get(flow::TEST_RESULT_COOKIE)
        .and_then(|c| serde_json::from_str(c.value()).ok());
    let jar = jar.remove(
        Cookie::build((flow::TEST_RESULT_COOKIE, ""))
            .path(flow::TEST_RESULT_PATH)
            .secure(state.sessions.cookie_secure)
            .http_only(true),
    );
    match preview {
        Some(p) => Ok((jar, Json(p))),
        None => Err(fail(StatusCode::NOT_FOUND, "No test sign-in result.")),
    }
}

/// Startup: an instance with the recovery override records it.
pub(crate) async fn record_recovery_override(db: &sqlx::PgPool) {
    let actor = audit::Actor {
        user_id: None,
        display: Some("operator".to_string()),
        auth_method: None,
        credential_id: None,
    };
    let client = ClientInfo {
        ip: None,
        user_agent: None,
    };
    audit::record_attempt(
        db,
        audit::Event {
            action: Action::SsoRecoveryOverride,
            outcome: Outcome::Success,
            actor: &actor,
            client: &client,
            target_type: Some("workspace"),
            target_id: None,
            details: Some(serde_json::json!({
                "variable": "CHECKGATE_SSO_RECOVERY", "value": "admin-password",
                "host": std::env::var("HOSTNAME").ok(),
            })),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_hash_is_domain_separated() {
        assert_ne!(invite_hash("abc"), Sha256::digest(b"abc").to_vec());
        assert_eq!(invite_hash("abc"), invite_hash("abc"));
        assert_ne!(invite_hash("abc"), invite_hash("abd"));
    }

    #[test]
    fn missing_policy_row_means_optional() {
        let p = policy_of(None);
        assert!(!p.required());
        assert_eq!(p.pat_max_days, 90);
    }
}
