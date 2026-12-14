//! Server-side dashboard sessions (v0.3.0 M1a, finding S-01).
//!
//! The browser holds an opaque 256-bit random id (inside the encrypted
//! `PrivateCookieJar` envelope, for defense in depth); PostgreSQL holds only
//! its SHA-256 in `user_sessions`. Every dashboard request resolves the
//! session with **one** indexed query that also checks revocation, absolute
//! and idle expiry, a disabled account and the account's
//! `sessions_valid_after`. That query replaces the account lookup the
//! v0.2.1 cookie needed, so the statement count per request is unchanged, and
//! a revocation is effective on every instance at its next request. There is
//! no in-memory session cache on purpose: it would trade that guarantee for
//! one indexed lookup.
//!
//! Legacy `lg_session` cookies (v0.2.x) are accepted until seven days after
//! migration 032 first ran (decision D-01). Each one maps to exactly one row,
//! keyed by the SHA-256 of its decrypted contents, created on first use with
//! the cookie's own expiry and its original issue time; revoking that row
//! refuses the cookie, and a revoked or expired row is never re-created.
//! The browser keeps sending the legacy cookie (it is not re-issued as a new
//! one); the row decides, and the cookie is replaced at the next sign-in.
//!
//! Cookie names: `__Host-cg_session` when cookies are `Secure` (the default),
//! which a sibling subdomain cannot set (S-18); `cg_session` when
//! `COOKIE_SECURE=false` (plain-HTTP LAN deployments), because browsers refuse
//! `__Host-` cookies without `Secure`.

use axum::http::{HeaderMap, StatusCode};
use axum_extra::extract::cookie::{Cookie, PrivateCookieJar, SameSite};
use rand::RngExt as _;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Row};
use std::net::IpAddr;
use std::time::Duration;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::auth::SessionClaims;

/// Cookie name of v0.2.x sessions (encrypted JSON, no server-side state).
pub(crate) const LEGACY_COOKIE: &str = "lg_session";
const SECURE_COOKIE: &str = "__Host-cg_session";
const PLAIN_COOKIE: &str = "cg_session";
/// How long a v0.2.x cookie lived, and so how long after migration 032 one
/// can still be valid.
const LEGACY_LIFETIME_SECS: i64 = 7 * 24 * 60 * 60;
/// `last_seen_at` (and a sliding idle limit) is written at most this often
/// per session.
const TOUCH_INTERVAL_SECS: i64 = 60;
/// Stored `User-Agent` prefix, in bytes.
const USER_AGENT_MAX: usize = 256;

/// How a session was established (`user_sessions.auth_method`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthMethod {
    Password,
    Setup,
    /// OpenID Connect sign-in through `identity_providers.id` (M1b). Its
    /// absolute lifetime is `SSO_SESSION_MAX_AGE_MINUTES` (decision D-05).
    Oidc {
        provider_id: i64,
    },
    /// A password sign-in allowed only by the operator's recovery override
    /// (`CHECKGATE_SSO_RECOVERY`) while single sign-on is required. Lasts at
    /// most one hour, so removing the override ends such access soon.
    BreakGlass,
}

/// Absolute lifetime of a [`AuthMethod::BreakGlass`] session.
const BREAK_GLASS_MAX_SECS: i64 = 3600;

impl AuthMethod {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AuthMethod::Password => "password",
            AuthMethod::Setup => "setup",
            AuthMethod::Oidc { .. } => "oidc",
            AuthMethod::BreakGlass => "break_glass",
        }
    }

    fn provider_id(self) -> Option<i64> {
        match self {
            AuthMethod::Oidc { provider_id } => Some(provider_id),
            AuthMethod::Password | AuthMethod::Setup | AuthMethod::BreakGlass => None,
        }
    }
}

/// Why a session was revoked (`user_sessions.revoked_reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RevokeReason {
    Logout,
    /// The user ended this session from My account.
    User,
    SignOutEverywhere,
    PasswordChange,
    /// An administrator ended it.
    Admin,
    Disabled,
    /// Replaced by a new session at sign-in.
    Replaced,
    /// The SSO identity it was signed in with was unlinked.
    IdentityUnlinked,
    /// Its identity provider was disabled or deleted.
    ProviderRemoved,
    /// Single sign-on became required and this was not an SSO session.
    SsoEnforced,
}

impl RevokeReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            RevokeReason::Logout => "logout",
            RevokeReason::User => "user",
            RevokeReason::SignOutEverywhere => "sign_out_everywhere",
            RevokeReason::PasswordChange => "password_change",
            RevokeReason::Admin => "admin",
            RevokeReason::Disabled => "disabled",
            RevokeReason::Replaced => "replaced",
            RevokeReason::IdentityUnlinked => "identity_unlinked",
            RevokeReason::ProviderRemoved => "provider_removed",
            RevokeReason::SsoEnforced => "sso_enforced",
        }
    }
}

/// Session settings, validated at startup.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// Absolute lifetime (`SESSION_MAX_AGE_HOURS`, default 168 = 7 days).
    pub max_age: Duration,
    /// Absolute lifetime of single sign-on sessions
    /// (`SSO_SESSION_MAX_AGE_MINUTES`, default 480 = 8 hours; decision D-05).
    /// Identity providers do not tell Checkgate when they disable someone, so
    /// this bounds how long such a person keeps an open dashboard session.
    pub sso_max_age: Duration,
    /// Optional idle limit (`SESSION_IDLE_TIMEOUT_MINUTES`; unset or 0 = off,
    /// the v0.2.1 behaviour).
    pub idle_timeout: Option<Duration>,
    /// `COOKIE_SECURE` (default true).
    pub cookie_secure: bool,
    /// Legacy cookies are accepted while `now < legacy_until`
    /// (`settings.sessions_v2_since` + 7 days). `None`: refused.
    pub legacy_until: Option<OffsetDateTime>,
}

impl SessionConfig {
    /// Reads the environment. `legacy_until` is filled by [`Self::load_legacy_cutoff`].
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|n| std::env::var(n).ok())
    }

    pub(crate) fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let hours = match lookup("SESSION_MAX_AGE_HOURS") {
            None => 168,
            Some(v) => match v.trim().parse::<u64>() {
                Ok(n) if (1..=720).contains(&n) => n,
                _ => {
                    return Err(format!(
                        "SESSION_MAX_AGE_HOURS must be an integer from 1 to 720, got {v:?}"
                    ));
                }
            },
        };
        let idle = match lookup("SESSION_IDLE_TIMEOUT_MINUTES") {
            None => None,
            Some(v) => match v.trim().parse::<u64>() {
                Ok(0) => None,
                Ok(n) if (5..=43_200).contains(&n) => Some(n),
                _ => {
                    return Err(format!(
                        "SESSION_IDLE_TIMEOUT_MINUTES must be 0 (off) or an integer from 5 to 43200, got {v:?}"
                    ));
                }
            },
        };
        let sso_minutes = match lookup("SSO_SESSION_MAX_AGE_MINUTES") {
            None => 480,
            Some(v) => match v.trim().parse::<u64>() {
                Ok(n) if (15..=10_080).contains(&n) => n,
                _ => {
                    return Err(format!(
                        "SSO_SESSION_MAX_AGE_MINUTES must be an integer from 15 to 10080, got {v:?}"
                    ));
                }
            },
        };
        let cookie_secure = lookup("COOKIE_SECURE")
            .is_none_or(|v| !v.eq_ignore_ascii_case("false") && v.trim() != "0");
        Ok(Self {
            max_age: Duration::from_secs(hours.saturating_mul(3600)),
            sso_max_age: Duration::from_secs(sso_minutes.saturating_mul(60)),
            idle_timeout: idle.map(|m| Duration::from_secs(m.saturating_mul(60))),
            cookie_secure,
            legacy_until: None,
        })
    }

    /// Reads `settings.sessions_v2_since` (written once by migration 032).
    pub async fn load_legacy_cutoff(&mut self, db: &PgPool) -> Result<(), sqlx::Error> {
        let since: Option<OffsetDateTime> = sqlx::query_scalar(
            "SELECT value::timestamptz FROM settings WHERE key = 'sessions_v2_since'",
        )
        .fetch_optional(db)
        .await?;
        self.legacy_until =
            since.and_then(|s| s.checked_add(time::Duration::seconds(LEGACY_LIFETIME_SECS)));
        Ok(())
    }

    /// The session cookie's name for this deployment.
    pub(crate) fn cookie_name(&self) -> &'static str {
        if self.cookie_secure {
            SECURE_COOKIE
        } else {
            PLAIN_COOKIE
        }
    }

    fn max_age_secs(&self) -> i64 {
        i64::try_from(self.max_age.as_secs()).unwrap_or(i64::MAX)
    }

    /// Absolute lifetime of a new session of this kind, in seconds.
    fn lifetime_secs(&self, method: AuthMethod) -> i64 {
        match method {
            AuthMethod::Oidc { .. } => {
                i64::try_from(self.sso_max_age.as_secs()).unwrap_or(i64::MAX)
            }
            AuthMethod::Password | AuthMethod::Setup => self.max_age_secs(),
            AuthMethod::BreakGlass => self
                .max_age_secs()
                .min(i64::try_from(self.sso_max_age.as_secs()).unwrap_or(i64::MAX))
                .min(BREAK_GLASS_MAX_SECS),
        }
    }

    fn idle_secs(&self) -> Option<i64> {
        self.idle_timeout
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    }

    /// The `Set-Cookie` carrying a new session id.
    pub(crate) fn cookie(&self, token: String) -> Cookie<'static> {
        self.cookie_for(AuthMethod::Password, token)
    }

    /// The `Set-Cookie` for a new session of kind `method` (its `Max-Age`
    /// matches the session's lifetime).
    pub(crate) fn cookie_for(&self, method: AuthMethod, token: String) -> Cookie<'static> {
        Cookie::build((self.cookie_name(), token))
            .http_only(true)
            .same_site(SameSite::Strict)
            .secure(self.cookie_secure)
            .path("/")
            .max_age(time::Duration::seconds(self.lifetime_secs(method)))
            .build()
    }

    /// The `Set-Cookie` for a session that ends at `expires_at` (a rotated
    /// session keeps its predecessor's expiry).
    pub(crate) fn cookie_until(
        &self,
        token: String,
        expires_at: OffsetDateTime,
    ) -> Cookie<'static> {
        let left = time::Duration::seconds(
            expires_at
                .unix_timestamp()
                .saturating_sub(OffsetDateTime::now_utc().unix_timestamp())
                .max(0),
        );
        Cookie::build((self.cookie_name(), token))
            .http_only(true)
            .same_site(SameSite::Strict)
            .secure(self.cookie_secure)
            .path("/")
            .max_age(left)
            .build()
    }

    /// Removes both the session cookie and a legacy one from the browser.
    /// The removal cookies keep `Secure` and `Path=/`: a browser ignores a
    /// `__Host-` removal without them.
    pub(crate) fn clear(&self, jar: PrivateCookieJar) -> PrivateCookieJar {
        jar.remove(
            Cookie::build((self.cookie_name(), ""))
                .path("/")
                .secure(self.cookie_secure)
                .http_only(true),
        )
        .remove(Cookie::build((LEGACY_COOKIE, "")).path("/"))
    }
}

/// Where a request came from, for session rows and audit events.
#[derive(Clone, Debug)]
pub(crate) struct ClientInfo {
    pub ip: Option<IpAddr>,
    pub user_agent: Option<String>,
}

impl ClientInfo {
    pub(crate) fn from_parts(ip: Option<IpAddr>, headers: &HeaderMap) -> Self {
        let user_agent = headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(|ua| truncate(ua, USER_AGENT_MAX));
        Self { ip, user_agent }
    }

    pub(crate) fn ip_text(&self) -> Option<String> {
        self.ip.map(|ip| ip.to_string())
    }
}

/// A handler argument: the resolved client address (`ClientIp`, through
/// `TRUSTED_PROXIES`) and the user agent, for audit events.
impl<S> axum::extract::FromRequestParts<S> for ClientInfo
where
    S: Send + Sync,
{
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let crate::client_ip::ClientIp(ip) =
            crate::client_ip::ClientIp::from_request_parts(parts, state).await?;
        Ok(Self::from_parts(Some(ip), &parts.headers))
    }
}

/// `s` cut to at most `max` bytes, on a character boundary.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    s.get(..end).unwrap_or_default().to_string()
}

/// A new random session id (256 bits from the thread-local CSPRNG, which is
/// seeded from the operating system) and its hash.
fn new_token() -> (String, Vec<u8>) {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let hash = token_hash(&token);
    (token, hash)
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// The row key of a legacy cookie: domain-separated from v2 ids.
fn legacy_hash(payload: &str) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(b"checkgate legacy session\0");
    h.update(payload.as_bytes());
    h.finalize().to_vec()
}

/// The fields of a v0.2.x cookie this release reads. The account's name,
/// address and role are always re-read from the database.
#[derive(Deserialize)]
struct LegacyPayload {
    user_id: i64,
    expires_at: i64,
}

const LOOKUP_SQL: &str = "SELECT s.id, s.last_seen_at, s.expires_at, s.auth_method, \
            u.id AS user_id, u.email, u.name, u.role \
     FROM user_sessions s JOIN users u ON u.id = s.user_id \
     WHERE s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > NOW() \
       AND (s.idle_expires_at IS NULL OR s.idle_expires_at > NOW()) \
       AND u.disabled_at IS NULL \
       AND (u.sessions_valid_after IS NULL OR s.created_at >= u.sessions_valid_after)";

/// The session behind the request's cookie, if it is valid. `Err` only when
/// the database cannot be asked (503: never treat "unknown" as signed in).
pub(crate) async fn resolve(
    db: &PgPool,
    cfg: &SessionConfig,
    jar: &PrivateCookieJar,
) -> Result<Option<SessionClaims>, StatusCode> {
    if let Some(cookie) = jar.get(cfg.cookie_name())
        && let Some(claims) = lookup(db, cfg, &token_hash(cookie.value())).await?
    {
        return Ok(Some(claims));
    }
    let Some(legacy) = jar.get(LEGACY_COOKIE) else {
        return Ok(None);
    };
    resolve_legacy(db, cfg, legacy.value()).await
}

/// The hash a request's session cookie names, v2 or legacy, without checking
/// that the session is valid (logout of an already-invalid session).
pub(crate) fn presented_hash(cfg: &SessionConfig, jar: &PrivateCookieJar) -> Option<Vec<u8>> {
    jar.get(cfg.cookie_name())
        .map(|c| token_hash(c.value()))
        .or_else(|| jar.get(LEGACY_COOKIE).map(|c| legacy_hash(c.value())))
}

async fn lookup(
    db: &PgPool,
    cfg: &SessionConfig,
    hash: &[u8],
) -> Result<Option<SessionClaims>, StatusCode> {
    let row = sqlx::query(LOOKUP_SQL)
        .bind(hash)
        .fetch_optional(db)
        .await
        .map_err(|e| {
            warn!(error = %e, "Session lookup failed");
            StatusCode::SERVICE_UNAVAILABLE
        })?;
    let Some(row) = row else {
        return Ok(None);
    };
    let session_id: i64 = row.get("id");
    let last_seen: OffsetDateTime = row.get("last_seen_at");
    let expires_at: OffsetDateTime = row.get("expires_at");
    let stale = OffsetDateTime::now_utc()
        .checked_sub(time::Duration::seconds(TOUCH_INTERVAL_SECS))
        .is_none_or(|limit| last_seen < limit);
    if stale {
        touch(db, cfg, session_id).await;
    }
    Ok(Some(SessionClaims {
        user_id: row.get("user_id"),
        expires_at: expires_at.unix_timestamp(),
        email: row.get("email"),
        name: row.get("name"),
        role: row.get("role"),
        session_id: Some(session_id),
        principal: crate::auth::Principal::User,
    }))
}

/// Records activity at most once per [`TOUCH_INTERVAL_SECS`], and slides the
/// idle limit (never past the absolute expiry). Best effort: a failure costs
/// only that timestamp, never the request.
async fn touch(db: &PgPool, cfg: &SessionConfig, session_id: i64) {
    let result = sqlx::query(
        "UPDATE user_sessions SET last_seen_at = NOW(), \
             idle_expires_at = CASE WHEN $2::bigint IS NULL THEN NULL \
                                    ELSE LEAST(expires_at, NOW() + $2 * interval '1 second') END \
         WHERE id = $1 AND revoked_at IS NULL \
           AND last_seen_at < NOW() - $3 * interval '1 second'",
    )
    .bind(session_id)
    .bind(cfg.idle_secs())
    .bind(TOUCH_INTERVAL_SECS)
    .execute(db)
    .await;
    if let Err(e) = result {
        debug!(error = %e, session_id, "Could not record session activity");
    }
}

async fn resolve_legacy(
    db: &PgPool,
    cfg: &SessionConfig,
    payload: &str,
) -> Result<Option<SessionClaims>, StatusCode> {
    let now = OffsetDateTime::now_utc();
    if cfg.legacy_until.is_none_or(|until| now >= until) {
        return Ok(None);
    }
    let Ok(legacy) = serde_json::from_str::<LegacyPayload>(payload) else {
        return Ok(None);
    };
    let now_secs = now.unix_timestamp();
    // Expired, or claiming more than a v0.2.x cookie ever lived: refused.
    if legacy.expires_at <= now_secs
        || legacy.expires_at > now_secs.saturating_add(LEGACY_LIFETIME_SECS)
    {
        return Ok(None);
    }
    let hash = legacy_hash(payload);
    if let Some(claims) = lookup(db, cfg, &hash).await? {
        return Ok(Some(claims));
    }
    // First use (on any instance): one row per cookie. A row that exists
    // already (revoked, idle or concurrently created) is left untouched, and
    // the lookup below decides. While single sign-on is required, a legacy
    // (password) cookie of an account without emergency access is never
    // converted (M2): enforcement revoked the rows that existed, and this
    // keeps cookies not converted yet from becoming sessions.
    let issued = legacy.expires_at.saturating_sub(LEGACY_LIFETIME_SECS);
    let unavailable = |e: sqlx::Error| {
        warn!(error = %e, "Legacy session conversion failed");
        StatusCode::SERVICE_UNAVAILABLE
    };
    // Under the policy row's share lock, like a password sign-in: turning
    // single sign-on on waits for this conversion and then revokes it, or
    // commits first and is seen here (M2 review F6).
    let mut tx = db.begin().await.map_err(unavailable)?;
    sqlx::query("SELECT 1 FROM sso_policy FOR SHARE")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO user_sessions \
             (token_hash, user_id, auth_method, created_at, last_seen_at, expires_at, idle_expires_at) \
         SELECT $1, u.id, 'legacy', to_timestamp($3), NOW(), to_timestamp($4), \
                CASE WHEN $5::bigint IS NULL THEN NULL \
                     ELSE LEAST(to_timestamp($4), NOW() + $5 * interval '1 second') END \
           FROM users u WHERE u.id = $2 AND u.disabled_at IS NULL \
             AND (u.emergency_access \
                  OR NOT EXISTS (SELECT 1 FROM sso_policy WHERE mode = 'required')) \
         ON CONFLICT (token_hash) DO NOTHING",
    )
    .bind(&hash)
    .bind(legacy.user_id)
    .bind(issued)
    .bind(legacy.expires_at)
    .bind(cfg.idle_secs())
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    lookup(db, cfg, &hash).await
}

/// A session just created: its row id and the id for the cookie.
pub(crate) struct NewSession {
    pub id: i64,
    pub token: String,
}

/// Creates a session for `user_id`. Runs on the caller's connection, so it
/// commits with the sign-in or rotation that caused it (and its audit row).
pub(crate) async fn create(
    conn: &mut PgConnection,
    cfg: &SessionConfig,
    user_id: i64,
    method: AuthMethod,
    client: &ClientInfo,
) -> Result<NewSession, sqlx::Error> {
    let (token, hash) = new_token();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO user_sessions \
             (token_hash, user_id, auth_method, expires_at, idle_expires_at, client_ip, user_agent, \
              provider_id) \
         VALUES ($1, $2, $3, NOW() + $4 * interval '1 second', \
                 CASE WHEN $5::bigint IS NULL THEN NULL \
                      ELSE LEAST(NOW() + $4 * interval '1 second', NOW() + $5 * interval '1 second') END, \
                 $6::inet, $7, $8) \
         RETURNING id",
    )
    .bind(&hash)
    .bind(user_id)
    .bind(method.as_str())
    .bind(cfg.lifetime_secs(method))
    .bind(cfg.idle_secs())
    .bind(client.ip_text())
    .bind(client.user_agent.as_deref())
    .bind(method.provider_id())
    .fetch_one(&mut *conn)
    .await?;
    Ok(NewSession { id, token })
}

/// Replaces the live session `old_id` of `user_id` with a new id of the same
/// kind, provider, start time and expiry (rotation after a privilege change
/// such as linking an identity: only the id changes, so it never looks like
/// a fresh sign-in). `None` when that session is no longer live.
pub(crate) async fn rotate(
    conn: &mut PgConnection,
    user_id: i64,
    old_id: i64,
    client: &ClientInfo,
) -> Result<Option<(NewSession, OffsetDateTime)>, sqlx::Error> {
    let (token, hash) = new_token();
    let row: Option<(i64, OffsetDateTime)> = sqlx::query_as(
        "WITH old AS ( \
             UPDATE user_sessions SET revoked_at = NOW(), revoked_reason = 'replaced' \
              WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL AND expires_at > NOW() \
              RETURNING auth_method, provider_id, created_at, expires_at, idle_expires_at, \
                        reauthenticated_at) \
         INSERT INTO user_sessions \
             (token_hash, user_id, auth_method, created_at, expires_at, idle_expires_at, \
              client_ip, user_agent, provider_id, reauthenticated_at) \
         SELECT $3, $2, auth_method, created_at, expires_at, idle_expires_at, $4::inet, $5, \
                provider_id, reauthenticated_at FROM old \
         RETURNING id, expires_at",
    )
    .bind(old_id)
    .bind(user_id)
    .bind(&hash)
    .bind(client.ip_text())
    .bind(client.user_agent.as_deref())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|(id, expires_at)| (NewSession { id, token }, expires_at)))
}

/// Revokes the live session whose cookie hash is `hash`. Returns its id and
/// account.
pub(crate) async fn revoke_by_hash(
    conn: &mut PgConnection,
    hash: &[u8],
    reason: RevokeReason,
) -> Result<Option<(i64, i64)>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE user_sessions SET revoked_at = NOW(), revoked_reason = $2 \
         WHERE token_hash = $1 AND revoked_at IS NULL RETURNING id, user_id",
    )
    .bind(hash)
    .bind(reason.as_str())
    .fetch_optional(&mut *conn)
    .await
}

/// Revokes the live session `session_id` of `user_id`. False when there is
/// no such live session (wrong account, already ended).
pub(crate) async fn revoke_one(
    conn: &mut PgConnection,
    user_id: i64,
    session_id: i64,
    reason: RevokeReason,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE user_sessions SET revoked_at = NOW(), revoked_reason = $3 \
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL AND expires_at > NOW()",
    )
    .bind(session_id)
    .bind(user_id)
    .bind(reason.as_str())
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Ends every session of `user_id`: revokes the live rows and sets
/// `sessions_valid_after`, which also refuses legacy cookies not converted
/// yet and any session a concurrent sign-in commits with an earlier start.
/// A session created later in the same transaction (rotation) stays valid:
/// it has the same `created_at`, and the check is `>=`.
pub(crate) async fn revoke_all(
    conn: &mut PgConnection,
    user_id: i64,
    reason: RevokeReason,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE users SET sessions_valid_after = \
             GREATEST(COALESCE(sessions_valid_after, '-infinity'), NOW()) WHERE id = $1",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?;
    let result = sqlx::query(
        "UPDATE user_sessions SET revoked_at = NOW(), revoked_reason = $2 \
         WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(user_id)
    .bind(reason.as_str())
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected())
}

/// One live session, as listed to its owner or an administrator. Never
/// carries the id in the cookie.
#[derive(serde::Serialize)]
pub(crate) struct SessionInfo {
    pub id: i64,
    pub auth_method: String,
    pub created_at: String,
    pub last_seen_at: String,
    pub expires_at: String,
    pub idle_expires_at: Option<String>,
    pub client_ip: Option<String>,
    pub user_agent: Option<String>,
    pub current: bool,
}

fn rfc3339(dt: OffsetDateTime) -> String {
    dt.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| dt.to_string())
}

/// The live sessions of `user_id`, most recently used first. `current` marks
/// the caller's own.
pub(crate) async fn list(
    db: &PgPool,
    user_id: i64,
    current: Option<i64>,
) -> Result<Vec<SessionInfo>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, auth_method, created_at, last_seen_at, expires_at, idle_expires_at, \
                host(client_ip) AS client_ip, user_agent \
         FROM user_sessions \
         WHERE user_id = $1 AND revoked_at IS NULL AND expires_at > NOW() \
           AND (idle_expires_at IS NULL OR idle_expires_at > NOW()) \
           AND created_at >= COALESCE((SELECT sessions_valid_after FROM users WHERE id = $1), '-infinity') \
         ORDER BY last_seen_at DESC LIMIT 200",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let id: i64 = r.get("id");
            SessionInfo {
                id,
                auth_method: r.get("auth_method"),
                created_at: rfc3339(r.get("created_at")),
                last_seen_at: rfc3339(r.get("last_seen_at")),
                expires_at: rfc3339(r.get("expires_at")),
                idle_expires_at: r
                    .get::<Option<OffsetDateTime>, _>("idle_expires_at")
                    .map(rfc3339),
                client_ip: r.get("client_ip"),
                user_agent: r.get("user_agent"),
                current: current == Some(id),
            }
        })
        .collect())
}

// ── Cleanup ─────────────────────────────────────────────────────────────────

/// `pg_try_advisory_lock` key for cleanup passes ("cgsessio" in ASCII).
const CLEANUP_LOCK_KEY: i64 = 0x6367_7365_7373_696f;
const CLEANUP_PERIOD: Duration = Duration::from_secs(3600);
const CLEANUP_BATCH: i64 = 1000;
const CLEANUP_BATCH_PAUSE: Duration = Duration::from_millis(50);

/// Deletes sessions that ended more than seven days ago (kept that long to
/// correlate with audit events), hourly, in batches, one instance at a time
/// cluster-wide. A **legacy** row is deleted only once its cookie has expired
/// as well: until then the row is what refuses the cookie, and deleting a
/// revoked one would let the cookie create it afresh.
pub(crate) async fn run_cleanup(db: PgPool, cancel: CancellationToken) {
    let start = tokio::time::Instant::now()
        .checked_add(Duration::from_secs(60))
        .unwrap_or_else(tokio::time::Instant::now);
    let mut tick = tokio::time::interval_at(start, CLEANUP_PERIOD);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        match cleanup_once(&db, &cancel).await {
            Ok(None) => {}
            Ok(Some(n)) => {
                if n > 0 {
                    info!(deleted = n, "Expired sessions cleaned up");
                }
                // Same instance and hour: completed sign-in transactions
                // older than a day (a transaction lives ten minutes).
                if let Err(e) = crate::identity::cleanup_consumed(&db).await {
                    warn!(error = %e, "Cleanup of completed sign-in transactions failed");
                }
                // External group memberships expired over a week ago (M4;
                // expired ones already grant nothing).
                match crate::identity::groups::cleanup_expired(&db).await {
                    Ok(n) if n > 0 => info!(deleted = n, "Expired group memberships cleaned up"),
                    Ok(_) => {}
                    Err(e) => warn!(error = %e, "Cleanup of expired group memberships failed"),
                }
            }
            Err(e) => warn!(error = %e, "Session cleanup failed; retrying next hour"),
        }
    }
}

/// One pass. `None` when another instance holds the lock.
pub(crate) async fn cleanup_once(
    db: &PgPool,
    cancel: &CancellationToken,
) -> Result<Option<u64>, sqlx::Error> {
    let mut conn = db.acquire().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(CLEANUP_LOCK_KEY)
        .fetch_one(&mut *conn)
        .await?;
    if !locked {
        return Ok(None);
    }
    let mut deleted = 0_u64;
    let result = loop {
        let batch = sqlx::query(
            "DELETE FROM user_sessions WHERE id IN ( \
                 SELECT id FROM user_sessions \
                  WHERE expires_at < NOW() - interval '7 days' \
                     OR (auth_method <> 'legacy' \
                         AND (revoked_at < NOW() - interval '7 days' \
                              OR idle_expires_at < NOW() - interval '7 days')) \
                  LIMIT $1)",
        )
        .bind(CLEANUP_BATCH)
        .execute(&mut *conn)
        .await;
        match batch {
            Ok(r) => {
                deleted = deleted.saturating_add(r.rows_affected());
                if r.rows_affected() < u64::try_from(CLEANUP_BATCH).unwrap_or(u64::MAX)
                    || cancel.is_cancelled()
                {
                    break Ok(Some(deleted));
                }
            }
            Err(e) => break Err(e),
        }
        tokio::time::sleep(CLEANUP_BATCH_PAUSE).await;
    };
    let released = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(CLEANUP_LOCK_KEY)
        .fetch_one(&mut *conn)
        .await;
    if !matches!(released, Ok(true)) {
        warn!("Could not release the session cleanup lock; closing its connection");
        drop(conn.detach());
    }
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_validation() {
        let c = SessionConfig::from_lookup(|_| None).unwrap();
        assert_eq!(c.max_age, Duration::from_secs(7 * 24 * 3600));
        assert_eq!(c.sso_max_age, Duration::from_secs(8 * 3600));
        assert_eq!(c.idle_timeout, None);
        assert!(c.cookie_secure);
        assert_eq!(c.cookie_name(), "__Host-cg_session");
        let with = |k: &'static str, v: &'static str| {
            SessionConfig::from_lookup(move |n| (n == k).then(|| v.to_string()))
        };
        assert_eq!(
            with("COOKIE_SECURE", "false").unwrap().cookie_name(),
            "cg_session"
        );
        assert_eq!(
            with("SESSION_IDLE_TIMEOUT_MINUTES", "30")
                .unwrap()
                .idle_timeout,
            Some(Duration::from_secs(1800))
        );
        assert_eq!(
            with("SESSION_IDLE_TIMEOUT_MINUTES", "0")
                .unwrap()
                .idle_timeout,
            None
        );
        assert_eq!(
            with("SSO_SESSION_MAX_AGE_MINUTES", "15")
                .unwrap()
                .sso_max_age,
            Duration::from_secs(900)
        );
        assert_eq!(
            with("SESSION_MAX_AGE_HOURS", "8").unwrap().max_age,
            Duration::from_secs(8 * 3600)
        );
        for (k, v) in [
            ("SESSION_MAX_AGE_HOURS", "0"),
            ("SESSION_MAX_AGE_HOURS", "721"),
            ("SESSION_MAX_AGE_HOURS", "x"),
            ("SESSION_IDLE_TIMEOUT_MINUTES", "4"),
            ("SESSION_IDLE_TIMEOUT_MINUTES", "-1"),
            ("SESSION_IDLE_TIMEOUT_MINUTES", "43201"),
            ("SSO_SESSION_MAX_AGE_MINUTES", "14"),
            ("SSO_SESSION_MAX_AGE_MINUTES", "10081"),
            ("SSO_SESSION_MAX_AGE_MINUTES", "8h"),
        ] {
            assert!(with(k, v).is_err(), "{k}={v}");
        }
    }

    #[test]
    fn tokens_are_random_and_hashes_domain_separated() {
        let (a, ha) = new_token();
        let (b, _) = new_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert_eq!(ha, token_hash(&a));
        assert_ne!(legacy_hash(&a), token_hash(&a));
    }

    async fn fresh_db(name: &str) -> Option<PgPool> {
        let admin_url = std::env::var("CHECKGATE_TEST_DATABASE_URL").ok()?;
        let name = format!("cg_unit_{name}_{}", std::process::id());
        let admin = PgPool::connect(&admin_url).await.unwrap();
        sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
            .execute(&admin)
            .await
            .unwrap();
        sqlx::query(&format!("CREATE DATABASE \"{name}\""))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
        let mut url = reqwest::Url::parse(&admin_url).unwrap();
        url.set_path(&format!("/{name}"));
        let db = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(url.as_str())
            .await
            .unwrap();
        sqlx::migrate!().run(&db).await.unwrap();
        Some(db)
    }

    /// Ended sessions go after seven days, in batches, one instance at a
    /// time; a revoked legacy row stays while its cookie could still be sent.
    #[tokio::test]
    async fn cleanup_deletes_only_long_ended_sessions() {
        let Some(db) = fresh_db("session_cleanup").await else {
            return;
        };
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (name, email, role) VALUES ('u', 'u@acme.test', 'viewer') RETURNING id",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let row = |label: &'static str,
                   method: &'static str,
                   expires: &'static str,
                   revoked: Option<&'static str>,
                   idle: Option<&'static str>| {
            let db = db.clone();
            async move {
                sqlx::query(
                    "INSERT INTO user_sessions (token_hash, user_id, auth_method, expires_at, revoked_at, idle_expires_at) \
                     VALUES (sha256($1::bytea), $2, $3, NOW() + $4::interval, NOW() + $5::interval, NOW() + $6::interval)",
                )
                .bind(label.as_bytes())
                .bind(user)
                .bind(method)
                .bind(expires)
                .bind(revoked)
                .bind(idle)
                .execute(&db)
                .await
                .unwrap();
            }
        };
        row("expired-long-ago", "password", "-8 days", None, None).await;
        row("expired-yesterday", "password", "-1 day", None, None).await;
        row(
            "revoked-long-ago",
            "password",
            "+20 days",
            Some("-8 days"),
            None,
        )
        .await;
        row(
            "legacy-revoked-long-ago",
            "legacy",
            "+1 day",
            Some("-8 days"),
            None,
        )
        .await;
        row(
            "idle-long-ago",
            "password",
            "+20 days",
            None,
            Some("-8 days"),
        )
        .await;
        row("live", "password", "+1 day", None, None).await;
        // A backlog bigger than one batch.
        sqlx::query(
            "INSERT INTO user_sessions (token_hash, user_id, auth_method, expires_at) \
             SELECT sha256(('bulk' || g)::bytea), $1, 'password', NOW() - interval '30 days' \
               FROM generate_series(1, 2500) g",
        )
        .bind(user)
        .execute(&db)
        .await
        .unwrap();

        // Another instance holds the lock: nothing happens.
        let mut other = db.acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(CLEANUP_LOCK_KEY)
            .execute(&mut *other)
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        assert_eq!(cleanup_once(&db, &cancel).await.unwrap(), None);
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(CLEANUP_LOCK_KEY)
            .execute(&mut *other)
            .await
            .unwrap();
        drop(other);

        assert_eq!(cleanup_once(&db, &cancel).await.unwrap(), Some(2503));
        let remaining = |label: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM user_sessions WHERE token_hash = sha256($1::bytea))",
                )
                .bind(label.as_bytes())
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };
        for (label, kept) in [
            ("expired-long-ago", false),
            ("expired-yesterday", true),
            ("revoked-long-ago", false),
            ("legacy-revoked-long-ago", true),
            ("idle-long-ago", false),
            ("live", true),
        ] {
            assert_eq!(remaining(label).await, kept, "{label}");
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM user_sessions")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(count, 3);
        db.close().await;
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate("héllo", 2), "h");
        assert_eq!(truncate("abc", 10), "abc");
        assert_eq!(truncate("", 5), "");
    }
}
