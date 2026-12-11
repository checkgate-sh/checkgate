//! The Authorization Code flow with PKCE (S256), for signing in and for
//! linking an identity to the signed-in account.
//!
//! ```text
//! GET  /api/auth/oidc/{slug}/start?return_to=/flags      → 303 to the provider
//! POST /api/account/identities/link {provider, password?} → { authorize_url }
//! GET  /api/auth/oidc/{slug}/callback?code&state[&iss]    → 303 back into the dashboard
//! ```
//!
//! **The transaction** (state, nonce, PKCE verifier, return path, start time,
//! intent, and for linking the initiating account and session) lives in an
//! encrypted, `HttpOnly`, `SameSite=Lax` cookie that expires after ten
//! minutes. It binds the callback to the browser that started it, works on
//! every replica without a table, and is deleted by the callback whatever the
//! outcome. `state` is compared in constant time before anything is sent to
//! the provider. A completed transaction is recorded by hash in
//! `oidc_consumed_transactions`, so it completes at most once cluster-wide,
//! even if a provider accepted an authorization code twice.
//!
//! **Mix-up defence:** each provider has its own callback path, the cookie
//! names the provider and issuer it was started for, and when the provider
//! advertises RFC 9207 the `iss` response parameter is required and must
//! equal the issuer (it is checked whenever present).
//!
//! **Identity:** the validated `(issuer, sub)` is the key, never an email
//! address. Sign-in finds the account linked to it, or refuses ("not
//! linked"). Nothing is linked or created automatically.
//!
//! **Logging:** codes, tokens, state, nonce, verifier and secrets are never
//! logged or audited. A subject appears only as an 8-hex-digit hash prefix.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum_extra::extract::cookie::{Cookie, PrivateCookieJar, SameSite};
use base64::Engine as _;
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tracing::{info, warn};

use super::discovery::{DiscoveryError, Metadata};
use super::http::HttpError;
use super::jose::{self, IdClaims, TokenError};
use super::providers::{self, Provider, TokenAuth};
use crate::api::session::{StartError, start_session};
use crate::audit_events::{self as audit, Action, Outcome};
use crate::client_ip::ClientIp;
use crate::sessions::{AuthMethod, ClientInfo};
use crate::state::AppState;

/// How long a sign-in or link may take at the provider.
pub(crate) const TRANSACTION_LIFETIME_SECS: i64 = 600;
const SECURE_COOKIE: &str = "__Host-cg_oidc";
const PLAIN_COOKIE: &str = "cg_oidc";
const MAX_RETURN_TO: usize = 512;
const MAX_CODE_LEN: usize = 4096;
const MAX_STATE_LEN: usize = 256;
const MAX_TOKEN_RESPONSE: usize = 64 * 1024;
const MAX_USERINFO: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Intent {
    #[serde(rename = "login")]
    Login,
    #[serde(rename = "link")]
    Link,
}

/// The transaction cookie's contents (encrypted by the cookie jar).
#[derive(Serialize, Deserialize)]
pub(crate) struct Transaction {
    /// Format version.
    v: u8,
    /// Random id; its hash marks the transaction consumed.
    id: String,
    provider_id: i64,
    slug: String,
    issuer: String,
    state: String,
    nonce: String,
    verifier: String,
    return_to: String,
    started: i64,
    intent: Intent,
    /// Linking: the account and the session that started it.
    user_id: Option<i64>,
    session_id: Option<i64>,
}

fn random_b64() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn now_secs() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

/// First 8 hex digits of SHA-256(subject), for logs and audit details.
pub(crate) fn subject_hint(subject: &str) -> String {
    Sha256::digest(subject.as_bytes())
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn cookie_name(secure: bool) -> &'static str {
    if secure { SECURE_COOKIE } else { PLAIN_COOKIE }
}

/// A same-origin path to return to after sign-in, or `/`.
///
/// The query string was percent-decoded once by the extractor. Anything that
/// is not a plain absolute path is replaced by `/`: control characters and
/// whitespace first (browsers strip TAB/CR/LF, so `/\t/evil` would become
/// `//evil`), backslashes (`/\evil` is `//evil` to browsers), scheme-relative
/// `//`, encoded slashes or backslashes right after the first `/`, and API
/// paths.
pub(crate) fn safe_return_to(raw: Option<&str>) -> String {
    let fallback = || "/".to_string();
    let Some(r) = raw else {
        return fallback();
    };
    if r.is_empty()
        || r.len() > MAX_RETURN_TO
        || r.chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        || !r.starts_with('/')
        || r.starts_with("//")
    {
        return fallback();
    }
    let lower = r.to_ascii_lowercase();
    // Dot-segments (plain or encoded) would let `/./api` or `/x/../api`
    // reach a path the checks below refuse (review L-1).
    let path = lower.split(['?', '#']).next().unwrap_or_default();
    if path.contains("%2e")
        || path
            .split('/')
            .any(|segment| segment == "." || segment == "..")
    {
        return fallback();
    }
    if lower.starts_with("/%2f")
        || lower.starts_with("/%5c")
        || lower.starts_with("/%09")
        || lower == "/api"
        || lower.starts_with("/api/")
        || lower.starts_with("/api?")
    {
        return fallback();
    }
    r.to_string()
}

/// The callback URL registered at the provider for `slug`.
pub(crate) fn redirect_uri(public_url: &reqwest::Url, slug: &str) -> String {
    format!(
        "{}/api/auth/oidc/{slug}/callback",
        public_url.as_str().trim_end_matches('/')
    )
}

/// Everything that can end a flow, with the code the dashboard shows
/// (`sso_error=`) and the precise reason kept in audit and logs.
#[derive(Debug)]
pub(crate) struct Failure {
    /// Plain-English message key for the dashboard.
    pub user_code: &'static str,
    /// Stable internal reason (audit `details.reason`).
    pub reason: &'static str,
}

impl Failure {
    const fn new(user_code: &'static str, reason: &'static str) -> Self {
        Self { user_code, reason }
    }
}

fn discovery_failure(e: DiscoveryError) -> Failure {
    match e {
        DiscoveryError::Http(HttpError::Busy) => Failure::new("busy", "busy"),
        other => Failure::new("unavailable", other.code()),
    }
}

fn token_failure(e: TokenError) -> Failure {
    Failure::new("invalid_response", e.code())
}

/// Builds the authorization URL and the transaction cookie.
#[allow(clippy::too_many_arguments, reason = "the two entry points share it")]
pub(crate) fn begin(
    state: &AppState,
    jar: PrivateCookieJar,
    provider: &Provider,
    meta: &Metadata,
    intent: Intent,
    return_to: String,
    user_id: Option<i64>,
    session_id: Option<i64>,
) -> Result<(PrivateCookieJar, String), Failure> {
    let public = state
        .identity
        .cfg
        .public_url
        .as_ref()
        .ok_or(Failure::new("unavailable", "public_url_unset"))?;
    let txn = Transaction {
        v: 1,
        id: random_b64(),
        provider_id: provider.id,
        slug: provider.slug.clone(),
        issuer: provider.issuer.clone(),
        state: random_b64(),
        nonce: random_b64(),
        verifier: random_b64(),
        return_to,
        started: now_secs(),
        intent,
        user_id,
        session_id,
    };
    let mut url = meta.authorization_endpoint.clone();
    {
        let scope = if provider.scopes.iter().any(|s| s == "openid") {
            provider.scopes.join(" ")
        } else {
            std::iter::once("openid".to_string())
                .chain(provider.scopes.iter().cloned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", &provider.client_id)
            .append_pair("redirect_uri", &redirect_uri(public, &provider.slug))
            .append_pair("scope", &scope)
            .append_pair("state", &txn.state)
            .append_pair("nonce", &txn.nonce)
            .append_pair("code_challenge", &pkce_challenge(&txn.verifier))
            .append_pair("code_challenge_method", "S256");
        if intent == Intent::Link {
            // Linking must prove control of the identity now, not reuse
            // whoever is signed in to the provider in this browser.
            q.append_pair("prompt", "login").append_pair("max_age", "0");
        }
    }
    let value = serde_json::to_string(&txn).map_err(|_| Failure::new("unavailable", "encode"))?;
    let secure = state.sessions.cookie_secure;
    let cookie = Cookie::build((cookie_name(secure), value))
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Lax)
        .path("/")
        .max_age(time::Duration::seconds(TRANSACTION_LIFETIME_SECS))
        .build();
    Ok((jar.add(cookie), url.to_string()))
}

fn remove_txn(jar: PrivateCookieJar, secure: bool) -> PrivateCookieJar {
    jar.remove(
        Cookie::build((cookie_name(secure), ""))
            .path("/")
            .secure(secure)
            .http_only(true),
    )
}

fn login_error(code: &str) -> Response {
    Redirect::to(&format!("/login?sso_error={code}")).into_response()
}

fn link_result(param: &str, code: &str) -> Response {
    Redirect::to(&format!("/account?{param}={code}")).into_response()
}

fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 32
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
}

#[derive(Deserialize)]
pub struct StartQuery {
    return_to: Option<String>,
}

/// `GET /api/auth/oidc/{slug}/start`: redirects to the provider.
pub async fn start(
    State(state): State<AppState>,
    jar: PrivateCookieJar,
    Path(slug): Path<String>,
    Query(q): Query<StartQuery>,
) -> Response {
    if !valid_slug(&slug) {
        return login_error("unavailable");
    }
    let provider = match providers::by_slug(&state.db, &slug).await {
        Ok(Some(p)) if p.enabled => p,
        Ok(_) => return login_error("unavailable"),
        Err(e) => {
            warn!(error = %e, "Provider lookup failed");
            return login_error("unavailable");
        }
    };
    if !provider.has_client_secret() {
        warn!(provider = %provider.slug, "SSO start refused: the provider has no usable client secret");
        return login_error("unavailable");
    }
    let meta = match state.identity.metadata(&provider).await {
        Ok(m) => m,
        Err(e) => return login_error(discovery_failure(e).user_code),
    };
    let return_to = safe_return_to(q.return_to.as_deref());
    match begin(
        &state,
        jar,
        &provider,
        &meta,
        Intent::Login,
        return_to,
        None,
        None,
    ) {
        Ok((jar, url)) => (jar, Redirect::to(&url)).into_response(),
        Err(f) => {
            warn!(provider = %provider.slug, reason = f.reason, "SSO start failed");
            login_error(f.user_code)
        }
    }
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    iss: Option<String>,
    error: Option<String>,
}

/// `GET /api/auth/oidc/{slug}/callback`.
pub async fn callback(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    jar: PrivateCookieJar,
    Path(slug): Path<String>,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let secure = state.sessions.cookie_secure;
    if !valid_slug(&slug) {
        // Never logged as given: the path is attacker-controlled (review L-2).
        return (remove_txn(jar, secure), login_error("expired")).into_response();
    }
    let txn: Option<Transaction> = jar
        .get(cookie_name(secure))
        .and_then(|c| serde_json::from_str(c.value()).ok());
    // Single use: the cookie goes whatever happens next.
    let jar = remove_txn(jar, secure);
    let client = ClientInfo::from_parts(Some(ip), &headers);

    let Some(txn) = txn else {
        info!(provider = %slug, "SSO callback without a sign-in in progress");
        return (jar, login_error("expired")).into_response();
    };
    let age = now_secs().saturating_sub(txn.started);
    let state_ok = q.state.as_deref().is_some_and(|s| {
        s.len() <= MAX_STATE_LEN
            && constant_time_eq::constant_time_eq(s.as_bytes(), txn.state.as_bytes())
    });
    let intent = txn.intent;
    let bounce = |f: &Failure| -> Response {
        match intent {
            Intent::Login => login_error(f.user_code),
            Intent::Link => link_result("sso_error", f.user_code),
        }
    };
    if txn.v != 1
        || txn.slug != slug
        || !(0..=TRANSACTION_LIFETIME_SECS).contains(&age)
        || !state_ok
    {
        // Nothing here proves the request came from the transaction's
        // browser and provider, so it is not audited (it costs an attacker
        // nothing to send); it is logged.
        info!(provider = %slug, "SSO callback refused: expired, mismatched or forged state");
        return (jar, bounce(&Failure::new("expired", "state"))).into_response();
    }

    let result = complete(&state, &txn, &q, &client).await;
    let provider_slug = txn.slug.as_str();
    match result {
        Ok(Done::SignedIn { token, method }) => {
            let jar = state
                .sessions
                .clear(jar)
                .add(state.sessions.cookie_for(method, token));
            (jar, Redirect::to(&txn.return_to)).into_response()
        }
        Ok(Done::Linked) => (jar, link_result("sso_linked", provider_slug)).into_response(),
        Err(f) => {
            let (action, actor_id) = match intent {
                Intent::Login => (Action::SsoLogin, None),
                Intent::Link => (Action::SsoLink, txn.user_id),
            };
            let outcome = if matches!(f.user_code, "account_disabled" | "not_linked") {
                Outcome::Denied
            } else {
                Outcome::Failure
            };
            let actor = audit::Actor {
                user_id: actor_id,
                display: None,
                auth_method: Some("oidc"),
                credential_id: txn.session_id,
            };
            audit::record_attempt(
                &state.db,
                audit::Event {
                    action,
                    outcome,
                    actor: &actor,
                    client: &client,
                    target_type: Some("identity_provider"),
                    target_id: Some(txn.provider_id.to_string()),
                    details: Some(serde_json::json!({
                        "provider": provider_slug,
                        "reason": f.reason,
                    })),
                },
            )
            .await;
            warn!(provider = %provider_slug, reason = f.reason, intent = ?intent, "SSO callback failed");
            (jar, bounce(&f)).into_response()
        }
    }
}

enum Done {
    SignedIn { token: String, method: AuthMethod },
    Linked,
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
    access_token: Option<String>,
}

#[derive(Deserialize)]
struct TokenErrorResponse {
    error: Option<String>,
}

/// A provider's `error` code, if it is a plain token (it is logged).
fn safe_error_code(e: Option<&str>) -> &'static str {
    match e {
        Some("access_denied") => "access_denied",
        Some("login_required") => "login_required",
        Some("consent_required") => "consent_required",
        Some("interaction_required") => "interaction_required",
        Some("invalid_request") => "invalid_request",
        Some("unauthorized_client") => "unauthorized_client",
        Some("invalid_scope") => "invalid_scope",
        Some("server_error") => "server_error",
        Some("temporarily_unavailable") => "temporarily_unavailable",
        Some("invalid_grant") => "invalid_grant",
        Some("invalid_client") => "invalid_client",
        Some(_) => "other",
        None => "none",
    }
}

async fn complete(
    state: &AppState,
    txn: &Transaction,
    q: &CallbackQuery,
    client: &ClientInfo,
) -> Result<Done, Failure> {
    if let Some(err) = q.error.as_deref() {
        let code = safe_error_code(Some(err));
        return Err(if code == "access_denied" {
            Failure::new("cancelled", "provider_access_denied")
        } else {
            info!(provider = %txn.slug, error = code, "Provider returned an error");
            Failure::new("provider_error", "provider_error")
        });
    }
    let code = q
        .code
        .as_deref()
        .filter(|c| !c.is_empty() && c.len() <= MAX_CODE_LEN)
        .ok_or(Failure::new("invalid_response", "missing_code"))?;

    let provider = providers::by_id(&state.db, txn.provider_id)
        .await
        .map_err(|_| Failure::new("unavailable", "db"))?
        .filter(|p| p.enabled && p.issuer == txn.issuer && p.slug == txn.slug)
        .ok_or(Failure::new("unavailable", "provider_changed"))?;
    let meta = state
        .identity
        .metadata(&provider)
        .await
        .map_err(discovery_failure)?;

    // RFC 9207. With the parameter advertised it is required; it is checked
    // whenever present.
    match q.iss.as_deref() {
        Some(iss) if iss != provider.issuer => {
            return Err(Failure::new("invalid_response", "iss_parameter_mismatch"));
        }
        None if meta.iss_parameter_required => {
            return Err(Failure::new("invalid_response", "iss_parameter_missing"));
        }
        _ => {}
    }

    let public = state
        .identity
        .cfg
        .public_url
        .as_ref()
        .ok_or(Failure::new("unavailable", "public_url_unset"))?;
    let secret = provider.client_secret(&state.identity.cfg).map_err(|why| {
        warn!(provider = %provider.slug, why, "Client secret unavailable");
        Failure::new("unavailable", "client_secret_unavailable")
    })?;
    // Replays stop here, before the code is redeemed again at the provider
    // (review L-10); the insert below remains the cluster-wide guarantee.
    let txn_hash = Sha256::digest(txn.id.as_bytes()).to_vec();
    let seen: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM oidc_consumed_transactions WHERE txn_hash = $1)",
    )
    .bind(&txn_hash)
    .fetch_one(&state.db)
    .await
    .map_err(|_| Failure::new("unavailable", "db"))?;
    if seen {
        return Err(Failure::new("expired", "transaction_replayed"));
    }
    // A slow or unreachable provider holds at most its own share of the
    // outbound request slots (review L-6).
    let _provider_slot = state
        .identity
        .provider_permit(provider.id)
        .await
        .ok_or(Failure::new("busy", "provider_busy"))?;
    let redirect = redirect_uri(public, &provider.slug);
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", &redirect),
        ("code_verifier", &txn.verifier),
    ];
    let basic = match provider.token_auth {
        TokenAuth::Basic => Some((provider.client_id.as_str(), &secret)),
        TokenAuth::Post => {
            form.push(("client_id", &provider.client_id));
            form.push(("client_secret", secret.expose()));
            None
        }
    };
    let resp = state
        .identity
        .http
        .post_form(&meta.token_endpoint, &form, basic, MAX_TOKEN_RESPONSE)
        .await
        .map_err(|e| match e {
            HttpError::Busy => Failure::new("busy", "busy"),
            other => Failure::new("unavailable", other.code()),
        })?;
    if resp.status != 200 {
        let err: Option<TokenErrorResponse> = serde_json::from_slice(&resp.body).ok();
        let code = safe_error_code(err.as_ref().and_then(|e| e.error.as_deref()));
        info!(provider = %provider.slug, status = resp.status, error = code, "Token request refused");
        return Err(Failure::new("invalid_response", "token_request_refused"));
    }
    let tokens: TokenResponse = serde_json::from_slice(&resp.body)
        .map_err(|_| Failure::new("invalid_response", "token_response_invalid"))?;
    let id_token = tokens
        .id_token
        .ok_or(Failure::new("invalid_response", "id_token_missing"))?;

    let mut claims = verify_id_token(state, &provider, &meta, &id_token, txn).await?;
    if provider.userinfo
        && let (Some(endpoint), Some(access)) = (&meta.userinfo_endpoint, &tokens.access_token)
    {
        apply_userinfo(state, endpoint, access, &mut claims).await?;
    }
    drop(tokens.access_token);

    // Single completion, cluster-wide, before anything is changed.
    let consumed = sqlx::query(
        "INSERT INTO oidc_consumed_transactions (txn_hash) VALUES ($1) ON CONFLICT DO NOTHING",
    )
    .bind(&txn_hash)
    .execute(&state.db)
    .await
    .map_err(|_| Failure::new("unavailable", "db"))?;
    if consumed.rows_affected() == 0 {
        return Err(Failure::new("expired", "transaction_replayed"));
    }

    match txn.intent {
        Intent::Login => sign_in(state, &provider, &claims, client).await,
        Intent::Link => link(state, &provider, &claims, txn, client).await,
    }
}

async fn verify_id_token(
    state: &AppState,
    provider: &Provider,
    meta: &Metadata,
    id_token: &str,
    txn: &Transaction,
) -> Result<IdClaims, Failure> {
    let (alg, kid) = jose::header_of(id_token, &provider.signing_algs).map_err(token_failure)?;
    let key = provider.cache_key();
    let identity = &state.identity;
    let keys = identity
        .cache
        .keys(&identity.http, &key, &meta.jwks_uri, false)
        .await
        .map_err(discovery_failure)?;
    let jwk = match jose::select_key(&keys, alg, kid.as_deref()) {
        Ok(k) => k.clone(),
        Err(TokenError::UnknownKey) => {
            // A rotated key: refresh once (rate-limited per provider).
            let keys = identity
                .cache
                .keys(&identity.http, &key, &meta.jwks_uri, true)
                .await
                .map_err(discovery_failure)?;
            jose::select_key(&keys, alg, kid.as_deref())
                .map_err(token_failure)?
                .clone()
        }
        Err(e) => return Err(token_failure(e)),
    };
    let skew = i64::try_from(identity.cfg.clock_skew.as_secs()).unwrap_or(0);
    jose::verify(
        id_token,
        alg,
        &jwk,
        &jose::Expected {
            issuer: &provider.issuer,
            client_id: &provider.client_id,
            nonce: &txn.nonce,
            transaction_started: txn.started,
            now: now_secs(),
            skew,
            authenticated_after: (txn.intent == Intent::Link).then_some(txn.started),
        },
    )
    .map_err(token_failure)
}

#[derive(Deserialize)]
struct UserInfo {
    sub: String,
    email: Option<String>,
    name: Option<String>,
    preferred_username: Option<String>,
}

/// Display claims from `/userinfo`; its `sub` must be the ID token's
/// (OIDC Core §5.3.2), or the whole sign-in fails.
async fn apply_userinfo(
    state: &AppState,
    endpoint: &reqwest::Url,
    access_token: &str,
    claims: &mut IdClaims,
) -> Result<(), Failure> {
    let resp = state
        .identity
        .http
        .get(endpoint, Some(access_token), MAX_USERINFO)
        .await
        .map_err(|e| Failure::new("unavailable", e.code()))?;
    if resp.status != 200 {
        return Err(Failure::new("invalid_response", "userinfo_status"));
    }
    let info: UserInfo = serde_json::from_slice(&resp.body)
        .map_err(|_| Failure::new("invalid_response", "userinfo_invalid"))?;
    if !constant_time_eq::constant_time_eq(info.sub.as_bytes(), claims.subject.as_bytes()) {
        return Err(Failure::new(
            "invalid_response",
            "userinfo_subject_mismatch",
        ));
    }
    if claims.email.is_none() {
        claims.email = info
            .email
            .as_deref()
            .and_then(|e| jose::display_text(e, 320));
    }
    if claims.name.is_none() {
        claims.name = info
            .name
            .as_deref()
            .or(info.preferred_username.as_deref())
            .and_then(|n| jose::display_text(n, 200));
    }
    Ok(())
}

fn db_failure(e: &sqlx::Error) -> Failure {
    warn!(error = %e, "SSO database step failed");
    Failure::new("unavailable", "db")
}

/// Provider still enabled for this issuer, under a share lock so a
/// concurrent disable or delete waits for this transaction (and then
/// revokes what it created).
async fn lock_provider(conn: &mut sqlx::PgConnection, provider: &Provider) -> Result<(), Failure> {
    let ok: Option<bool> = sqlx::query_scalar(
        "SELECT enabled AND issuer = $2 FROM identity_providers WHERE id = $1 FOR SHARE",
    )
    .bind(provider.id)
    .bind(&provider.issuer)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| db_failure(&e))?;
    if ok != Some(true) {
        return Err(Failure::new("unavailable", "provider_changed"));
    }
    Ok(())
}

async fn sign_in(
    state: &AppState,
    provider: &Provider,
    claims: &IdClaims,
    client: &ClientInfo,
) -> Result<Done, Failure> {
    let mut tx = state.db.begin().await.map_err(|e| db_failure(&e))?;
    lock_provider(&mut tx, provider).await?;
    let linked: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT i.id, u.id, u.email FROM user_identities i JOIN users u ON u.id = i.user_id \
         WHERE i.issuer = $1 AND i.subject = $2 AND i.provider_id = $3 FOR UPDATE OF i",
    )
    .bind(&provider.issuer)
    .bind(&claims.subject)
    .bind(provider.id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    let Some((identity_id, user_id, email)) = linked else {
        info!(provider = %provider.slug, subject = %subject_hint(&claims.subject),
            "SSO sign-in refused: identity not linked to an account");
        return Err(Failure::new("not_linked", "not_linked"));
    };
    let method = AuthMethod::Oidc {
        provider_id: provider.id,
    };
    // An empty jar: the presented session (if any) is not visible on this
    // cross-site navigation (SameSite=Strict), and is not replaced.
    let empty = PrivateCookieJar::new(state.session_key.clone());
    let session = start_session(
        &mut tx,
        state,
        &empty,
        user_id,
        &email,
        method,
        Action::SsoLogin,
        client,
        None,
        Some(serde_json::json!({ "provider": provider.slug })),
    )
    .await
    .map_err(|e| match e {
        StartError::Disabled => Failure::new("account_disabled", "account_disabled"),
        StartError::Changed => Failure::new("not_linked", "account_changed"),
        StartError::Db(e) => db_failure(&e),
    })?;
    sqlx::query("UPDATE user_identities SET last_login_at = NOW() WHERE id = $1")
        .bind(identity_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| db_failure(&e))?;
    tx.commit().await.map_err(|e| db_failure(&e))?;
    info!(user_id, session_id = session.id, provider = %provider.slug, "SSO session created");
    Ok(Done::SignedIn {
        token: session.token,
        method,
    })
}

async fn link(
    state: &AppState,
    provider: &Provider,
    claims: &IdClaims,
    txn: &Transaction,
    client: &ClientInfo,
) -> Result<Done, Failure> {
    let (Some(user_id), Some(session_id)) = (txn.user_id, txn.session_id) else {
        return Err(Failure::new("expired", "link_without_session"));
    };
    let mut tx = state.db.begin().await.map_err(|e| db_failure(&e))?;
    // Serializes concurrent links (and disables) of this account.
    let account: Option<(String, bool)> =
        sqlx::query_as("SELECT email, disabled_at IS NULL FROM users WHERE id = $1 FOR UPDATE")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| db_failure(&e))?;
    let email = match account {
        Some((email, true)) => email,
        Some((_, false)) => return Err(Failure::new("account_disabled", "account_disabled")),
        None => return Err(Failure::new("session_ended", "account_deleted")),
    };
    // The session that started the link must still be valid now.
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_sessions s JOIN users u ON u.id = s.user_id \
          WHERE s.id = $1 AND s.user_id = $2 AND s.revoked_at IS NULL AND s.expires_at > NOW() \
            AND (s.idle_expires_at IS NULL OR s.idle_expires_at > NOW()) \
            AND (u.sessions_valid_after IS NULL OR s.created_at >= u.sessions_valid_after))",
    )
    .bind(session_id)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    if !live {
        return Err(Failure::new("session_ended", "session_ended"));
    }
    lock_provider(&mut tx, provider).await?;
    let owner: Option<i64> = sqlx::query_scalar(
        "SELECT user_id FROM user_identities WHERE issuer = $1 AND subject = $2",
    )
    .bind(&provider.issuer)
    .bind(&claims.subject)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    match owner {
        Some(owner) if owner == user_id => {
            tx.commit().await.map_err(|e| db_failure(&e))?;
            return Ok(Done::Linked);
        }
        Some(_) => return Err(Failure::new("already_linked", "identity_linked_elsewhere")),
        None => {}
    }
    let inserted = sqlx::query(
        "INSERT INTO user_identities (user_id, provider_id, issuer, subject, email_at_link) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(provider.id)
    .bind(&provider.issuer)
    .bind(&claims.subject)
    .bind(claims.email.as_deref())
    .execute(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    if inserted.rows_affected() == 0 {
        // The account already has another identity at this provider (or a
        // concurrent link won).
        return Err(Failure::new("link_conflict", "link_conflict"));
    }
    let actor = audit::Actor {
        user_id: Some(user_id),
        display: Some(email),
        auth_method: Some("session"),
        credential_id: Some(session_id),
    };
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::SsoLink,
            outcome: Outcome::Success,
            actor: &actor,
            client,
            target_type: Some("identity_provider"),
            target_id: Some(provider.id.to_string()),
            details: Some(serde_json::json!({
                "provider": provider.slug,
                "subject_hint": subject_hint(&claims.subject),
            })),
        },
    )
    .await
    .map_err(|e| db_failure(&e))?;
    tx.commit().await.map_err(|e| db_failure(&e))?;
    info!(user_id, provider = %provider.slug, "Identity linked");
    Ok(Done::Linked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_to_accepts_only_plain_same_origin_paths() {
        for ok in [
            "/",
            "/flags",
            "/flags?env=prod&x=1",
            "/projects/3/flags#top",
            "/a%20b",
        ] {
            assert_eq!(safe_return_to(Some(ok)), ok, "{ok}");
        }
        for bad in [
            "https://evil.example",
            "//evil.example",
            "/\\evil.example",
            "\\\\evil.example",
            "/\t/evil.example",
            "/\n/evil.example",
            "/\r/evil.example",
            "/ /evil",
            "/%2fevil.example",
            "/%2F/evil.example",
            "/%5Cevil.example",
            "/%09/evil.example",
            "javascript:alert(1)",
            "flags",
            "",
            "/api/auth/logout",
            "/api",
            "/API/tokens",
            "/./api/auth/logout",
            "/x/../api/tokens",
            "/x/%2e%2e/api/tokens",
            "/%2E/api",
            "/flags/..",
        ] {
            assert_eq!(safe_return_to(Some(bad)), "/", "{bad:?}");
        }
        assert_eq!(safe_return_to(Some(&format!("/{}", "a".repeat(600)))), "/");
        assert_eq!(safe_return_to(None), "/");
    }

    #[test]
    fn pkce_challenge_is_base64url_sha256() {
        // Expected value computed independently:
        // base64.urlsafe_b64encode(hashlib.sha256(v).digest()).rstrip(b"=")
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mJ0z0CBmymp9gLgPHIRCZs7ZqvxaZY"),
            "lP5G1POGHnmO2uTuMgr5oqB_EtZIU7MSqoGUQeFARKs"
        );
        let v = random_b64();
        assert_eq!(v.len(), 43);
        assert_ne!(v, random_b64());
    }

    #[test]
    fn redirect_uri_and_slugs() {
        let public = reqwest::Url::parse("https://flags.example.com/").unwrap();
        assert_eq!(
            redirect_uri(&public, "kanidm"),
            "https://flags.example.com/api/auth/oidc/kanidm/callback"
        );
        assert!(valid_slug("kanidm-prod"));
        for bad in ["", "-x", "Kanidm", "a/b", "a.b", &"x".repeat(33)] {
            assert!(!valid_slug(bad), "{bad}");
        }
        assert_eq!(subject_hint("user-1").len(), 8);
    }

    #[test]
    fn provider_error_codes_are_never_echoed() {
        assert_eq!(safe_error_code(Some("access_denied")), "access_denied");
        assert_eq!(safe_error_code(Some("<script>")), "other");
        assert_eq!(safe_error_code(None), "none");
    }
}
