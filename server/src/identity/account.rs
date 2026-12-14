//! Linked identities in My account (dashboard session only, like the rest of
//! `/api/account`).
//!
//! - `GET    /api/account/identities`        the caller's linked identities
//! - `POST   /api/account/identities/link`   start linking: `{ provider, password? }`
//!   → `{ authorize_url }`. Needs a password sign-in or a re-authentication
//!   within the last five minutes, or the account password (checked under
//!   the sign-in lockout limits). The provider is asked to authenticate
//!   again (`prompt=login`).
//! - `DELETE /api/account/identities/{id}`   unlink; ends the sessions that
//!   identity signed in

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum_extra::extract::cookie::PrivateCookieJar;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tracing::{error, info, warn};

use super::flow::{self, Intent};
use super::providers;
use crate::api::account::{session_of, signal_recheck, user_actor};
use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::AuthContext;
use crate::client_ip::ClientIp;
use crate::sessions::{ClientInfo, RevokeReason};
use crate::state::AppState;

/// A sign-in at most this old counts as recent for linking.
pub(crate) const RECENT_SIGN_IN_SECS: i64 = 300;
const PASSWORD_MAX: usize = 1024;

type ApiError = (StatusCode, Json<serde_json::Value>);

fn fail(status: StatusCode, msg: &str) -> ApiError {
    (status, Json(serde_json::json!({ "error": msg })))
}

fn internal(what: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| {
        error!(error = %e, "{what}");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
    }
}

#[derive(Serialize)]
pub struct LinkedIdentity {
    id: i64,
    provider: String,
    provider_name: String,
    provider_enabled: bool,
    email_at_link: Option<String>,
    linked_at: String,
    last_login_at: Option<String>,
}

fn rfc3339(t: time::OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

pub async fn list_identities(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Vec<LinkedIdentity>>, StatusCode> {
    let (claims, _) = session_of(&ctx)?;
    let rows = sqlx::query(
        "SELECT i.id, p.slug, p.display_name, p.enabled, i.email_at_link, i.linked_at, \
                i.last_login_at \
         FROM user_identities i JOIN identity_providers p ON p.id = i.provider_id \
         WHERE i.user_id = $1 ORDER BY i.linked_at",
    )
    .bind(claims.user_id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list linked identities");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(
        rows.iter()
            .map(|r| LinkedIdentity {
                id: r.get("id"),
                provider: r.get("slug"),
                provider_name: r.get("display_name"),
                provider_enabled: r.get("enabled"),
                email_at_link: r.get("email_at_link"),
                linked_at: rfc3339(r.get("linked_at")),
                last_login_at: r
                    .get::<Option<time::OffsetDateTime>, _>("last_login_at")
                    .map(rfc3339),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct LinkRequest {
    provider: String,
    password: Option<String>,
}

pub async fn start_link(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    jar: PrivateCookieJar,
    Json(req): Json<LinkRequest>,
) -> Result<(PrivateCookieJar, Json<serde_json::Value>), ApiError> {
    let (claims, session_id) = session_of(&ctx)
        .map_err(|s| fail(s, "Sign in to the dashboard to link a sign-in method."))?;
    let client = ClientInfo::from_parts(Some(ip), &headers);

    // Recent authentication: a fresh password sign-in, a re-authentication
    // in this session (password, or the provider with prompt=login; M2), or
    // the password now. A recent SSO sign-in does not count: it may have
    // been silent (an existing provider session) and proves nothing about
    // who is at the keyboard (review L-4).
    let recent: bool = sqlx::query_scalar(
        "SELECT (created_at > NOW() - $2 * interval '1 second' \
                 AND auth_method IN ('password', 'setup', 'break_glass')) \
             OR COALESCE(reauthenticated_at > NOW() - $2 * interval '1 second', false) \
         FROM user_sessions WHERE id = $1",
    )
    .bind(session_id)
    .bind(RECENT_SIGN_IN_SECS)
    .fetch_optional(&state.db)
    .await
    .map_err(internal("Failed to read session age"))?
    .unwrap_or(false);
    if !recent {
        // While single sign-on is required, only an emergency administrator
        // confirms with a password; everyone else re-authenticates at their
        // provider first (POST /api/account/reauthenticate/sso).
        let sso_required = super::policy::current(&state.db)
            .await
            .map_err(internal("Failed to read the sign-in policy"))?
            .required();
        let emergency: bool =
            sqlx::query_scalar("SELECT emergency_access FROM users WHERE id = $1")
                .bind(claims.user_id)
                .fetch_optional(&state.db)
                .await
                .map_err(internal("Failed to read the account"))?
                .unwrap_or(false);
        if sso_required && !emergency {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({
                    "error": "Confirm it is you with your sign-in provider first.",
                    "code": "reauthentication_required",
                })),
            ));
        }
        let Some(password) = req.password.as_deref().filter(|p| !p.is_empty()) else {
            return Err(fail(
                StatusCode::UNAUTHORIZED,
                "Enter your password to confirm it is you.",
            ));
        };
        verify_current_password(
            &state,
            &claims,
            session_id,
            &client,
            ip,
            password,
            Action::SsoLink,
        )
        .await?;
    }

    let provider = providers::by_slug(&state.db, &req.provider)
        .await
        .map_err(internal("Provider lookup failed"))?
        .filter(|p| p.enabled)
        .ok_or_else(|| {
            fail(
                StatusCode::NOT_FOUND,
                "That sign-in method is not available.",
            )
        })?;
    if !provider.has_client_secret() || state.identity.cfg.public_url.is_none() {
        return Err(fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "That sign-in method is not set up completely. Ask a workspace administrator.",
        ));
    }
    let already: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_identities WHERE user_id = $1 AND provider_id = $2)",
    )
    .bind(claims.user_id)
    .bind(provider.id)
    .fetch_one(&state.db)
    .await
    .map_err(internal("Failed to check linked identities"))?;
    if already {
        return Err(fail(
            StatusCode::CONFLICT,
            "Your account is already linked to this sign-in method. Unlink it first to link another identity.",
        ));
    }
    let meta = state.identity.metadata(&provider).await.map_err(|e| {
        warn!(provider = %provider.slug, reason = e.code(), "Link start: provider unavailable");
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "The identity provider cannot be reached right now. Try again later.",
        )
    })?;
    let (jar, url) = flow::begin(
        &state,
        jar,
        &provider,
        &meta,
        flow::Begin::for_session(Intent::Link, "/account", claims.user_id, session_id),
    )
    .map_err(|f| {
        warn!(reason = f.reason, "Link start failed");
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "Linking is not available right now.",
        )
    })?;
    Ok((jar, Json(serde_json::json!({ "authorize_url": url }))))
}

/// The account password, under the same lockout counters as sign-in.
pub(crate) async fn verify_current_password(
    state: &AppState,
    claims: &crate::auth::SessionClaims,
    session_id: i64,
    client: &ClientInfo,
    ip: std::net::IpAddr,
    password: &str,
    action: Action,
) -> Result<(), ApiError> {
    use crate::api::session as s;
    let key = crate::rate_limit::rate_key(ip).to_string();
    let locked = s::check_lockout(state, &claims.email, &key)
        .await
        .map_err(|st| fail(st, "Internal error."))?;
    if locked.is_some()
        || !s::reserve_attempt(state, &claims.email, &key)
            .await
            .map_err(|st| fail(st, "Internal error."))?
    {
        return Err(fail(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed attempts. Try again later.",
        ));
    }
    let stored: Option<String> =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
            .bind(claims.user_id)
            .fetch_optional(&state.db)
            .await
            .map_err(internal("Failed to read password hash"))?
            .flatten();
    let ok = password.chars().count() <= PASSWORD_MAX
        && s::verify_password(password, stored.as_deref().unwrap_or(s::DUMMY_HASH)).await
        && stored.is_some();
    if !ok {
        s::prune_attempts(state).await;
        audit::record_attempt(
            &state.db,
            audit::Event {
                action,
                outcome: Outcome::Failure,
                actor: &user_actor(claims, session_id),
                client,
                target_type: Some("user"),
                target_id: Some(claims.user_id.to_string()),
                details: Some(serde_json::json!({ "reason": "invalid_current_password" })),
            },
        )
        .await;
        return Err(fail(
            StatusCode::UNAUTHORIZED,
            "Your password is incorrect.",
        ));
    }
    s::clear_attempts(state, &claims.email, &key).await;
    Ok(())
}

pub async fn unlink(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    jar: PrivateCookieJar,
    Path(id): Path<i64>,
) -> Result<(PrivateCookieJar, StatusCode), ApiError> {
    let (claims, current) = session_of(&ctx)
        .map_err(|s| fail(s, "Sign in to the dashboard to unlink a sign-in method."))?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    // Policy first (lock order: policy row, then account), so a concurrent
    // change of enforcement or emergency access is seen.
    let sso_required = super::policy::lock_shared(&mut tx)
        .await
        .map_err(internal("Failed to read the sign-in policy"))?
        .required();
    // Lock the account: a concurrent link or unlink waits.
    let account: Option<(bool, bool)> = sqlx::query_as(
        "SELECT password_hash IS NOT NULL, emergency_access FROM users WHERE id = $1 FOR UPDATE",
    )
    .bind(claims.user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to lock account"))?;
    // While single sign-on is required, a password is a way in only for an
    // emergency administrator.
    let has_password = account.map(|(pw, emergency)| pw && (!sso_required || emergency));
    // The account keeps a way to sign in: its password, or another identity
    // at an enabled provider (an identity at a disabled provider is not one;
    // unlinking it removes nothing usable).
    let row: Option<(i64, String, bool, i64)> = sqlx::query_as(
        "SELECT i.provider_id, p.slug, p.enabled, \
                (SELECT count(*) FROM user_identities o JOIN identity_providers op \
                   ON op.id = o.provider_id \
                  WHERE o.user_id = i.user_id AND o.id <> i.id AND op.enabled) \
         FROM user_identities i JOIN identity_providers p ON p.id = i.provider_id \
         WHERE i.id = $1 AND i.user_id = $2",
    )
    .bind(id)
    .bind(claims.user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to read identity"))?;
    let Some((provider_id, slug, enabled, other_usable)) = row else {
        return Err(fail(StatusCode::NOT_FOUND, "Not found."));
    };
    if has_password != Some(true) && enabled && other_usable == 0 {
        return Err(fail(
            StatusCode::CONFLICT,
            if sso_required {
                "This is your only way to sign in: this workspace requires single sign-on. Link another sign-in method first."
            } else {
                "This is your only way to sign in. Set a password or link another sign-in method first."
            },
        ));
    }
    sqlx::query("DELETE FROM user_identities WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(claims.user_id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to unlink identity"))?;
    // Group memberships that identity gave end with it (M4).
    super::groups::drop_user_memberships(&mut tx, claims.user_id, Some(provider_id))
        .await
        .map_err(internal("Failed to remove external group memberships"))?;
    let ended = sqlx::query_scalar::<_, i64>(
        "WITH ended AS (UPDATE user_sessions SET revoked_at = NOW(), revoked_reason = $3 \
           WHERE user_id = $1 AND provider_id = $2 AND revoked_at IS NULL RETURNING id) \
         SELECT count(*) FROM ended",
    )
    .bind(claims.user_id)
    .bind(provider_id)
    .bind(RevokeReason::IdentityUnlinked.as_str())
    .fetch_one(&mut *tx)
    .await
    .map_err(internal("Failed to end sessions of the unlinked identity"))?;
    let current_ended: bool =
        sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM user_sessions WHERE id = $1")
            .bind(current)
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal("Failed to read session"))?
            .unwrap_or(false);
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::SsoUnlink,
            outcome: Outcome::Success,
            actor: &user_actor(&claims, current),
            client: &client,
            target_type: Some("identity_provider"),
            target_id: Some(provider_id.to_string()),
            details: Some(serde_json::json!({ "provider": slug, "sessions_revoked": ended })),
        },
    )
    .await
    .map_err(internal("Failed to audit unlink"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit unlink"))?;
    info!(user_id = claims.user_id, provider = %slug, sessions_revoked = ended, "Identity unlinked");
    if ended > 0 {
        signal_recheck(&state, claims.user_id).await;
    }
    let jar = if current_ended {
        state.sessions.clear(jar)
    } else {
        jar
    };
    Ok((jar, StatusCode::NO_CONTENT))
}

/// When an account becomes a workspace administrator or gets emergency
/// access (M4): unlinks its identities that were linked by redeeming an
/// ordinary invite (`via_invite`, one administrator's word), ends their
/// sessions and removes that provider's group memberships. Otherwise one
/// administrator could link their own identity to someone's account through
/// an invite and wait for a promotion. The person links again from My
/// account (or through an approved recovery). Returns how many identities
/// went. In the caller's transaction, after the account row is locked.
pub(crate) async fn unlink_invite_identities(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
) -> Result<u64, sqlx::Error> {
    let providers: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM user_identities WHERE user_id = $1 AND via_invite RETURNING provider_id",
    )
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    for provider in &providers {
        sqlx::query(
            "UPDATE user_sessions SET revoked_at = NOW(), revoked_reason = $3 \
             WHERE user_id = $1 AND provider_id = $2 AND revoked_at IS NULL",
        )
        .bind(user_id)
        .bind(provider)
        .bind(crate::sessions::RevokeReason::IdentityUnlinked.as_str())
        .execute(&mut *conn)
        .await?;
        super::groups::drop_user_memberships(conn, user_id, Some(*provider)).await?;
    }
    Ok(u64::try_from(providers.len()).unwrap_or(u64::MAX))
}
