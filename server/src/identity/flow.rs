//! The Authorization Code flow with PKCE (S256): sign-in, linking an
//! identity, and (M2) re-authentication, an administrator's test sign-in and
//! link invites.
//!
//! ```text
//! GET  /api/auth/oidc/{slug}/start?return_to=/flags         → 303 to the provider
//! POST /api/account/identities/link {provider, password?}    → { authorize_url }
//! POST /api/account/reauthenticate/sso {provider}            → { authorize_url }
//! POST /api/identity-providers/{id}/test-sign-in             → { authorize_url }
//! POST /api/auth/sso-invite/start {code, provider}           → { authorize_url }
//! GET  /api/auth/oidc/{slug}/callback?code&state[&iss]       → 303 back into the dashboard
//! ```
//!
//! **The transaction** (state, nonce, PKCE verifier, return path, start time,
//! intent, the provider's issuer, client id and a hash of its identity rules,
//! and for the account-bound intents the initiating account and session)
//! lives in an encrypted, `HttpOnly`, `SameSite=Lax` cookie that expires
//! after ten minutes. It binds the callback to the browser that started it,
//! works on every replica without a table, and is deleted by the callback
//! whatever the outcome. `state` is compared in constant time before anything
//! is sent to the provider. A completed transaction is recorded by hash in
//! `oidc_consumed_transactions`, so it completes at most once cluster-wide,
//! even if a provider accepted an authorization code twice.
//!
//! **Configuration consistency (M2):** the callback completes only if the
//! provider still has the issuer, client id, preset, subject strategy,
//! tenant or domain rules and algorithms the transaction started with; any
//! change in between ends it ("provider changed").
//!
//! **Mix-up defence:** each provider has its own callback path, the cookie
//! names the provider and issuer it was started for, and when the provider
//! advertises RFC 9207 the `iss` response parameter is required and must
//! equal the issuer (it is checked whenever present).
//!
//! **Identity:** the validated `(issuer, identity key)` is the key, never an
//! email address. The identity key is `sub`, or `<tid>:<oid>` for Entra ID
//! (D-04); the preset's tenant and domain rules apply to every intent.
//! Sign-in finds the account linked to it, or refuses ("not linked").
//! Nothing is linked or created automatically.
//!
//! **Deadline (G9):** the whole callback, provider requests and database work
//! together, ends within [`CALLBACK_DEADLINE`]. Its database phase takes a
//! sign-in admission slot, so a burst of sign-ins cannot take the whole pool.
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

use super::CALLBACK_DEADLINE;
use super::discovery::{DiscoveryError, Metadata};
use super::http::HttpError;
use super::jose::{self, IdClaims, TokenError};
use super::presets::{self, ClaimList, Derived, Preset};
use super::providers::{self, Provider, TokenAuth};
use crate::api::session::{StartError, start_session};
use crate::audit_events::{self as audit, Action, Outcome};
use crate::client_ip::ClientIp;
use crate::sessions::{self, AuthMethod, ClientInfo};
use crate::state::AppState;

/// How long a sign-in or link may take at the provider.
pub(crate) const TRANSACTION_LIFETIME_SECS: i64 = 600;
/// Transaction cookie format. Version 1 (M1b) cookies are refused: a
/// sign-in in progress during the upgrade starts again.
const TXN_VERSION: u8 = 2;
const SECURE_COOKIE: &str = "__Host-cg_oidc";
const PLAIN_COOKIE: &str = "cg_oidc";
/// The claim preview of an administrator's test sign-in (M2).
pub(crate) const TEST_RESULT_COOKIE: &str = "cg_sso_test";
pub(crate) const TEST_RESULT_PATH: &str = "/api/identity-providers";
const MAX_RETURN_TO: usize = 512;
const MAX_CODE_LEN: usize = 4096;
const MAX_STATE_LEN: usize = 256;
const MAX_TOKEN_RESPONSE: usize = 64 * 1024;
const MAX_USERINFO: usize = 32 * 1024;
/// Values shown per list in the claim preview, and their longest length.
const PREVIEW_VALUES: usize = 10;
const PREVIEW_VALUE_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Intent {
    #[serde(rename = "login")]
    Login,
    #[serde(rename = "link")]
    Link,
    /// Prove identity again in the current session (M2).
    #[serde(rename = "reauth")]
    Reauth,
    /// An administrator's test sign-in: claim preview, nothing changes
    /// except the provider's "verified" mark (M2).
    #[serde(rename = "test")]
    Test,
    /// Redeem a single-use link invite: link, then sign in (M2).
    #[serde(rename = "invite")]
    Invite,
}

impl Intent {
    /// Everything except a plain sign-in proves a person is present now:
    /// the provider is asked to authenticate again (`prompt=login`,
    /// `max_age=0`) and `auth_time` must be after the transaction started.
    fn fresh_auth(self) -> bool {
        self != Intent::Login
    }

    fn audit_action(self) -> Action {
        match self {
            Intent::Login => Action::SsoLogin,
            Intent::Link => Action::SsoLink,
            Intent::Reauth => Action::Reauthenticate,
            Intent::Test => Action::IdpTestSignIn,
            Intent::Invite => Action::SsoInviteRedeem,
        }
    }
}

/// The transaction cookie's contents (encrypted by the cookie jar).
#[derive(Serialize, Deserialize)]
pub(crate) struct Transaction {
    /// Format version ([`TXN_VERSION`]).
    v: u8,
    /// Random id; its hash marks the transaction consumed.
    id: String,
    provider_id: i64,
    slug: String,
    issuer: String,
    client_id: String,
    /// [`Provider::binding`] when the transaction started.
    binding: String,
    state: String,
    nonce: String,
    verifier: String,
    return_to: String,
    started: i64,
    intent: Intent,
    /// Account-bound intents: the account and the session that started it
    /// (invites: the invited account, no session).
    user_id: Option<i64>,
    session_id: Option<i64>,
    /// Sign-in: hex SHA-256 of the session cookie this browser presented at
    /// the start, revoked when the new session is created (M1b L-5).
    #[serde(default)]
    replaces: Option<String>,
    /// Invite: hex SHA-256 of the invite code.
    #[serde(default)]
    invite: Option<String>,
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

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.len() > 128 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            s.get(i..i.saturating_add(2))
                .and_then(|b| u8::from_str_radix(b, 16).ok())
        })
        .collect()
}

/// First 8 hex digits of SHA-256(subject), for logs and audit details.
pub(crate) fn subject_hint(subject: &str) -> String {
    hex(Sha256::digest(subject.as_bytes())
        .get(..4)
        .unwrap_or_default())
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
    pub(crate) const fn new(user_code: &'static str, reason: &'static str) -> Self {
        Self { user_code, reason }
    }
}

pub(crate) fn discovery_failure(e: DiscoveryError) -> Failure {
    match e {
        DiscoveryError::Http(HttpError::Busy) => Failure::new("busy", "busy"),
        other => Failure::new("unavailable", other.code()),
    }
}

fn token_failure(e: TokenError) -> Failure {
    match e {
        TokenError::AuthTimeMissing => Failure::new("auth_time_missing", e.code()),
        TokenError::AuthenticationNotFresh => Failure::new("not_fresh", e.code()),
        _ => Failure::new("invalid_response", e.code()),
    }
}

/// What a flow is started for.
pub(crate) struct Begin {
    pub intent: Intent,
    pub return_to: String,
    pub user_id: Option<i64>,
    pub session_id: Option<i64>,
    /// Sign-in: the hash of the session cookie the browser presented.
    pub replaces: Option<Vec<u8>>,
    /// Invite: the hash of the invite code.
    pub invite: Option<Vec<u8>>,
}

impl Begin {
    /// A flow bound to the signed-in account and session.
    pub(crate) fn for_session(
        intent: Intent,
        return_to: &str,
        user_id: i64,
        session_id: i64,
    ) -> Self {
        Self {
            intent,
            return_to: return_to.to_string(),
            user_id: Some(user_id),
            session_id: Some(session_id),
            replaces: None,
            invite: None,
        }
    }
}

/// Builds the authorization URL and the transaction cookie.
pub(crate) fn begin(
    state: &AppState,
    jar: PrivateCookieJar,
    provider: &Provider,
    meta: &Metadata,
    b: Begin,
) -> Result<(PrivateCookieJar, String), Failure> {
    let public = state
        .identity
        .cfg
        .public_url
        .as_ref()
        .ok_or(Failure::new("unavailable", "public_url_unset"))?;
    let txn = Transaction {
        v: TXN_VERSION,
        id: random_b64(),
        provider_id: provider.id,
        slug: provider.slug.clone(),
        issuer: provider.issuer.clone(),
        client_id: provider.client_id.clone(),
        binding: provider.binding(),
        state: random_b64(),
        nonce: random_b64(),
        verifier: random_b64(),
        return_to: b.return_to,
        started: now_secs(),
        intent: b.intent,
        user_id: b.user_id,
        session_id: b.session_id,
        replaces: b.replaces.as_deref().map(hex),
        invite: b.invite.as_deref().map(hex),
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
        if b.intent.fresh_auth() {
            // Must prove control of the identity now, not reuse whoever is
            // signed in to the provider in this browser.
            match provider.preset.fresh_auth() {
                presets::FreshAuth::Required => {
                    q.append_pair("prompt", "login").append_pair("max_age", "0");
                }
                presets::FreshAuth::AccountChooser => {
                    q.append_pair("prompt", "select_account")
                        .append_pair("max_age", "0")
                        .append_pair("claims", r#"{"id_token":{"auth_time":{"essential":true}}}"#);
                }
            }
        }
        // Google's account chooser hint; never a security control (the `hd`
        // claim is checked on every token).
        if provider.preset == Preset::Google
            && let [domain] = provider.allowed_domains.as_slice()
        {
            q.append_pair("hd", domain);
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

pub(crate) fn valid_slug(slug: &str) -> bool {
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
    // The navigation from the sign-in page is same-site, so the browser's
    // session cookie (if any) is visible here, unlike on the callback.
    let replaces = sessions::presented_hash(&state.sessions, &jar);
    let b = Begin {
        intent: Intent::Login,
        return_to: safe_return_to(q.return_to.as_deref()),
        user_id: None,
        session_id: None,
        replaces,
        invite: None,
    };
    match begin(&state, jar, &provider, &meta, b) {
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

/// Where a failed flow sends the browser.
fn failure_target(intent: Intent, code: &str) -> Response {
    match intent {
        Intent::Login | Intent::Invite => login_error(code),
        Intent::Link | Intent::Reauth => link_result("sso_error", code),
        Intent::Test => {
            Redirect::to(&format!("/settings/sso?sso_test_error={code}")).into_response()
        }
    }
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
    if txn.v != TXN_VERSION
        || txn.slug != slug
        || !(0..=TRANSACTION_LIFETIME_SECS).contains(&age)
        || !state_ok
    {
        // Nothing here proves the request came from the transaction's
        // browser and provider, so it is not audited (it costs an attacker
        // nothing to send); it is logged.
        info!(provider = %slug, "SSO callback refused: expired, mismatched or forged state");
        return (jar, failure_target(intent, "expired")).into_response();
    }

    // G9: one end-to-end deadline. Dropping the future on expiry rolls back
    // any open database transaction.
    let result = tokio::time::timeout(CALLBACK_DEADLINE, complete(&state, &txn, &q, &client))
        .await
        .unwrap_or(Err(Failure::new("unavailable", "deadline")));
    let provider_slug = txn.slug.as_str();
    match result {
        Ok(Done::SignedIn { token, method }) => {
            let jar = state
                .sessions
                .clear(jar)
                .add(state.sessions.cookie_for(method, token));
            (jar, Redirect::to(&txn.return_to)).into_response()
        }
        Ok(Done::Linked { rotated }) => {
            // The session that linked is replaced by a new id (privilege
            // change), keeping its kind and expiry.
            let jar = match rotated {
                Some((token, expires_at)) => {
                    jar.add(state.sessions.cookie_until(token, expires_at))
                }
                None => jar,
            };
            (jar, link_result("sso_linked", provider_slug)).into_response()
        }
        Ok(Done::Reauthenticated) => (jar, Redirect::to(&txn.return_to)).into_response(),
        Ok(Done::Tested(mut preview)) => {
            let jar = match fit_preview(&mut preview) {
                Ok(value) => jar.add(
                    Cookie::build((TEST_RESULT_COOKIE, value))
                        .http_only(true)
                        .secure(secure)
                        .same_site(SameSite::Lax)
                        .path(TEST_RESULT_PATH)
                        .max_age(time::Duration::seconds(TRANSACTION_LIFETIME_SECS))
                        .build(),
                ),
                Err(_) => jar,
            };
            (
                jar,
                Redirect::to(&format!("/settings/sso?sso_test={provider_slug}")),
            )
                .into_response()
        }
        Err(f) => {
            let actor_id = if intent == Intent::Login {
                None
            } else {
                txn.user_id
            };
            let outcome = if matches!(
                f.user_code,
                "account_disabled" | "not_linked" | "organization_not_allowed" | "not_admin"
            ) {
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
                    action: intent.audit_action(),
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
            (jar, failure_target(intent, f.user_code)).into_response()
        }
    }
}

/// One list claim in the test preview: its state, count and a few values.
#[derive(Serialize, Deserialize, Debug)]
pub(crate) struct ListPreview {
    pub state: String,
    pub count: usize,
    pub sample: Vec<String>,
}

impl From<&ClaimList> for ListPreview {
    fn from(l: &ClaimList) -> Self {
        Self {
            state: l.state.as_str().to_string(),
            count: l.values.len(),
            sample: l
                .values
                .iter()
                .take(PREVIEW_VALUES)
                .map(|v| sessions::truncate(v, PREVIEW_VALUE_LEN))
                .collect(),
        }
    }
}

/// What an administrator's test sign-in found: only the mapped fields,
/// never the token or the full claim set.
#[derive(Serialize, Deserialize, Debug)]
pub(crate) struct Preview {
    pub provider: String,
    pub preset: String,
    pub issuer: String,
    /// The identity key Checkgate would link (the administrator's own).
    pub identity_key: String,
    pub tenant: Option<String>,
    pub hosted_domain: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
    pub groups: ListPreview,
    pub roles: ListPreview,
    /// `yours`, `another_account` or `none`.
    pub linked: String,
    /// The provider is now verified for enforcement.
    pub verified: bool,
}

/// Largest serialized preview kept in the cookie; encryption and base64
/// add about a third, and browsers drop cookies over 4 KiB (review F12).
const MAX_PREVIEW_JSON: usize = 2400;

/// The preview as JSON, with list samples trimmed until it fits.
fn fit_preview(preview: &mut Preview) -> Result<String, serde_json::Error> {
    loop {
        let json = serde_json::to_string(preview)?;
        if json.len() <= MAX_PREVIEW_JSON {
            return Ok(json);
        }
        let longest = if preview.groups.sample.len() >= preview.roles.sample.len() {
            &mut preview.groups.sample
        } else {
            &mut preview.roles.sample
        };
        if longest.pop().is_none() {
            // Only the bounded scalar fields are left.
            preview.email = None;
            preview.name = None;
            return serde_json::to_string(preview);
        }
    }
}

enum Done {
    SignedIn {
        token: String,
        method: AuthMethod,
    },
    Linked {
        rotated: Option<(String, time::OffsetDateTime)>,
    },
    Reauthenticated,
    Tested(Box<Preview>),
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

    // The provider must still be what the transaction started with: an
    // administrator's change in between (issuer, client, preset, identity
    // key, tenant or domain rules, algorithms) ends the sign-in. A test
    // sign-in may run before the provider is enabled.
    let provider = providers::by_id(&state.db, txn.provider_id)
        .await
        .map_err(|_| Failure::new("unavailable", "db"))?
        .filter(|p| {
            (p.enabled || txn.intent == Intent::Test)
                && p.issuer == txn.issuer
                && p.slug == txn.slug
                && p.client_id == txn.client_id
                && p.binding() == txn.binding
        })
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
        .post_form(
            &meta.token_endpoint,
            &form,
            basic,
            MAX_TOKEN_RESPONSE,
            meta.reach,
        )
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
    // The preset's identity key, tenant and domain rules (M2).
    let derived = presets::derive(&provider.claim_rules(), &claims.subject, &claims.extra)
        .map_err(|e| Failure::new(e.user_code(), e.code()))?;
    if provider.userinfo
        && let (Some(endpoint), Some(access)) = (&meta.userinfo_endpoint, &tokens.access_token)
    {
        apply_userinfo(state, endpoint, access, &mut claims, &meta).await?;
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

    // Database admission: the transaction below waits for a sign-in slot
    // (bounded by the callback deadline), never for the whole pool.
    let _db_slot = state
        .identity
        .db_permit()
        .await
        .ok_or(Failure::new("busy", "db_busy"))?;
    let ctx = Ctx {
        state,
        provider: &provider,
        claims: &claims,
        derived: &derived,
        txn,
        client,
    };
    match txn.intent {
        Intent::Login => sign_in(&ctx).await,
        Intent::Link => link(&ctx).await,
        Intent::Reauth => reauthenticate(&ctx).await,
        Intent::Test => test_result(&ctx).await,
        Intent::Invite => redeem_invite(&ctx).await,
    }
}

/// Everything the final step of a flow needs.
struct Ctx<'a> {
    state: &'a AppState,
    provider: &'a Provider,
    claims: &'a IdClaims,
    derived: &'a Derived,
    txn: &'a Transaction,
    client: &'a ClientInfo,
}

impl Ctx<'_> {
    fn key(&self) -> &str {
        &self.derived.subject_key
    }

    fn strategy(&self) -> &'static str {
        self.provider.subject_strategy.as_str()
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
        .keys(&identity.http, &key, &meta.jwks_uri, meta.reach, false)
        .await
        .map_err(discovery_failure)?;
    let jwk = match jose::select_key(&keys, alg, kid.as_deref()) {
        Ok(k) => k.clone(),
        Err(TokenError::UnknownKey) => {
            // A rotated key: refresh once (rate-limited per provider).
            let keys = identity
                .cache
                .keys(&identity.http, &key, &meta.jwks_uri, meta.reach, true)
                .await
                .map_err(discovery_failure)?;
            jose::select_key(&keys, alg, kid.as_deref())
                .map_err(token_failure)?
                .clone()
        }
        Err(e) => return Err(token_failure(e)),
    };
    let skew = i64::try_from(identity.cfg.clock_skew.as_secs()).unwrap_or(0);
    let issuers = provider.issuer_aliases();
    jose::verify(
        id_token,
        alg,
        &jwk,
        &jose::Expected {
            issuers: &issuers,
            client_id: &provider.client_id,
            nonce: &txn.nonce,
            transaction_started: txn.started,
            now: now_secs(),
            skew,
            authenticated_after: (txn.intent.fresh_auth()
                && provider.preset.fresh_auth() == presets::FreshAuth::Required)
                .then_some(txn.started),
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
    meta: &Metadata,
) -> Result<(), Failure> {
    let resp = state
        .identity
        .http
        .get(endpoint, Some(access_token), MAX_USERINFO, meta.reach)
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
        // Display only: an address from /userinfo never counts as verified
        // (just-in-time accounts need a verified one from the ID token).
        claims.email_verified = false;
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

/// [`lock_provider`], returning the provider as it is now (under the
/// share lock): provisioning and group settings are read from this, never
/// from the copy loaded before the provider round trip. Anything that
/// decides identity must still match the transaction (`binding`).
async fn lock_provider_fresh(
    conn: &mut sqlx::PgConnection,
    provider: &Provider,
) -> Result<Provider, Failure> {
    let row = sqlx::query(&format!(
        "SELECT {} FROM identity_providers WHERE id = $1 FOR SHARE",
        providers::SELECT_COLUMNS
    ))
    .bind(provider.id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| db_failure(&e))?;
    row.as_ref()
        .and_then(Provider::from_row)
        .filter(|p| {
            p.enabled
                && p.issuer == provider.issuer
                && p.client_id == provider.client_id
                && p.binding() == provider.binding()
                && p.groups_claim == provider.groups_claim
                && p.roles_claim == provider.roles_claim
        })
        .ok_or(Failure::new("unavailable", "provider_changed"))
}

fn start_failure(e: StartError) -> Failure {
    match e {
        StartError::Disabled => Failure::new("account_disabled", "account_disabled"),
        StartError::Changed => Failure::new("not_linked", "account_changed"),
        StartError::Db(e) => db_failure(&e),
    }
}

async fn sign_in(c: &Ctx<'_>) -> Result<Done, Failure> {
    let (state, provider) = (c.state, c.provider);
    let mut tx = state.db.begin().await.map_err(|e| db_failure(&e))?;
    // Concurrent first sign-ins of one identity run one after the other, so
    // just-in-time provisioning creates one account (M4). Taken before
    // every other lock.
    super::groups::lock_identity(&mut tx, &provider.issuer, c.key())
        .await
        .map_err(|e| db_failure(&e))?;
    let fresh = lock_provider_fresh(&mut tx, provider).await?;
    let linked: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT i.id, u.id, u.email FROM user_identities i JOIN users u ON u.id = i.user_id \
         WHERE i.issuer = $1 AND i.subject = $2 AND i.provider_id = $3 \
           AND i.subject_strategy = $4 FOR UPDATE OF i",
    )
    .bind(&provider.issuer)
    .bind(c.key())
    .bind(provider.id)
    .bind(c.strategy())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    let (identity_id, user_id, email, provisioned) = match linked {
        Some((identity_id, user_id, email)) => (Some(identity_id), user_id, email, false),
        None => {
            // No account yet. Only an identity is ever matched, never an
            // email address: provisioning creates a new account or nothing.
            let outcome = super::groups::provision(
                &mut tx,
                &fresh,
                c.derived,
                c.claims
                    .email
                    .as_deref()
                    .filter(|_| c.claims.email_verified),
                c.claims.name.as_deref(),
            )
            .await
            .map_err(|e| db_failure(&e))?;
            match outcome {
                Ok((user_id, email)) => (None, user_id, email, true),
                Err(rejection) => {
                    drop(tx);
                    refuse_provisioning(c, rejection).await;
                    return Err(Failure::new("not_linked", rejection.code()));
                }
            }
        }
    };
    let method = AuthMethod::Oidc {
        provider_id: provider.id,
    };
    // The browser's previous session (seen at the start) ends with this
    // sign-in, as with a password sign-in (M1b L-5).
    let replaces = c.txn.replaces.as_deref().and_then(unhex);
    let session = start_session(
        &mut tx,
        state,
        replaces.as_deref(),
        user_id,
        &email,
        method,
        Action::SsoLogin,
        c.client,
        None,
        Some(serde_json::json!({ "provider": provider.slug, "provisioned": provisioned })),
    )
    .await
    .map_err(start_failure)?;
    // M5-2: a token the sign-in policy already refuses stays refused; this
    // sign-in does not make it fresh again.
    crate::auth::expire_refused_tokens(&mut tx, Some(user_id))
        .await
        .map_err(|e| db_failure(&e))?;
    if let Some(identity_id) = identity_id {
        sqlx::query("UPDATE user_identities SET last_login_at = NOW() WHERE id = $1")
            .bind(identity_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| db_failure(&e))?;
    } else {
        sqlx::query(
            "UPDATE user_identities SET last_login_at = NOW() \
             WHERE issuer = $1 AND subject = $2",
        )
        .bind(&provider.issuer)
        .bind(c.key())
        .execute(&mut *tx)
        .await
        .map_err(|e| db_failure(&e))?;
    }
    let actor = audit::Actor {
        user_id: Some(user_id),
        display: Some(email.clone()),
        auth_method: Some(method.as_str()),
        credential_id: Some(session.id),
    };
    if provisioned {
        audit::record(
            &mut tx,
            audit::Event {
                action: Action::SsoProvision,
                outcome: audit::Outcome::Success,
                actor: &actor,
                client: c.client,
                target_type: Some("user"),
                target_id: Some(user_id.to_string()),
                details: Some(serde_json::json!({
                    "provider": provider.slug,
                    "mode": fresh.jit_mode.as_str(),
                    "subject_hint": subject_hint(c.key()),
                })),
            },
        )
        .await
        .map_err(|e| db_failure(&e))?;
    }
    let reconciled = super::groups::reconcile(
        &mut tx,
        &fresh,
        user_id,
        c.derived,
        c.txn.started,
        &actor,
        c.client,
    )
    .await
    .map_err(|e| db_failure(&e))?;
    tx.commit().await.map_err(|e| db_failure(&e))?;
    info!(user_id, session_id = session.id, provider = %provider.slug, provisioned,
        groups_added = reconciled.added.len(), groups_removed = reconciled.removed.len(),
        "SSO session created");
    if !reconciled.removed.is_empty() {
        crate::api::account::signal_recheck(state, user_id).await;
    }
    Ok(Done::SignedIn {
        token: session.token,
        method,
    })
}

/// Records why an identity without an account got none (provisioning off
/// is the default and is not recorded: the sign-in failure event says
/// "not linked").
async fn refuse_provisioning(c: &Ctx<'_>, rejection: super::groups::Rejection) {
    info!(provider = %c.provider.slug, subject = %subject_hint(c.key()), reason = rejection.code(),
        "SSO sign-in refused: identity not linked to an account");
    if rejection == super::groups::Rejection::Off {
        return;
    }
    let actor = audit::Actor {
        user_id: None,
        display: None,
        auth_method: Some("oidc"),
        credential_id: None,
    };
    audit::record_attempt(
        &c.state.db,
        audit::Event {
            action: Action::SsoProvision,
            outcome: audit::Outcome::Denied,
            actor: &actor,
            client: c.client,
            target_type: Some("identity_provider"),
            target_id: Some(c.provider.id.to_string()),
            details: Some(serde_json::json!({
                "provider": c.provider.slug,
                "reason": rejection.code(),
                "subject_hint": subject_hint(c.key()),
            })),
        },
    )
    .await;
}

/// The account and session of an account-bound flow, still valid now.
async fn live_session(
    tx: &mut sqlx::PgConnection,
    txn: &Transaction,
) -> Result<(i64, i64, String), Failure> {
    let (Some(user_id), Some(session_id)) = (txn.user_id, txn.session_id) else {
        return Err(Failure::new("expired", "flow_without_session"));
    };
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
    Ok((user_id, session_id, email))
}

async fn link(c: &Ctx<'_>) -> Result<Done, Failure> {
    let (state, provider) = (c.state, c.provider);
    let mut tx = state.db.begin().await.map_err(|e| db_failure(&e))?;
    let (user_id, session_id, email) = live_session(&mut tx, c.txn).await?;
    lock_provider(&mut tx, provider).await?;
    let owner: Option<i64> = sqlx::query_scalar(
        "SELECT user_id FROM user_identities WHERE issuer = $1 AND subject = $2",
    )
    .bind(&provider.issuer)
    .bind(c.key())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    match owner {
        Some(owner) if owner == user_id => {
            tx.commit().await.map_err(|e| db_failure(&e))?;
            return Ok(Done::Linked { rotated: None });
        }
        Some(_) => return Err(Failure::new("already_linked", "identity_linked_elsewhere")),
        None => {}
    }
    let inserted = sqlx::query(
        "INSERT INTO user_identities \
             (user_id, provider_id, issuer, subject, email_at_link, subject_strategy) \
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(provider.id)
    .bind(&provider.issuer)
    .bind(c.key())
    .bind(c.claims.email.as_deref())
    .bind(c.strategy())
    .execute(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    if inserted.rows_affected() == 0 {
        // The account already has another identity at this provider (or a
        // concurrent link won).
        return Err(Failure::new("link_conflict", "link_conflict"));
    }
    // A new sign-in method is a privilege change: the linking session gets
    // a new id (M1b deviation 04 §3, resolved in M2).
    let rotated = sessions::rotate(&mut tx, user_id, session_id, c.client)
        .await
        .map_err(|e| db_failure(&e))?
        .ok_or(Failure::new("session_ended", "session_ended"))?;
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
            client: c.client,
            target_type: Some("identity_provider"),
            target_id: Some(provider.id.to_string()),
            details: Some(serde_json::json!({
                "provider": provider.slug,
                "subject_hint": subject_hint(c.key()),
                "session_rotated_to": rotated.0.id,
            })),
        },
    )
    .await
    .map_err(|e| db_failure(&e))?;
    tx.commit().await.map_err(|e| db_failure(&e))?;
    info!(user_id, provider = %provider.slug, "Identity linked");
    Ok(Done::Linked {
        rotated: Some((rotated.0.token, rotated.1)),
    })
}

async fn reauthenticate(c: &Ctx<'_>) -> Result<Done, Failure> {
    let (state, provider) = (c.state, c.provider);
    let mut tx = state.db.begin().await.map_err(|e| db_failure(&e))?;
    let (user_id, session_id, email) = live_session(&mut tx, c.txn).await?;
    lock_provider(&mut tx, provider).await?;
    // Only the account's own linked identity proves it is the same person.
    let owner: Option<i64> = sqlx::query_scalar(
        "SELECT user_id FROM user_identities \
         WHERE issuer = $1 AND subject = $2 AND provider_id = $3 AND subject_strategy = $4",
    )
    .bind(&provider.issuer)
    .bind(c.key())
    .bind(provider.id)
    .bind(c.strategy())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    if owner != Some(user_id) {
        return Err(Failure::new("not_linked", "reauth_other_identity"));
    }
    // Google cannot be asked for a new sign-in: only an `auth_time` from
    // this flow proves one (review F4). Without it, nothing counts as
    // recent.
    if provider.preset.fresh_auth() == presets::FreshAuth::AccountChooser {
        let skew = i64::try_from(state.identity.cfg.clock_skew.as_secs()).unwrap_or(0);
        let fresh = c
            .claims
            .auth_time
            .is_some_and(|t| t >= c.txn.started.saturating_sub(skew));
        if !fresh {
            return Err(Failure::new("not_fresh", "reauth_not_fresh"));
        }
    }
    sqlx::query(
        "UPDATE user_sessions SET reauthenticated_at = NOW() WHERE id = $1 AND user_id = $2",
    )
    .bind(session_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    let actor = audit::Actor {
        user_id: Some(user_id),
        display: Some(email),
        auth_method: Some("session"),
        credential_id: Some(session_id),
    };
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::Reauthenticate,
            outcome: Outcome::Success,
            actor: &actor,
            client: c.client,
            target_type: Some("session"),
            target_id: Some(session_id.to_string()),
            details: Some(serde_json::json!({ "method": "sso", "provider": provider.slug })),
        },
    )
    .await
    .map_err(|e| db_failure(&e))?;
    tx.commit().await.map_err(|e| db_failure(&e))?;
    Ok(Done::Reauthenticated)
}

async fn test_result(c: &Ctx<'_>) -> Result<Done, Failure> {
    let (state, provider) = (c.state, c.provider);
    let mut tx = state.db.begin().await.map_err(|e| db_failure(&e))?;
    let (user_id, session_id, email) = live_session(&mut tx, c.txn).await?;
    let admin: bool = sqlx::query_scalar("SELECT role = 'admin' FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| db_failure(&e))?;
    if !admin {
        return Err(Failure::new("not_admin", "not_admin"));
    }
    let owner: Option<i64> = sqlx::query_scalar(
        "SELECT user_id FROM user_identities WHERE issuer = $1 AND subject = $2",
    )
    .bind(&provider.issuer)
    .bind(c.key())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    let linked = match owner {
        Some(o) if o == user_id => "yours",
        Some(_) => "another_account",
        None => "none",
    };
    // Verified only if nothing changed since the provider was loaded.
    let verified = sqlx::query(
        "UPDATE identity_providers SET verified_at = GREATEST(NOW(), updated_at) \
         WHERE id = $1 AND updated_at = $2",
    )
    .bind(provider.id)
    .bind(provider.updated_at)
    .execute(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?
    .rows_affected()
        > 0;
    let preview = Preview {
        provider: provider.slug.clone(),
        preset: provider.preset.as_str().to_string(),
        issuer: provider.issuer.clone(),
        identity_key: c.derived.subject_key.clone(),
        tenant: c.derived.tenant.clone(),
        hosted_domain: c.derived.hosted_domain.clone(),
        email: c.claims.email.clone(),
        name: c.claims.name.clone(),
        groups: ListPreview::from(&c.derived.groups),
        roles: ListPreview::from(&c.derived.roles),
        linked: linked.to_string(),
        verified,
    };
    let actor = audit::Actor {
        user_id: Some(user_id),
        display: Some(email),
        auth_method: Some("session"),
        credential_id: Some(session_id),
    };
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::IdpTestSignIn,
            outcome: Outcome::Success,
            actor: &actor,
            client: c.client,
            target_type: Some("identity_provider"),
            target_id: Some(provider.id.to_string()),
            details: Some(serde_json::json!({
                "provider": provider.slug,
                "verified": verified,
                "groups": c.derived.groups.state.as_str(),
                "roles": c.derived.roles.state.as_str(),
            })),
        },
    )
    .await
    .map_err(|e| db_failure(&e))?;
    tx.commit().await.map_err(|e| db_failure(&e))?;
    info!(user_id, provider = %provider.slug, verified, "Test sign-in completed");
    Ok(Done::Tested(Box::new(preview)))
}

async fn redeem_invite(c: &Ctx<'_>) -> Result<Done, Failure> {
    let (state, provider) = (c.state, c.provider);
    let (Some(user_id), Some(invite)) = (c.txn.user_id, c.txn.invite.as_deref().and_then(unhex))
    else {
        return Err(Failure::new("invite_invalid", "invite_missing"));
    };
    let mut tx = state.db.begin().await.map_err(|e| db_failure(&e))?;
    // Lock order: the account, then its invite (as create_invite does).
    let account: Option<bool> =
        sqlx::query_scalar("SELECT disabled_at IS NULL FROM users WHERE id = $1 FOR UPDATE")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| db_failure(&e))?;
    match account {
        Some(true) => {}
        Some(false) => return Err(Failure::new("account_disabled", "account_disabled")),
        None => return Err(Failure::new("invite_invalid", "account_deleted")),
    }
    // (owner, usable, a recovery invite, its request approved, still vouched
    // for by enabled administrators)
    let row: Option<(i64, bool, bool, bool, bool)> = sqlx::query_as(concat!(
        "SELECT i.user_id, i.used_at IS NULL AND i.expires_at > NOW(), \
                i.recovery_request_id IS NOT NULL, \
                COALESCE((SELECT r.outcome = 'approved' FROM sso_recovery_requests r \
                           WHERE r.id = i.recovery_request_id), false), ",
        super::policy::invite_vouched_sql!(),
        " FROM sso_link_invites i WHERE i.token_hash = $1 FOR UPDATE OF i"
    ))
    .bind(&invite)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    let Some((owner, true, recovery, approved, vouched)) = row else {
        return Err(Failure::new("invite_invalid", "invite_used_or_expired"));
    };
    if owner != user_id {
        return Err(Failure::new("invite_invalid", "invite_used_or_expired"));
    }
    // The administrator who issued the invite (and, for a recovery, the
    // requester and approver) must still be enabled administrators (M8).
    if !vouched {
        return Err(Failure::new("invite_invalid", "invite_issuer_not_admin"));
    }
    // An administrator's (or emergency administrator's) sign-in is only
    // recovered with a second administrator's approval (M4): a recovery
    // invite needs its request approved, and an ordinary invite made before
    // the account became privileged is refused.
    if recovery && !approved {
        return Err(Failure::new("invite_invalid", "recovery_not_approved"));
    }
    if !recovery
        && super::policy::is_privileged(&mut tx, user_id)
            .await
            .map_err(|e| db_failure(&e))?
    {
        return Err(Failure::new("invite_invalid", "recovery_not_approved"));
    }
    lock_provider(&mut tx, provider).await?;
    let owner: Option<i64> = sqlx::query_scalar(
        "SELECT user_id FROM user_identities WHERE issuer = $1 AND subject = $2",
    )
    .bind(&provider.issuer)
    .bind(c.key())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    let mut replaced = false;
    match owner {
        Some(o) if o != user_id => {
            return Err(Failure::new("already_linked", "identity_linked_elsewhere"));
        }
        Some(_) => {}
        None => {
            // An administrator vouched for this person: an identity the
            // account already has at this provider (for example one that was
            // recreated at the provider) is replaced, its sessions end, and
            // the audit event says so (review F3).
            let old: Option<i64> = sqlx::query_scalar(
                "DELETE FROM user_identities WHERE user_id = $1 AND provider_id = $2 RETURNING id",
            )
            .bind(user_id)
            .bind(provider.id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| db_failure(&e))?;
            if old.is_some() {
                replaced = true;
                sqlx::query(
                    "UPDATE user_sessions SET revoked_at = NOW(), revoked_reason = $3 \
                     WHERE user_id = $1 AND provider_id = $2 AND revoked_at IS NULL",
                )
                .bind(user_id)
                .bind(provider.id)
                .bind(sessions::RevokeReason::IdentityUnlinked.as_str())
                .execute(&mut *tx)
                .await
                .map_err(|e| db_failure(&e))?;
            }
            let inserted = sqlx::query(
                "INSERT INTO user_identities \
                     (user_id, provider_id, issuer, subject, email_at_link, subject_strategy, \
                      via_invite) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
            )
            .bind(user_id)
            .bind(provider.id)
            .bind(&provider.issuer)
            .bind(c.key())
            .bind(c.claims.email.as_deref())
            .bind(c.strategy())
            // Linked on one administrator's word only (not an approved
            // recovery): unlinked again if the account becomes privileged.
            .bind(!recovery)
            .execute(&mut *tx)
            .await
            .map_err(|e| db_failure(&e))?;
            if inserted.rows_affected() == 0 {
                return Err(Failure::new("link_conflict", "link_conflict"));
            }
        }
    }
    sqlx::query("UPDATE sso_link_invites SET used_at = NOW() WHERE token_hash = $1")
        .bind(&invite)
        .execute(&mut *tx)
        .await
        .map_err(|e| db_failure(&e))?;
    let email: Option<String> = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| db_failure(&e))?;
    let email = email.ok_or(Failure::new("invite_invalid", "account_deleted"))?;
    let method = AuthMethod::Oidc {
        provider_id: provider.id,
    };
    let replaces = c.txn.replaces.as_deref().and_then(unhex);
    let session = start_session(
        &mut tx,
        state,
        replaces.as_deref(),
        user_id,
        &email,
        method,
        Action::SsoInviteRedeem,
        c.client,
        None,
        Some(serde_json::json!({
            "provider": provider.slug,
            "subject_hint": subject_hint(c.key()),
            "replaced_identity": replaced,
        })),
    )
    .await
    .map_err(start_failure)?;
    // M5-2: a token the sign-in policy already refuses stays refused; this
    // sign-in does not make it fresh again.
    crate::auth::expire_refused_tokens(&mut tx, Some(user_id))
        .await
        .map_err(|e| db_failure(&e))?;
    sqlx::query(
        "UPDATE user_identities SET last_login_at = NOW() WHERE issuer = $1 AND subject = $2",
    )
    .bind(&provider.issuer)
    .bind(c.key())
    .execute(&mut *tx)
    .await
    .map_err(|e| db_failure(&e))?;
    let fresh = lock_provider_fresh(&mut tx, provider).await?;
    let actor = audit::Actor {
        user_id: Some(user_id),
        display: Some(email.clone()),
        auth_method: Some(method.as_str()),
        credential_id: Some(session.id),
    };
    let reconciled = super::groups::reconcile(
        &mut tx,
        &fresh,
        user_id,
        c.derived,
        c.txn.started,
        &actor,
        c.client,
    )
    .await
    .map_err(|e| db_failure(&e))?;
    tx.commit().await.map_err(|e| db_failure(&e))?;
    if replaced || !reconciled.removed.is_empty() {
        // Streams of the replaced identity's sessions close on every
        // instance now, not at the next periodic recheck.
        crate::api::account::signal_recheck(state, user_id).await;
    }
    info!(user_id, provider = %provider.slug, replaced, "Link invite redeemed");
    Ok(Done::SignedIn {
        token: session.token,
        method,
    })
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
    fn worst_case_preview_fits_a_cookie() {
        let list = || ListPreview {
            state: "present".into(),
            count: 200,
            sample: (0..PREVIEW_VALUES)
                .map(|i| format!("{i}{}", "\"".repeat(63)))
                .collect(),
        };
        let mut p = Preview {
            provider: "x".repeat(32),
            preset: "generic".into(),
            issuer: "https://".to_string() + &"i".repeat(504),
            identity_key: "s".repeat(255),
            tenant: Some("t".repeat(36)),
            hosted_domain: Some("d".repeat(253)),
            email: Some("e".repeat(320)),
            name: Some("n".repeat(200)),
            groups: list(),
            roles: list(),
            linked: "another_account".into(),
            verified: true,
        };
        let json = fit_preview(&mut p).unwrap();
        assert!(json.len() <= MAX_PREVIEW_JSON, "{}", json.len());
    }

    #[test]
    fn hex_round_trip_and_bounds() {
        let h = Sha256::digest(b"x");
        assert_eq!(unhex(&hex(&h)).unwrap(), h.to_vec());
        assert!(unhex("abc").is_none());
        assert!(unhex("zz").is_none());
        assert!(unhex(&"a".repeat(130)).is_none());
    }

    #[test]
    fn only_plain_sign_in_skips_fresh_authentication() {
        assert!(!Intent::Login.fresh_auth());
        for i in [Intent::Link, Intent::Reauth, Intent::Test, Intent::Invite] {
            assert!(i.fresh_auth(), "{i:?}");
        }
    }

    #[test]
    fn provider_error_codes_are_never_echoed() {
        assert_eq!(safe_error_code(Some("access_denied")), "access_denied");
        assert_eq!(safe_error_code(Some("<script>")), "other");
        assert_eq!(safe_error_code(None), "none");
    }
}
