use crate::state::AppState;
use crate::state::SdkKeyEntry;
use axum::{
    extract::{FromRequestParts, State},
    http::{Method, Request, StatusCode, request::Parts},
    middleware::Next,
    response::Response,
};
use axum_extra::extract::cookie::PrivateCookieJar;
use constant_time_eq::constant_time_eq;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::convert::Infallible;
use tracing::{debug, warn};

/// Full session claims — used by handlers that need the caller's identity/role.
///
/// `user_id` is the caller's identity: every authorization and ownership
/// decision compares it. `email` is re-read from the account on every request
/// and is a display/contact attribute only (audit snapshots, webhook and chat
/// payloads); it never decides access.
#[derive(Clone)]
pub(crate) struct SessionClaims {
    pub user_id: i64,
    pub expires_at: i64,
    pub email: String,
    pub name: String,
    pub role: String,
    /// `user_sessions.id` of the dashboard session; `None` for a token.
    pub session_id: Option<i64>,
    /// A person or a service account (M5). For a service account,
    /// `user_id` is the service account's id (never a person's: both come
    /// from one sequence), `role` is [`SERVICE_ROLE`] (never a workspace
    /// admin) and `email` a reserved display address.
    pub principal: Principal,
}

/// Who authenticated: a person (session or personal access token) or a
/// service account (service token, M5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Principal {
    User,
    Service,
}

/// `SessionClaims::role` of a service account: not a workspace role, so it
/// reads as a workspace member and never as an admin.
pub(crate) const SERVICE_ROLE: &str = "service";

impl SessionClaims {
    /// Whether the caller is a service account.
    pub(crate) fn is_service(&self) -> bool {
        self.principal == Principal::Service
    }

    /// The caller as the actor of a change, for attribution.
    pub(crate) fn actor(&self) -> Actor<'_> {
        Actor {
            user_id: self.user_id,
            email: &self.email,
        }
    }
}

/// Who performed an action. `user_id` identifies them and is stored next to
/// every record they cause; `email` is a snapshot written alongside it so
/// history stays readable after the account is deleted.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Actor<'a> {
    pub user_id: i64,
    pub email: &'a str,
}

/// Identity resolved from a validated personal access token — inserted into
/// request extensions by `require_auth` so `require_editor`/`require_admin`
/// (and, via [`AuthContext`], handler-level project-membership checks) can see
/// it without a second database round-trip.
///
/// Unlike an SDK key (limited to the SDK routes of its own environment — see
/// [`sdk_key_route_allowed`]), a PAT acts *as its owning user* — same role,
/// same project memberships — capped by `scope`.
#[derive(Clone)]
pub(crate) struct PatIdentity {
    /// `personal_access_tokens.id`; streams opened with the token re-check
    /// that it still exists (a revoked token's stream must close).
    pub id: i64,
    pub claims: SessionClaims,
    /// [`SCOPE_READ_ONLY`], [`SCOPE_PROPOSE`] or [`SCOPE_READ_WRITE`]. Any
    /// other value (a scope added by a newer release, then rolled back) is
    /// treated as read-only: only `read_write` passes the write checks, and
    /// only `propose` reaches the [`propose_route_allowed`] routes.
    pub scope: String,
    /// When the token expires; `None` for a token that never does. A token
    /// created with this one may not outlive it.
    pub expires_at: Option<time::OffsetDateTime>,
    /// A person's personal access token (`personal_access_tokens.id`) or a
    /// service account's token (`service_account_tokens.id`, M5). The two
    /// id spaces overlap: always compare the kind too.
    pub kind: Principal,
}

/// Token scope: reads only.
pub(crate) const SCOPE_READ_ONLY: &str = "read_only";
/// Token scope: reads, plus *proposing* flag changes that a different person
/// must approve. Meant for AI agents and other automation that should never
/// apply, approve or reject a change on its own. See [`propose_route_allowed`].
pub(crate) const SCOPE_PROPOSE: &str = "propose";
/// Token scope: everything the owning user may do.
pub(crate) const SCOPE_READ_WRITE: &str = "read_write";

/// Scopes `POST /api/tokens` accepts.
pub(crate) const KNOWN_SCOPES: [&str; 3] = [SCOPE_READ_ONLY, SCOPE_PROPOSE, SCOPE_READ_WRITE];

/// How capable a scope is. The scopes form a chain: every route a
/// `read_only` token may call, a `propose` token may too, and a `read_write`
/// token can do at least what a `propose` token can (change a flag —
/// directly where no approval is required — and withdraw its own request). A token may mint another only when the new one ranks no higher.
/// An unknown scope ranks with `read_only` (fail closed).
pub(crate) fn scope_rank(scope: &str) -> u8 {
    match scope {
        SCOPE_READ_WRITE => 2,
        SCOPE_PROPOSE => 1,
        _ => 0,
    }
}

/// The only write routes a `propose` token may reach — each handler then
/// narrows what it does for such a token:
///
/// - `PATCH /api/environments/{env}/flags/{key}` always queues a pending
///   change request (`202`), whether or not the environment requires approval;
/// - `DELETE /api/environments/{env}/change-requests/{id}` only withdraws the
///   token owner's own pending request (no admin override).
///
/// Anything else that writes — creating a flag, approve, reject, delete,
/// promote, archive, segments, environments, keys, users, webhooks, tokens —
/// is `403`. Creating is excluded because a new flag is served to SDKs at
/// once: even a disabled one makes code that already reads the key get
/// `false` instead of its own default, with no review.
///
/// `path` may still carry the `/api` prefix (it does in `require_auth`, not
/// inside the nested router). Segments are compared exactly, without
/// dropping empty ones, so a path this accepts has the shape of exactly one
/// route.
fn propose_route_allowed(method: &Method, path: &str) -> bool {
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    let segments: Vec<&str> = trimmed.split('/').collect();
    let rest = match segments.as_slice() {
        ["api", rest @ ..] => rest,
        rest => rest,
    };
    let param = |s: &str| !s.is_empty();
    match (method, rest) {
        (&Method::PATCH, ["environments", env, "flags", key]) => param(env) && param(key),
        (&Method::DELETE, ["environments", env, "change-requests", id]) => param(env) && param(id),
        _ => false,
    }
}

/// Extract the SDK key from a request — Bearer header takes priority over the
/// `?sdk_key=` query param fallback used by browser EventSource clients.
/// Returns `None` if neither is present.
fn extract_sdk_key<'a>(headers: &'a axum::http::HeaderMap, query: &'a str) -> Option<&'a str> {
    if let Some(bearer) = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(bearer);
    }
    query.split('&').find_map(|p| p.strip_prefix("sdk_key="))
}

/// Extract a bearer token — unlike [`extract_sdk_key`], PATs are never
/// accepted via `?sdk_key=` query param (that fallback exists only for
/// SSE/EventSource, which PATs — automation credentials that can always set
/// headers — have no need of). Keeping PATs header-only avoids the exact
/// access-log/proxy-log exposure risk already known to affect SDK keys.
fn extract_bearer(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

/// Every personal access token starts with this (`api::tokens`); SDK keys
/// that the server generates start with `sk_live_`.
pub(crate) const PAT_PREFIX: &str = "pat_";

/// Every service-account token starts with this (`api::service_accounts`,
/// M5). Distinct from [`PAT_PREFIX`] and SDK keys, recognised by secret
/// scanners, and stored in a table no release before 0.3.0 reads.
pub(crate) const SERVICE_TOKEN_PREFIX: &str = "cgs_";

/// The personal-access-token rules of single sign-on enforcement (M2,
/// decision D-10, reconciled in M5 as decision M5-2), as one SQL condition
/// over `pat` (the token), `u` (its owner) and `p` (`sso_policy`, joined only
/// while `mode = 'required'`, so NULL otherwise). True when the token passes:
///
/// - used (or created) within `pat_idle_days`;
/// - younger than `pat_max_days` (counted from `enforced_since` for tokens
///   created before it);
/// - its owner signed in through single sign-on within `sso_fresh_days`,
///   counted from the latest of that sign-in, `enforced_since` and
///   `fresh_rule_since` (so no token stops working the moment the rule
///   applies). Emergency administrators sign in with a password by design
///   and are exempt from this one.
///
/// A token that fails it is refused for good ([`EXPIRE_REFUSED_TOKENS_SQL`]):
/// relaxing the policy, turning enforcement off or signing in again never
/// makes it valid again.
macro_rules! pat_policy_ok_sql {
    () => {
        "(p.mode IS NULL OR ( \
            COALESCE(pat.last_used_at, pat.created_at) \
                > NOW() - make_interval(days => p.pat_idle_days) \
            AND GREATEST(pat.created_at, COALESCE(p.enforced_since, pat.created_at)) \
                + make_interval(days => p.pat_max_days) > NOW() \
            AND (u.emergency_access OR GREATEST( \
                    (SELECT max(i.last_login_at) FROM user_identities i WHERE i.user_id = u.id), \
                    p.enforced_since, p.fresh_rule_since) \
                + make_interval(days => p.sso_fresh_days) > NOW())))"
    };
}
pub(crate) use pat_policy_ok_sql;

/// Whether the credential a person authenticated with is still live, as one
/// SQL condition over `u` (the account's `users` row): the personal access
/// token `$token` (a bigint parameter; NULL for none) exists, has not
/// expired and passes [`pat_policy_ok_sql`]; the dashboard session
/// `$session` (NULL for none) is not revoked, has not expired (absolute or
/// idle) and is not older than `u.sessions_valid_after`. The account's own
/// state (`u.disabled_at`) is the caller's condition. Shared by every
/// re-check of a long-lived request (streams, exports), so they agree on
/// when a credential ended.
macro_rules! user_credential_live_sql {
    ($token:literal, $session:literal) => {
        concat!(
            "((",
            $token,
            "::bigint IS NULL OR EXISTS (SELECT 1 FROM personal_access_tokens pat \
               LEFT JOIN sso_policy p ON p.mode = 'required' \
               WHERE pat.id = ",
            $token,
            " AND pat.user_id = u.id \
                 AND (pat.expires_at IS NULL OR pat.expires_at > NOW()) AND ",
            $crate::auth::pat_policy_ok_sql!(),
            ")) AND (",
            $session,
            "::bigint IS NULL OR EXISTS (SELECT 1 FROM user_sessions s \
               WHERE s.id = ",
            $session,
            " AND s.user_id = u.id AND s.revoked_at IS NULL \
                 AND s.expires_at > NOW() \
                 AND (s.idle_expires_at IS NULL OR s.idle_expires_at > NOW()) \
                 AND (u.sessions_valid_after IS NULL OR s.created_at >= u.sessions_valid_after))))"
        )
    };
}
pub(crate) use user_credential_live_sql;

/// Whether a service account's token `$token` (a bigint parameter) is still
/// live, as one SQL condition over `sa` (the `service_accounts` row). The
/// account's own state (`sa.disabled_at`) is the caller's condition.
macro_rules! service_token_live_sql {
    ($token:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM service_account_tokens t \
               WHERE t.id = ",
            $token,
            " AND t.service_account_id = sa.id AND t.expires_at > NOW())"
        )
    };
}
pub(crate) use service_token_live_sql;

/// The credential behind a request, kept so that a long-running response
/// (an audit export) can re-check it with [`current_claims`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Credential {
    pub principal: Principal,
    /// The account's or the service account's id.
    pub user_id: i64,
    /// The personal access token or service-account token, when a token
    /// (not a session) authenticated the request.
    pub token_id: Option<i64>,
    /// The dashboard session, when a session authenticated the request.
    pub session_id: Option<i64>,
}

/// The credential behind `ctx`; `None` for an SDK key (no identity).
pub(crate) fn credential_of(ctx: &AuthContext) -> Option<Credential> {
    let claims = ctx
        .session
        .as_ref()
        .or_else(|| ctx.pat.as_ref().map(|p| &p.claims))?;
    Some(Credential {
        principal: claims.principal,
        user_id: claims.user_id,
        token_id: token(ctx).map(|(_, id)| id),
        session_id: session(ctx).and_then(|c| c.session_id),
    })
}

/// The caller's identity as it is now, read again from the database: the
/// current workspace role, or `None` when the account (or service account)
/// is gone or disabled, or `credential` has ended (revoked, expired, refused
/// by the single sign-on policy). One query. A service account without a
/// token id is never live (fail closed).
pub(crate) async fn current_claims(
    db: &sqlx::PgPool,
    credential: &Credential,
) -> Result<Option<SessionClaims>, sqlx::Error> {
    match credential.principal {
        Principal::Service => {
            let row: Option<(String, bool)> = sqlx::query_as(concat!(
                "SELECT sa.name, ",
                service_token_live_sql!("$2"),
                " FROM service_accounts sa WHERE sa.id = $1 AND sa.disabled_at IS NULL"
            ))
            .bind(credential.user_id)
            .bind(credential.token_id)
            .fetch_optional(db)
            .await?;
            Ok(row
                .filter(|(_, live)| *live)
                .map(|(name, _)| SessionClaims {
                    user_id: credential.user_id,
                    expires_at: i64::MAX,
                    email: service_display(credential.user_id),
                    name,
                    role: SERVICE_ROLE.to_string(),
                    session_id: None,
                    principal: Principal::Service,
                }))
        }
        Principal::User => {
            let row: Option<(String, String, String, bool)> = sqlx::query_as(concat!(
                "SELECT u.email, u.name, u.role, ",
                user_credential_live_sql!("$2", "$3"),
                " FROM users u WHERE u.id = $1 AND u.disabled_at IS NULL"
            ))
            .bind(credential.user_id)
            .bind(credential.token_id)
            .bind(credential.session_id)
            .fetch_optional(db)
            .await?;
            Ok(row
                .filter(|(_, _, _, live)| *live)
                .map(|(email, name, role, _)| SessionClaims {
                    user_id: credential.user_id,
                    expires_at: i64::MAX,
                    email,
                    name,
                    role,
                    session_id: credential.session_id,
                    principal: Principal::User,
                }))
        }
    }
}

/// Gives every live personal access token that fails
/// [`pat_policy_ok_sql`] an expiry of now, so it stays refused whatever
/// changes next. `$1` = one account's id, or NULL for every account. Run
/// before the policy changes (under its row lock) and before a single
/// sign-on sign-in records the new sign-in time.
pub(crate) const EXPIRE_REFUSED_TOKENS_SQL: &str = concat!(
    "UPDATE personal_access_tokens AS t SET expires_at = NOW() \
     FROM personal_access_tokens pat \
     JOIN users u ON u.id = pat.user_id \
     JOIN sso_policy p ON p.mode = 'required' \
     WHERE t.id = pat.id AND ($1::bigint IS NULL OR pat.user_id = $1) \
       AND (pat.expires_at IS NULL OR pat.expires_at > NOW()) \
       AND NOT ",
    pat_policy_ok_sql!()
);

/// Runs [`EXPIRE_REFUSED_TOKENS_SQL`]; returns how many tokens it ended.
pub(crate) async fn expire_refused_tokens(
    conn: &mut sqlx::PgConnection,
    user_id: Option<i64>,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(EXPIRE_REFUSED_TOKENS_SQL)
        .bind(user_id)
        .execute(conn)
        .await?
        .rows_affected())
}

/// `personal_access_tokens.last_used_at` is written at most this often per
/// token (it used to be written on every request, S-17).
const PAT_TOUCH_INTERVAL_SECS: i64 = 300;

pub(crate) fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Looks up a bearer token against `personal_access_tokens`. Returns `Ok(None)`
/// if the token doesn't match any live (non-expired) token of an enabled
/// account — a normal "not a PAT" outcome, not an error. Returns `Err` only
/// on genuine DB failure.
///
/// While single sign-on is required, the token must also pass
/// [`pat_policy_ok_sql`] (age, inactivity, single sign-on freshness), read
/// in the same indexed query joined to the one-row policy table: no extra
/// round trip. A token that fails it is given an expiry of now (one write,
/// once), so it stays refused if the policy is relaxed later.
async fn resolve_pat(db: &sqlx::PgPool, token: &str) -> Result<Option<PatIdentity>, ()> {
    let hash = hash_token(token);
    let row = sqlx::query(concat!(
        "SELECT pat.id, pat.scope, pat.expires_at, pat.last_used_at, \
                u.id AS user_id, u.email, u.name, u.role, ",
        pat_policy_ok_sql!(),
        " AS policy_ok \
         FROM personal_access_tokens pat JOIN users u ON u.id = pat.user_id \
         LEFT JOIN sso_policy p ON p.mode = 'required' \
         WHERE pat.token_hash = $1 AND (pat.expires_at IS NULL OR pat.expires_at > NOW()) \
           AND u.disabled_at IS NULL"
    ))
    .bind(&hash)
    .fetch_optional(db)
    .await
    .map_err(|e| {
        warn!(error = %e, "DB error resolving personal access token");
    })?;

    let Some(row) = row else {
        return Ok(None);
    };

    let id: i64 = row.get("id");
    if !row.get::<bool, _>("policy_ok") {
        // Refused by the sign-in policy: make it permanent. Best effort: the
        // request is refused either way, and the next policy change or
        // sign-in of the owner ends it too.
        if let Err(e) = sqlx::query(
            "UPDATE personal_access_tokens SET expires_at = NOW() \
             WHERE id = $1 AND (expires_at IS NULL OR expires_at > NOW())",
        )
        .bind(id)
        .execute(db)
        .await
        {
            debug!(error = %e, token_id = id, "Could not record a refused token");
        }
        return Ok(None);
    }
    let last_used: Option<time::OffsetDateTime> = row.get("last_used_at");
    if is_stale(last_used) {
        // Best effort: a failed timestamp update must never block the request.
        if let Err(e) = sqlx::query(
            "UPDATE personal_access_tokens SET last_used_at = NOW() \
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < NOW() - $2 * interval '1 second')",
        )
        .bind(id)
        .bind(PAT_TOUCH_INTERVAL_SECS)
        .execute(db)
        .await
        {
            debug!(error = %e, token_id = id, "Could not record token use");
        }
    }

    Ok(Some(PatIdentity {
        id,
        claims: SessionClaims {
            user_id: row.get("user_id"),
            expires_at: i64::MAX,
            email: row.get("email"),
            name: row.get("name"),
            role: row.get("role"),
            session_id: None,
            principal: Principal::User,
        },
        scope: row.get("scope"),
        expires_at: row.get("expires_at"),
        kind: Principal::User,
    }))
}

/// Whether `last_used` is older than [`PAT_TOUCH_INTERVAL_SECS`] (or unset).
fn is_stale(last_used: Option<time::OffsetDateTime>) -> bool {
    time::OffsetDateTime::now_utc()
        .checked_sub(time::Duration::seconds(PAT_TOUCH_INTERVAL_SECS))
        .is_none_or(|limit| last_used.is_none_or(|t| t < limit))
}

/// The reserved display address of a service account in audit snapshots
/// and payloads (`.invalid`, RFC 2606: never mail, never a sign-in).
pub(crate) fn service_display(id: i64) -> String {
    format!("svc-{id}@service.checkgate.invalid")
}

/// Looks up a `cgs_` bearer token (M5): a live (unexpired) token of an
/// enabled service account. One indexed query; `last_used_at` is written at
/// most every [`PAT_TOUCH_INTERVAL_SECS`]. The single sign-on policy never
/// applies (service accounts have no SSO identity, decision M5-2).
async fn resolve_service_token(db: &sqlx::PgPool, token: &str) -> Result<Option<PatIdentity>, ()> {
    let hash = Sha256::digest(token.as_bytes());
    let row = sqlx::query(
        "SELECT t.id, t.scope, t.expires_at, t.last_used_at, sa.id AS account_id, sa.name \
         FROM service_account_tokens t \
         JOIN service_accounts sa ON sa.id = t.service_account_id \
         WHERE t.token_hash = $1 AND t.expires_at > NOW() AND sa.disabled_at IS NULL",
    )
    .bind(hash.as_slice())
    .fetch_optional(db)
    .await
    .map_err(|e| {
        warn!(error = %e, "DB error resolving service-account token");
    })?;
    let Some(row) = row else {
        return Ok(None);
    };
    let id: i64 = row.get("id");
    // Best effort, like personal access tokens: never blocks the request.
    if is_stale(row.get("last_used_at"))
        && let Err(e) = sqlx::query(
            "UPDATE service_account_tokens SET last_used_at = NOW() \
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < NOW() - $2 * interval '1 second')",
        )
        .bind(id)
        .bind(PAT_TOUCH_INTERVAL_SECS)
        .execute(db)
        .await
    {
        debug!(error = %e, token_id = id, "Could not record service token use");
    }
    let account_id: i64 = row.get("account_id");
    Ok(Some(PatIdentity {
        id,
        claims: SessionClaims {
            user_id: account_id,
            expires_at: i64::MAX,
            email: service_display(account_id),
            name: row.get("name"),
            role: SERVICE_ROLE.to_string(),
            session_id: None,
            principal: Principal::Service,
        },
        scope: row.get("scope"),
        expires_at: Some(row.get("expires_at")),
        kind: Principal::Service,
    }))
}

/// The valid server-side session behind the request's cookie, with the
/// account's current identity and role (see [`crate::sessions`]).
pub(crate) async fn resolve_session(
    state: &AppState,
    jar: &PrivateCookieJar,
) -> Result<Option<SessionClaims>, StatusCode> {
    crate::sessions::resolve(&state.db, &state.sessions, jar).await
}

/// Per-request identities already validated by require_auth.
#[derive(Clone)]
pub(crate) struct AuthContext {
    session: Option<SessionClaims>,
    pat: Option<PatIdentity>,
    sdk_key: Option<SdkKeyEntry>,
}

impl<S> FromRequestParts<S> for AuthContext
where
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let session = parts.extensions.get::<SessionClaims>().cloned();
        let pat = parts.extensions.get::<PatIdentity>().cloned();
        let sdk_key = parts.extensions.get::<SdkKeyEntry>().cloned();
        Ok(AuthContext {
            session,
            pat,
            sdk_key,
        })
    }
}

/// Resolves the caller's identity: session cookie takes priority (matches the
/// existing `require_auth` precedence), falling back to a PAT identity stashed
/// into request extensions by `require_auth`. Returns `None` for SDK-key auth,
/// which has no per-user identity. SDK keys only ever reach the routes listed
/// in [`sdk_key_route_allowed`], so a `None` here never grants admin rights.
pub(crate) fn get_session_claims(ctx: &AuthContext) -> Option<SessionClaims> {
    ctx.session
        .clone()
        .or_else(|| ctx.pat.clone().map(|p| p.claims))
}

/// The personal access token that authenticated this request, when it was one
/// (a session cookie takes priority, as in [`get_session_claims`]). Never a
/// service-account token: see [`token`].
pub(crate) fn pat_id(ctx: &AuthContext) -> Option<i64> {
    token(ctx).and_then(|(kind, id)| (kind == Principal::User).then_some(id))
}

/// The token (personal or service account) that authenticated this request,
/// with its kind: the two tables' ids overlap.
pub(crate) fn token(ctx: &AuthContext) -> Option<(Principal, i64)> {
    if ctx.session.is_some() {
        return None;
    }
    ctx.pat.as_ref().map(|p| (p.kind, p.id))
}

/// The credential that authenticated this request, for audit events:
/// `("session", session id)`, `("pat", token id)`, `("service_token", token
/// id)` or `("sdk_key", None)`.
pub(crate) fn credential(ctx: &AuthContext) -> (&'static str, Option<i64>) {
    if let Some(session) = &ctx.session {
        return ("session", session.session_id);
    }
    if let Some(pat) = &ctx.pat {
        return match pat.kind {
            Principal::User => ("pat", Some(pat.id)),
            Principal::Service => ("service_token", Some(pat.id)),
        };
    }
    ("sdk_key", None)
}

/// Whether a service account authenticated this request (M5).
pub(crate) fn is_service(ctx: &AuthContext) -> bool {
    ctx.session.is_none()
        && ctx
            .pat
            .as_ref()
            .is_some_and(|p| p.kind == Principal::Service)
}

/// `403` for a service account: for routes that belong to people only (own
/// tokens, My account, approvals). Workspace-admin routes refuse service
/// accounts already (never an admin).
pub(crate) fn refuse_service(ctx: &AuthContext) -> Result<(), StatusCode> {
    if is_service(ctx) {
        warn!("Refused: a service account cannot use this route");
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

/// The dashboard session behind this request, when a session (not a token)
/// authenticated it.
pub(crate) fn session(ctx: &AuthContext) -> Option<&SessionClaims> {
    ctx.session.as_ref()
}

/// When the credential behind this request stops being valid, in Unix
/// seconds: the session's expiry, or the personal access token's
/// (`i64::MAX` for a token that never expires, and for SDK keys, which have
/// no expiry and are revoked through `RESYNC` instead).
pub(crate) fn credential_expires_at(ctx: &AuthContext) -> i64 {
    if let Some(session) = &ctx.session {
        return session.expires_at;
    }
    ctx.pat
        .as_ref()
        .and_then(|p| p.expires_at)
        .map_or(i64::MAX, time::OffsetDateTime::unix_timestamp)
}

/// Returns the scope of the personal access token that authenticated this
/// request, or `None` if the caller used a session cookie or SDK key instead
/// (a session already carries full user identity, and an SDK key is confined
/// to the SDK routes by `require_auth`).
///
/// Used to stop a `read_only` PAT from minting a `read_write` PAT for the
/// same user — without this cap, a leaked read-only token could self-escalate
/// by simply creating a more privileged replacement.
pub(crate) fn pat_scope(ctx: &AuthContext) -> Option<&str> {
    if ctx.session.is_some() {
        return None;
    }
    ctx.pat.as_ref().map(|p| p.scope.as_str())
}

/// True when the request was authenticated by a `propose`-scoped personal
/// access token. Handlers on the [`propose_route_allowed`] routes use this to
/// narrow their behaviour; a session or another scope returns false.
pub(crate) fn is_propose_token(ctx: &AuthContext) -> bool {
    pat_scope(ctx) == Some(SCOPE_PROPOSE)
}

/// For a request authenticated by a personal access token, that token's
/// expiry (`Some(None)` if it never expires); `None` for a session or SDK key.
pub(crate) fn pat_expires_at(ctx: &AuthContext) -> Option<Option<time::OffsetDateTime>> {
    if ctx.session.is_some() {
        return None;
    }
    ctx.pat.as_ref().map(|p| p.expires_at)
}

/// The SDK key that authenticated this request, if any.
pub(crate) fn sdk_key(ctx: &AuthContext) -> Option<&SdkKeyEntry> {
    ctx.sdk_key.as_ref()
}

/// SDK keys ship inside browser and mobile bundles, so they must be treated as
/// public. They may only use what an SDK needs, and only for the environment
/// they are bound to: the SSE stream, the poll snapshot, reading flags (used by
/// `checkgate typegen`), and reporting impressions/events. The legacy
/// `SDK_KEY` env var has no bound environment and may target any one.
fn sdk_key_route_allowed(method: &Method, path: &str, key_env: Option<&str>) -> bool {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let env_ok = |env: &str| key_env.is_none_or(|bound| bound == env);
    match (method, segments.as_slice()) {
        (&Method::GET, ["stream"] | ["flags", "snapshot"]) => true,
        (&Method::GET, ["api", "environments", env, "flags"])
        | (&Method::GET, ["api", "environments", env, "flags", _])
        | (&Method::POST, ["api", "environments", env, "impressions" | "events"]) => env_ok(env),
        _ => false,
    }
}

/// Validates a request using either:
///
/// 1. **Session cookie** (`__Host-cg_session`, or `cg_session` without
///    `Secure`; a v0.2.x `lg_session` during the upgrade window) — set by
///    `POST /api/auth/login`. Used by the dashboard SPA. HttpOnly, encrypted,
///    and naming a server-side session ([`crate::sessions`]). A session
///    authenticates a mutating request only with the `X-Checkgate-Request`
///    header (CSRF, S-11): [`crate::api::csrf_protection`] exempts requests
///    that carry a bearer token, which holds only when that token is what
///    authenticated the request.
///
/// 2. **Bearer token** (`Authorization: Bearer <key>`) — a personal access
///    token (`pat_…`) or an SDK key. Routed by prefix (S-17): a `pat_` token
///    is looked up only among tokens, anything else only among SDK keys, so
///    a request costs one lookup instead of two. The operator's legacy
///    `SDK_KEY` (any value) is compared in memory in both cases.
///
/// 3. **`?sdk_key=` query param** — fallback for browser `EventSource` which
///    cannot set custom headers. Exposes the key in access/proxy logs; only
///    use for SSE where headers cannot be set.
///
/// Returns 503 if authoritative credential lookup is unavailable.
/// Returns 401 if credentials are absent or invalid.
pub async fn require_auth(
    State(state): State<AppState>,
    mut req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    let jar = PrivateCookieJar::from_headers(req.headers(), state.session_key.clone());
    if let Some(claims) = resolve_session(&state, &jar).await? {
        if is_mutating(req.method()) && !has_csrf_header(req.headers()) {
            warn!(
                method = %req.method(),
                path = %req.uri().path(),
                "Rejected session-authenticated mutating request without X-Checkgate-Request"
            );
            return Err(StatusCode::FORBIDDEN);
        }
        req.extensions_mut().insert(claims);
        return Ok(next.run(req).await);
    }

    if let Some(token) = extract_bearer(req.headers()).filter(|t| t.starts_with(PAT_PREFIX))
        && let Some(pat) = resolve_pat(&state.db, token)
            .await
            .map_err(|()| StatusCode::SERVICE_UNAVAILABLE)?
    {
        req.extensions_mut().insert(pat);
        return Ok(next.run(req).await);
    }

    // A service-account token is looked up among service tokens only, and
    // never falls back to an SDK key (not even the operator's `SDK_KEY`):
    // an unknown or ended one is a plain 401.
    if let Some(token) =
        extract_bearer(req.headers()).filter(|t| t.starts_with(SERVICE_TOKEN_PREFIX))
    {
        let identity = resolve_service_token(&state.db, token)
            .await
            .map_err(|()| StatusCode::SERVICE_UNAVAILABLE)?;
        let Some(identity) = identity else {
            warn!(
                method = %req.method(),
                path = %req.uri().path(),
                "Rejected request: invalid or ended service-account token"
            );
            return Err(StatusCode::UNAUTHORIZED);
        };
        req.extensions_mut().insert(identity);
        return Ok(next.run(req).await);
    }

    let query = req.uri().query().unwrap_or("");
    // A `cgs_` value is never an SDK key, not even the operator's `SDK_KEY`
    // (in the query, where the bearer branch above does not look).
    if let Some(key) =
        extract_sdk_key(req.headers(), query).filter(|k| !k.starts_with(SERVICE_TOKEN_PREFIX))
    {
        // Database validation makes creation and revocation effective on every
        // replica. Generated SDK keys never start with `pat_`, so such a value
        // can only be the operator's `SDK_KEY`.
        let row = if key.starts_with(PAT_PREFIX) {
            None
        } else {
            sqlx::query(
                "SELECT id, name, value, environment_id::text FROM sdk_keys WHERE value = $1",
            )
            .bind(key)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| {
                warn!(error = %e, "SDK key lookup failed");
                StatusCode::SERVICE_UNAVAILABLE
            })?
        };
        let entry = row
            .map(|row| SdkKeyEntry {
                id: row.get("id"),
                name: row.get("name"),
                value: row.get("value"),
                environment_id: Some(row.get("environment_id")),
            })
            .or_else(|| {
                std::env::var("SDK_KEY")
                    .ok()
                    .filter(|expected| {
                        !expected.is_empty()
                            && constant_time_eq(key.as_bytes(), expected.as_bytes())
                    })
                    .map(|value| SdkKeyEntry {
                        id: -1,
                        name: "env:SDK_KEY".into(),
                        value,
                        environment_id: None,
                    })
            });
        if let Some(entry) = entry {
            if !sdk_key_route_allowed(
                req.method(),
                req.uri().path(),
                entry.environment_id.as_deref(),
            ) {
                warn!(
                    method = %req.method(),
                    path = %req.uri().path(),
                    sdk_key = %entry.name,
                    "Rejected SDK key outside its SDK routes"
                );
                return Err(StatusCode::FORBIDDEN);
            }
            req.extensions_mut().insert(entry);
            return Ok(next.run(req).await);
        }
    }

    warn!(
        method = %req.method(),
        path = %req.uri().path(),
        "Rejected request: missing or invalid credentials"
    );

    Err(StatusCode::UNAUTHORIZED)
}

pub(crate) fn is_mutating(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

pub(crate) fn has_csrf_header(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("X-Checkgate-Request")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| !v.is_empty())
}

/// Routes for people only (own personal access tokens, My account): a
/// service account is refused (`403`), so it can neither mint a personal
/// access token nor reach account settings. Layered inside `require_auth`.
pub async fn require_person(
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    if req
        .extensions()
        .get::<PatIdentity>()
        .is_some_and(|p| p.kind == Principal::Service)
        && req.extensions().get::<SessionClaims>().is_none()
    {
        warn!(
            method = %req.method(),
            path = %req.uri().path(),
            "Rejected a service account on a route for people"
        );
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(req).await)
}

/// Workspace-admin routes (users, single sign-on, webhooks, integrations):
/// every workspace-scope permission is held by workspace admins only
/// ([`crate::authz`]). Never open to a `propose` token.
pub async fn require_admin(
    State(_state): State<AppState>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    if req.extensions().get::<SdkKeyEntry>().is_some() {
        return Err(StatusCode::FORBIDDEN);
    }
    let claims = request_claims(&req)?;
    if !crate::authz::is_workspace_admin(claims) {
        return Err(StatusCode::FORBIDDEN);
    }
    check_write_scope(&req, false)?;
    Ok(next.run(req).await)
}

fn request_claims(req: &Request<axum::body::Body>) -> Result<&SessionClaims, StatusCode> {
    req.extensions()
        .get::<SessionClaims>()
        .or_else(|| req.extensions().get::<PatIdentity>().map(|p| &p.claims))
        .ok_or(StatusCode::UNAUTHORIZED)
}

/// Handler-level write check: only a `read_write` token (or a session)
/// passes. `propose` and any unknown scope are refused.
pub(crate) fn check_write_scope_ctx(ctx: &AuthContext) -> Result<(), StatusCode> {
    if pat_scope(ctx).is_some_and(|scope| scope != SCOPE_READ_WRITE) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

/// Middleware-level write check. A session or `read_write` token passes; a
/// `propose` token passes only when `allow_propose` is set and the request is
/// one of the [`propose_route_allowed`] routes; every other scope — including
/// one this build does not know — is refused.
fn check_write_scope(
    req: &Request<axum::body::Body>,
    allow_propose: bool,
) -> Result<(), StatusCode> {
    let Some(pat) = req.extensions().get::<PatIdentity>() else {
        return Ok(());
    };
    let allowed = pat.scope == SCOPE_READ_WRITE
        || (allow_propose
            && pat.scope == SCOPE_PROPOSE
            && propose_route_allowed(req.method(), req.uri().path()));
    if allowed {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

/// Project-scoped write routes (flags, change requests, segments, schedules,
/// experiments). Refuses SDK keys and checks the token scope (a `propose`
/// token only on [`propose_route_allowed`] routes); the handler then checks
/// the permission the route needs in that project ([`crate::authz`]), so a
/// custom role is honoured route by route. Before v0.3.0 M3 this layer
/// decided by the membership role and gave a workspace `editor` every
/// project on routes without an environment in the path (S-06): that branch
/// is gone.
pub async fn require_project_write(
    State(_state): State<AppState>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    check_project_write(&req, true)?;
    Ok(next.run(req).await)
}

/// Project administration routes (members, environments, SDK keys, the
/// project): like [`require_project_write`], but never open to a `propose`
/// token. Workspace admins and holders of the delegated permissions pass;
/// the handler checks which.
pub async fn require_project_admin_write(
    State(_state): State<AppState>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    check_project_write(&req, false)?;
    Ok(next.run(req).await)
}

fn check_project_write(
    req: &Request<axum::body::Body>,
    allow_propose: bool,
) -> Result<(), StatusCode> {
    if req.extensions().get::<SdkKeyEntry>().is_some() {
        return Err(StatusCode::FORBIDDEN);
    }
    check_write_scope(req, allow_propose)?;
    request_claims(req)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests {
    use super::*;

    #[test]
    fn propose_routes_are_exactly_two() {
        for (method, path) in [
            (Method::PATCH, "/api/environments/e1/flags/new-ui"),
            (Method::PATCH, "/environments/e1/flags/new-ui"),
            (Method::DELETE, "/api/environments/e1/change-requests/7"),
            (Method::DELETE, "/environments/e1/change-requests/7"),
        ] {
            assert!(propose_route_allowed(&method, path), "{method} {path}");
        }
        for (method, path) in [
            // Creating a flag serves it to SDKs at once (F-01).
            (Method::POST, "/api/environments/e1/flags"),
            (Method::POST, "/environments/e1/flags"),
            (Method::DELETE, "/api/environments/e1/flags/new-ui"),
            (Method::PUT, "/api/environments/e1/flags/new-ui"),
            (Method::POST, "/api/environments/e1/flags/new-ui/promote"),
            (Method::POST, "/api/environments/e1/flags/new-ui/archive"),
            (Method::POST, "/api/environments/e1/flags/new-ui/unarchive"),
            (
                Method::POST,
                "/api/environments/e1/change-requests/7/approve",
            ),
            (
                Method::POST,
                "/api/environments/e1/change-requests/7/reject",
            ),
            (Method::POST, "/api/environments/e1/segments"),
            (Method::PATCH, "/api/environments/e1/segments/beta"),
            (Method::POST, "/api/environments/e1/webhooks"),
            (
                Method::POST,
                "/api/environments/e1/flags/new-ui/scheduled-changes",
            ),
            (Method::POST, "/api/environments/e1/experiments"),
            (Method::POST, "/api/environments/e1/impressions"),
            (Method::POST, "/api/tokens"),
            (Method::DELETE, "/api/tokens/3"),
            (Method::POST, "/api/users"),
            (Method::POST, "/api/projects/p1/environments"),
            (Method::GET, "/api/environments/e1/flags"),
            // Shapes that only look similar.
            (Method::POST, "/api/environments//flags"),
            (Method::PATCH, "/api/environments/e1/flags/"),
            (Method::PATCH, "/api/environments/e1//flags/k"),
            (Method::PATCH, "/api/api/environments/e1/flags/k"),
            (Method::PATCH, "/api/environments/e1/flags/k/extra"),
            (Method::DELETE, "/api/environments/e1/change-requests/"),
        ] {
            assert!(!propose_route_allowed(&method, path), "{method} {path}");
        }
    }

    #[test]
    fn scope_rank_is_a_chain_and_unknown_is_lowest() {
        assert!(scope_rank(SCOPE_READ_ONLY) < scope_rank(SCOPE_PROPOSE));
        assert!(scope_rank(SCOPE_PROPOSE) < scope_rank(SCOPE_READ_WRITE));
        assert_eq!(scope_rank("admin"), scope_rank(SCOPE_READ_ONLY));
        assert_eq!(scope_rank(""), scope_rank(SCOPE_READ_ONLY));
        assert_eq!(scope_rank("READ_WRITE"), scope_rank(SCOPE_READ_ONLY));
    }

    fn pat_request(scope: &str, method: Method, path: &str) -> Request<axum::body::Body> {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut().insert(PatIdentity {
            id: 1,
            claims: SessionClaims {
                user_id: 1,
                expires_at: i64::MAX,
                email: "agent-owner@acme.test".into(),
                name: "Owner".into(),
                role: "admin".into(),
                session_id: None,
                principal: Principal::User,
            },
            scope: scope.into(),
            expires_at: None,
            kind: Principal::User,
        });
        req
    }

    #[test]
    fn write_scope_fails_closed() {
        let patch = |scope| pat_request(scope, Method::PATCH, "/environments/e1/flags/k");
        let promote = |scope| pat_request(scope, Method::POST, "/environments/e1/flags/k/promote");
        // read_write: everything.
        assert!(check_write_scope(&patch(SCOPE_READ_WRITE), true).is_ok());
        assert!(check_write_scope(&promote(SCOPE_READ_WRITE), false).is_ok());
        // propose: only its routes, and never where the caller disallows it.
        assert!(check_write_scope(&patch(SCOPE_PROPOSE), true).is_ok());
        assert!(check_write_scope(&patch(SCOPE_PROPOSE), false).is_err());
        assert!(check_write_scope(&promote(SCOPE_PROPOSE), true).is_err());
        // read_only and scopes this build does not know: nothing.
        for scope in [SCOPE_READ_ONLY, "future_scope", ""] {
            assert!(check_write_scope(&patch(scope), true).is_err(), "{scope}");
        }
        // No token at all (a session): the role checks decide.
        let session = Request::builder()
            .method(Method::PATCH)
            .uri("/environments/e1/flags/k")
            .body(axum::body::Body::empty())
            .unwrap();
        assert!(check_write_scope(&session, false).is_ok());
    }
}
