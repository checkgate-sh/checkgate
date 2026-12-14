//! My account (v0.3.0 M1a): the caller's own sessions and password.
//!
//! Every route here needs a **dashboard session**: a personal access token
//! cannot list or end sessions or change the password (`403`), so a leaked
//! token cannot sign its owner out or lock them out of their account.
//!
//! - `GET    /api/account/sessions`             live sessions, `current` marked
//! - `DELETE /api/account/sessions/{id}`        end one (the current one = logout)
//! - `POST   /api/account/sessions/revoke-all`  sign out everywhere, this browser too
//! - `POST   /api/account/password`             change the password; ends every
//!   other session and gives this browser a new session id
//!
//! Every change is audited in the transaction that makes it, and every
//! instance closes the affected streams at once ([`signal_recheck`]).

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
};
use axum_extra::extract::cookie::PrivateCookieJar;
use serde::Deserialize;
use sqlx::Row;
use tracing::{error, info, warn};

use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, SessionClaims};
use crate::client_ip::ClientIp;
use crate::sessions::{self, AuthMethod, ClientInfo, RevokeReason};
use crate::state::AppState;

/// Longest password accepted: bounds the Argon2 input.
const PASSWORD_MAX: usize = 1024;
const PASSWORD_MIN: usize = 8;

/// Tells every instance to re-check `user_id`'s open streams now. If Redis
/// does not take the signal, other instances close them at their next
/// periodic recheck (`SSE_SESSION_RECHECK_SECS`); REST requests are never
/// affected, because each one reads the session or token row.
pub(crate) async fn signal_recheck(state: &AppState, user_id: i64) {
    let event = crate::sync::SyncEvent::recheck_access(user_id);
    if !crate::sync::publish_and_relay(state, event).await {
        warn!(
            user_id,
            "Credential change could not be published to Redis: streams on other \
             instances close at their next access recheck"
        );
    }
}

/// [`signal_recheck`] for every user in `user_ids` (group changes, M4):
/// batched, so a group of thousands costs a few messages.
pub(crate) async fn signal_recheck_many(state: &AppState, user_ids: &[i64]) {
    for event in crate::sync::SyncEvent::recheck_access_many(user_ids) {
        let users = event.recheck_user_ids.len();
        if !crate::sync::publish_and_relay(state, event).await {
            warn!(
                users,
                "Access change could not be published to Redis: streams on other \
                 instances close at their next access recheck"
            );
        }
    }
}

/// The caller's dashboard session, or `403` for a token.
pub(crate) fn session_of(ctx: &AuthContext) -> Result<(SessionClaims, i64), StatusCode> {
    let claims = crate::auth::session(ctx).ok_or(StatusCode::FORBIDDEN)?;
    let id = claims.session_id.ok_or(StatusCode::FORBIDDEN)?;
    Ok((claims.clone(), id))
}

fn db_error(what: &'static str) -> impl Fn(sqlx::Error) -> StatusCode {
    move |e| {
        error!(error = %e, "{what}");
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

pub(crate) fn user_actor(claims: &SessionClaims, session_id: i64) -> audit::Actor {
    audit::Actor {
        user_id: Some(claims.user_id),
        display: Some(claims.email.clone()),
        auth_method: Some("session"),
        credential_id: Some(session_id),
    }
}

pub async fn list_sessions(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Vec<sessions::SessionInfo>>, StatusCode> {
    let (claims, current) = session_of(&ctx)?;
    let list = sessions::list(&state.db, claims.user_id, Some(current))
        .await
        .map_err(db_error("Failed to list sessions"))?;
    Ok(Json(list))
}

pub async fn revoke_session(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    jar: PrivateCookieJar,
    Path(id): Path<i64>,
) -> Result<(PrivateCookieJar, StatusCode), StatusCode> {
    let (claims, current) = session_of(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(db_error("Failed to begin transaction"))?;
    if !sessions::revoke_one(&mut tx, claims.user_id, id, RevokeReason::User)
        .await
        .map_err(db_error("Failed to revoke session"))?
    {
        return Err(StatusCode::NOT_FOUND);
    }
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::SessionRevoke,
            outcome: Outcome::Success,
            actor: &user_actor(&claims, current),
            client: &client,
            target_type: Some("session"),
            target_id: Some(id.to_string()),
            details: None,
        },
    )
    .await
    .map_err(db_error("Failed to audit session revocation"))?;
    tx.commit().await.map_err(db_error("Failed to commit"))?;
    info!(
        user_id = claims.user_id,
        session_id = id,
        "Session ended by its owner"
    );
    signal_recheck(&state, claims.user_id).await;
    let jar = if id == current {
        state.sessions.clear(jar)
    } else {
        jar
    };
    Ok((jar, StatusCode::NO_CONTENT))
}

/// Sign out everywhere, this browser included.
pub async fn revoke_all_sessions(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    jar: PrivateCookieJar,
) -> Result<(PrivateCookieJar, Json<serde_json::Value>), StatusCode> {
    let (claims, current) = session_of(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(db_error("Failed to begin transaction"))?;
    let ended = sessions::revoke_all(&mut tx, claims.user_id, RevokeReason::SignOutEverywhere)
        .await
        .map_err(db_error("Failed to revoke sessions"))?;
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::SessionsRevokeAll,
            outcome: Outcome::Success,
            actor: &user_actor(&claims, current),
            client: &client,
            target_type: Some("user"),
            target_id: Some(claims.user_id.to_string()),
            details: Some(serde_json::json!({ "sessions": ended })),
        },
    )
    .await
    .map_err(db_error("Failed to audit sign-out"))?;
    tx.commit().await.map_err(db_error("Failed to commit"))?;
    info!(
        user_id = claims.user_id,
        sessions = ended,
        "Signed out everywhere"
    );
    signal_recheck(&state, claims.user_id).await;
    Ok((
        state.sessions.clear(jar),
        Json(serde_json::json!({ "sessions_ended": ended })),
    ))
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

/// Changes the caller's password. The current password is required (a
/// stolen session alone cannot take the account over) and is checked under
/// the sign-in lockout limits. On success every session of the account ends,
/// this browser gets a new session id (rotation), and personal access tokens
/// keep working: they are separate credentials, revoked separately.
#[allow(
    clippy::too_many_lines,
    reason = "one linear flow: lockout, verification, one transaction, response"
)]
pub async fn change_password(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    jar: PrivateCookieJar,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<(PrivateCookieJar, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let fail = |status: StatusCode, msg: &str| (status, Json(serde_json::json!({ "error": msg })));
    let (claims, current) = session_of(&ctx)
        .map_err(|s| fail(s, "Sign in to the dashboard to change your password."))?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let internal = |_| fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.");

    // While single sign-on is required, a password is a way in only for
    // emergency administrators. Changing it here would also mint a fresh
    // password session that outlives the SSO session it replaces (M2
    // review F1), so it is refused for everyone else.
    let policy = crate::identity::policy::current(&state.db)
        .await
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error."))?;
    if policy.required() {
        let emergency: bool =
            sqlx::query_scalar("SELECT emergency_access FROM users WHERE id = $1")
                .bind(claims.user_id)
                .fetch_optional(&state.db)
                .await
                .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error."))?
                .unwrap_or(false);
        if !emergency {
            return Err((
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "This workspace requires single sign-on, so passwords are not used. Manage your sign-in at your identity provider.",
                    "code": "sso_required",
                })),
            ));
        }
    }

    let len = req.new_password.chars().count();
    if !(PASSWORD_MIN..=PASSWORD_MAX).contains(&len) {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The new password must be 8 to 1024 characters long.",
        ));
    }
    if req.current_password.chars().count() > PASSWORD_MAX {
        return Err(fail(
            StatusCode::UNAUTHORIZED,
            "Your current password is incorrect.",
        ));
    }

    let key = crate::rate_limit::rate_key(ip).to_string();
    if let Some(retry) = super::session::check_lockout(&state, &claims.email, &key)
        .await
        .map_err(internal)?
    {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "error": "Too many failed attempts. Try again later.",
                "retry_after_seconds": retry
            })),
        ));
    }
    if !super::session::reserve_attempt(&state, &claims.email, &key)
        .await
        .map_err(internal)?
    {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "Too many failed attempts. Try again later." })),
        ));
    }

    let stored: Option<String> = sqlx::query("SELECT password_hash FROM users WHERE id = $1")
        .bind(claims.user_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to read password hash");
            fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
        })?
        .and_then(|r| r.get::<Option<String>, _>("password_hash"));
    let hash = stored.as_deref().unwrap_or(super::session::DUMMY_HASH);
    let verified = super::session::verify_password(&req.current_password, hash).await;
    if !verified || stored.is_none() {
        super::session::prune_attempts(&state).await;
        warn!(
            user_id = claims.user_id,
            "Password change refused: wrong current password"
        );
        audit::record_attempt(
            &state.db,
            audit::Event {
                action: Action::PasswordChange,
                outcome: Outcome::Failure,
                actor: &user_actor(&claims, current),
                client: &client,
                target_type: Some("user"),
                target_id: Some(claims.user_id.to_string()),
                details: Some(serde_json::json!({ "reason": "invalid_current_password" })),
            },
        )
        .await;
        return Err(fail(
            StatusCode::UNAUTHORIZED,
            "Your current password is incorrect.",
        ));
    }
    super::session::clear_attempts(&state, &claims.email, &key).await;

    let new_hash = super::session::hash_password(&req.new_password)
        .await
        .map_err(|s| fail(s, "Internal error."))?;

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
    })?;
    let updated = sqlx::query(
        "UPDATE users SET password_hash = $2, password_changed_at = NOW() \
         WHERE id = $1 AND disabled_at IS NULL",
    )
    .bind(claims.user_id)
    .bind(&new_hash)
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to store new password");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
    })?;
    if updated.rows_affected() == 0 {
        return Err(fail(StatusCode::UNAUTHORIZED, "Your session has ended."));
    }
    let ended = sessions::revoke_all(&mut tx, claims.user_id, RevokeReason::PasswordChange)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to end sessions after password change");
            fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
        })?;
    let session = sessions::create(
        &mut tx,
        &state.sessions,
        claims.user_id,
        AuthMethod::Password,
        &client,
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to rotate session after password change");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
    })?;
    let others = ended.saturating_sub(1);
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::PasswordChange,
            outcome: Outcome::Success,
            actor: &user_actor(&claims, current),
            client: &client,
            target_type: Some("user"),
            target_id: Some(claims.user_id.to_string()),
            details: Some(serde_json::json!({
                "other_sessions_ended": others,
                "new_session_id": session.id,
            })),
        },
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to audit password change");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
    })?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit password change");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
    })?;
    info!(
        user_id = claims.user_id,
        other_sessions_ended = others,
        "Password changed; other sessions ended and this session rotated"
    );
    signal_recheck(&state, claims.user_id).await;
    Ok((
        state
            .sessions
            .clear(jar)
            .add(state.sessions.cookie(session.token)),
        Json(serde_json::json!({ "other_sessions_ended": others })),
    ))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/account/sessions", get(list_sessions))
        .route("/account/sessions/{id}", delete(revoke_session))
        .route("/account/sessions/revoke-all", post(revoke_all_sessions))
        .route("/account/password", post(change_password))
        .route(
            "/account/identities",
            get(crate::identity::account::list_identities),
        )
        .route(
            "/account/identities/link",
            post(crate::identity::account::start_link),
        )
        .route(
            "/account/identities/{id}",
            delete(crate::identity::account::unlink),
        )
        .route(
            "/account/reauthenticate",
            post(crate::identity::policy::reauthenticate_password),
        )
        .route(
            "/account/reauthenticate/sso",
            post(crate::identity::policy::reauthenticate_sso),
        )
}
