//! Identity provider management (workspace administrators) and the public
//! list of sign-in buttons.
//!
//! - `GET    /api/identity-providers`            list (admin)
//! - `POST   /api/identity-providers`            create (admin, write)
//! - `PATCH  /api/identity-providers/{id}`       update (admin, write)
//! - `DELETE /api/identity-providers/{id}`       delete (admin, write)
//! - `POST   /api/identity-providers/{id}/test`  connection test (admin, write)
//! - `GET    /api/identity-providers/presets`    preset catalogue (admin)
//! - `GET    /api/auth/providers`                enabled providers: slug and name (public)
//!
//! The client secret is write-only: no response ever contains it, only
//! `has_client_secret`. The connection test reports one plain result per
//! check (never a response body), at most one test every few seconds per
//! provider, and every change and test is audited.
//!
//! M2: creating, changing and deleting a provider needs a dashboard session
//! with a recent sign-in ([`super::policy::require_recent_admin`]), not a
//! token. A preset ([`super::presets`]) checks the issuer's shape, limits
//! the algorithms, and fills defaults. What decides whose identity a token
//! proves (issuer, preset, identity key, and the client id unless the key is
//! Entra's tenant-wide `tid:oid`) cannot change while accounts are linked:
//! an identity is never silently rebound.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tracing::{error, info, warn};

use super::discovery::{self, DiscoveryError};
use super::http::HttpError;
use super::jose;
use super::presets::{self, Preset, SubjectStrategy};
use super::providers::{self, Provider, SecretSource, TokenAuth};
use super::secrets;
use crate::api::account::signal_recheck;
use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, get_session_claims};
use crate::client_ip::ClientIp;
use crate::sessions::{ClientInfo, RevokeReason};
use crate::state::AppState;

/// Providers per workspace.
const MAX_PROVIDERS: i64 = 20;
const MAX_SCOPES: usize = 20;

type ApiError = (StatusCode, Json<serde_json::Value>);

fn fail(status: StatusCode, msg: impl Into<String>) -> ApiError {
    (status, Json(serde_json::json!({ "error": msg.into() })))
}

fn invalid(msg: impl Into<String>) -> ApiError {
    fail(StatusCode::UNPROCESSABLE_ENTITY, msg)
}

fn internal(what: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| {
        error!(error = %e, "{what}");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.")
    }
}

fn admin_of(ctx: &AuthContext) -> Result<crate::auth::SessionClaims, ApiError> {
    get_session_claims(ctx)
        .filter(crate::authz::is_workspace_admin)
        .ok_or_else(|| {
            fail(
                StatusCode::FORBIDDEN,
                "Only workspace administrators can manage sign-in providers.",
            )
        })
}

fn actor_of(ctx: &AuthContext, claims: &crate::auth::SessionClaims) -> audit::Actor {
    audit::Actor::from_ctx(ctx, claims)
}

#[derive(Serialize)]
pub struct ProviderView {
    id: i64,
    slug: String,
    display_name: String,
    preset: &'static str,
    preset_label: &'static str,
    /// `verified` (real provider in CI), `unverified` (simulated only) or
    /// `standard` (generic OpenID Connect).
    compatibility: &'static str,
    subject_strategy: &'static str,
    tenant_id: Option<String>,
    allowed_domains: Vec<String>,
    groups_claim: Option<String>,
    roles_claim: Option<String>,
    /// A test sign-in succeeded since the last change.
    verified: bool,
    verified_at: Option<String>,
    issuer: String,
    client_id: String,
    secret_source: &'static str,
    has_client_secret: bool,
    /// For `secret_source = env`: the variable to set on every server.
    secret_env_var: Option<String>,
    /// For `secret_source = env`: the variable pinning the issuer the secret
    /// may be sent to (must equal `issuer`).
    secret_env_issuer_var: Option<String>,
    token_auth_method: &'static str,
    scopes: Vec<String>,
    signing_algs: Vec<&'static str>,
    userinfo: bool,
    enabled: bool,
    /// The callback URL to register at the provider (needs
    /// `CHECKGATE_PUBLIC_URL`).
    redirect_uri: Option<String>,
    linked_identities: i64,
    updated_at: String,
}

fn view(state: &AppState, p: &Provider, linked: i64) -> ProviderView {
    ProviderView {
        id: p.id,
        slug: p.slug.clone(),
        display_name: p.display_name.clone(),
        preset: p.preset.as_str(),
        preset_label: p.preset.label(),
        compatibility: p.preset.verification().as_str(),
        subject_strategy: p.subject_strategy.as_str(),
        tenant_id: p.tenant_id.clone(),
        allowed_domains: p.allowed_domains.clone(),
        groups_claim: p.groups_claim.clone(),
        roles_claim: p.roles_claim.clone(),
        verified: p.verified(),
        verified_at: p.verified_at.and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        }),
        issuer: p.issuer.clone(),
        client_id: p.client_id.clone(),
        secret_source: p.secret_source.as_str(),
        has_client_secret: p.has_client_secret(),
        secret_env_var: (p.secret_source == SecretSource::Env).then(|| p.env_secret_name()),
        secret_env_issuer_var: (p.secret_source == SecretSource::Env)
            .then(|| providers::env_issuer_name(&p.slug)),
        token_auth_method: p.token_auth.as_str(),
        scopes: p.scopes.clone(),
        signing_algs: p.signing_algs.iter().map(|a| jose::alg_name(*a)).collect(),
        userinfo: p.userinfo,
        enabled: p.enabled,
        redirect_uri: state
            .identity
            .cfg
            .public_url
            .as_ref()
            .map(|u| super::flow::redirect_uri(u, &p.slug)),
        linked_identities: linked,
        updated_at: p
            .updated_at
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    }
}

/// `GET /api/auth/providers`: sign-in buttons. Public.
pub async fn public_list(State(state): State<AppState>) -> Json<serde_json::Value> {
    let list = providers::enabled_list(&state.db)
        .await
        .unwrap_or_else(|e| {
            warn!(error = %e, "Failed to list sign-in providers");
            Vec::new()
        });
    Json(serde_json::Value::Array(
        list.into_iter()
            .map(|(slug, name)| serde_json::json!({ "slug": slug, "name": name }))
            .collect(),
    ))
}

pub async fn list(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Vec<ProviderView>>, ApiError> {
    admin_of(&ctx)?;
    let rows = sqlx::query(&format!(
        "SELECT {}, (SELECT count(*) FROM user_identities i WHERE i.provider_id = p.id) AS linked \
         FROM identity_providers p ORDER BY p.display_name, p.id",
        providers::SELECT_COLUMNS
            .split(", ")
            .map(|c| format!("p.{}", c.trim()))
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list identity providers"))?;
    Ok(Json(
        rows.iter()
            .filter_map(|r| {
                let p = Provider::from_row(r)?;
                Some(view(&state, &p, r.get("linked")))
            })
            .collect(),
    ))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ProviderInput {
    slug: Option<String>,
    display_name: Option<String>,
    /// `generic` (default), `kanidm`, `keycloak`, `entra`, `okta`, `google`.
    preset: Option<String>,
    /// `sub`, or `tid_oid` (Entra ID only, its default).
    subject_strategy: Option<String>,
    /// Google: the Workspace domains (`hd`) allowed to sign in.
    allowed_domains: Option<Vec<String>>,
    /// Dotted claim paths; `""` clears. Extracted for the preview and M4.
    groups_claim: Option<String>,
    roles_claim: Option<String>,
    issuer: Option<String>,
    client_id: Option<String>,
    /// Write-only. `""` removes a stored secret.
    client_secret: Option<String>,
    secret_source: Option<String>,
    token_auth_method: Option<String>,
    scopes: Option<Vec<String>>,
    signing_algs: Option<Vec<String>>,
    userinfo: Option<bool>,
    enabled: Option<bool>,
}

fn printable(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

fn check_slug(slug: &str) -> Result<(), ApiError> {
    let ok = (1..=32).contains(&slug.len())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-');
    if ok {
        Ok(())
    } else {
        Err(invalid(
            "The short name must be 1 to 32 lowercase letters, digits or hyphens, not starting with a hyphen. It appears in the callback URL.",
        ))
    }
}

fn check_display_name(name: &str) -> Result<String, ApiError> {
    let t = name.trim();
    if t.is_empty() || t.chars().count() > 64 || !printable(t) {
        return Err(invalid("The button label must be 1 to 64 characters."));
    }
    Ok(t.to_string())
}

fn check_issuer(state: &AppState, issuer: &str) -> Result<String, ApiError> {
    let issuer = discovery::normalize_issuer(issuer);
    let url = reqwest::Url::parse(&issuer).map_err(|_| {
        invalid(
            "The issuer must be a URL, such as https://idm.example.com/oauth2/openid/checkgate.",
        )
    })?;
    let scheme_ok = url.scheme() == "https"
        || (url.scheme() == "http" && state.identity.cfg.allow_insecure_http);
    if !scheme_ok {
        return Err(invalid("The issuer must start with https://."));
    }
    if issuer.len() > 512
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "The issuer must be a plain URL without credentials, a query or a fragment.",
        ));
    }
    if let Err(e) = state
        .identity
        .http
        .check_url(&url, super::http::Reach::Configured)
    {
        return Err(invalid(match e {
            HttpError::Refused => {
                "Checkgate does not connect to that address (link-local, cloud metadata, or a private network while OIDC_ALLOW_PRIVATE_ISSUERS=false)."
            }
            _ => "The issuer URL is not allowed.",
        }));
    }
    Ok(issuer)
}

fn check_client_id(id: &str) -> Result<String, ApiError> {
    let t = id.trim();
    if t.is_empty() || t.len() > 256 || !printable(t) {
        return Err(invalid("The client ID must be 1 to 256 characters."));
    }
    Ok(t.to_string())
}

fn check_scopes(scopes: &[String]) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = Vec::new();
    for s in scopes {
        let s = s.trim();
        if s.is_empty() {
            continue;
        }
        // RFC 6749 §3.3 scope-token characters.
        if s.len() > 64
            || !s
                .bytes()
                .all(|b| b == 0x21 || (0x23..=0x5b).contains(&b) || (0x5d..=0x7e).contains(&b))
        {
            return Err(invalid(format!("{s:?} is not a valid scope.")));
        }
        if !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    }
    if !out.iter().any(|s| s == "openid") {
        out.insert(0, "openid".to_string());
    }
    if out.len() > MAX_SCOPES {
        return Err(invalid("Too many scopes (at most 20)."));
    }
    Ok(out)
}

fn check_algs(algs: &[String]) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = Vec::new();
    for a in algs {
        if jose::parse_alg(a).is_none() {
            return Err(invalid(format!(
                "{a:?} is not an allowed signing algorithm. Allowed: {}. Symmetric (HS256) and unsigned tokens are never accepted.",
                jose::SUPPORTED_ALGS.join(", ")
            )));
        }
        if !out.contains(a) {
            out.push(a.clone());
        }
    }
    if out.is_empty() {
        return Err(invalid("Allow at least one signing algorithm."));
    }
    Ok(out)
}

fn check_secret(s: &str) -> Result<(), ApiError> {
    if s.len() > secrets::MAX_SECRET_LEN || !printable(s) {
        return Err(invalid(
            "The client secret must be at most 1024 printable characters.",
        ));
    }
    Ok(())
}

fn parse_preset(s: Option<&str>, current: Preset) -> Result<Preset, ApiError> {
    match s {
        None => Ok(current),
        Some(p) => Preset::parse(p).ok_or_else(|| {
            invalid("preset must be one of generic, kanidm, keycloak, entra, okta, google.")
        }),
    }
}

/// The issuer's shape for the preset; the Entra tenant from it.
fn check_preset_issuer(
    state: &AppState,
    preset: Preset,
    issuer: &str,
    client_id: &str,
) -> Result<Option<String>, ApiError> {
    let url = reqwest::Url::parse(issuer).map_err(|_| invalid("The issuer must be a URL."))?;
    // Only local development and tests (insecure HTTP allowed) may stand a
    // simulated provider in for a SaaS host.
    preset
        .check_issuer(&url, client_id, !state.identity.cfg.allow_insecure_http)
        .map_err(invalid)
}

fn check_preset_algs(preset: Preset, algs: &[String]) -> Result<(), ApiError> {
    if let Some(bad) = algs
        .iter()
        .find(|a| !preset.allowed_algs().contains(&a.as_str()))
    {
        return Err(invalid(format!(
            "{} signs ID tokens with {}; {bad} is not allowed for it.",
            preset.label(),
            preset.allowed_algs().join(", ")
        )));
    }
    Ok(())
}

fn check_strategy(
    preset: Preset,
    s: Option<&str>,
    current: SubjectStrategy,
) -> Result<SubjectStrategy, ApiError> {
    let strategy = match s {
        None => current,
        Some(v) => SubjectStrategy::parse(v)
            .ok_or_else(|| invalid("subject_strategy must be sub or tid_oid."))?,
    };
    if !preset.allows_strategy(strategy) {
        return Err(invalid(
            "The tenant-and-object-ID identity (tid_oid) is only for Microsoft Entra ID.",
        ));
    }
    Ok(strategy)
}

fn check_domains(preset: Preset, domains: &[String]) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = Vec::new();
    for d in domains {
        let n = presets::normalize_domain(d)
            .ok_or_else(|| invalid(format!("{d:?} is not a domain name.")))?;
        if !out.contains(&n) {
            out.push(n);
        }
    }
    if out.len() > presets::MAX_ALLOWED_DOMAINS {
        return Err(invalid("At most 20 domains."));
    }
    match preset {
        Preset::Google if out.is_empty() => Err(invalid(
            "Enter at least one Google Workspace domain: without one, any Google account could be linked.",
        )),
        Preset::Google => Ok(out),
        _ if out.is_empty() => Ok(out),
        _ => Err(invalid("Allowed domains apply to Google Workspace only.")),
    }
}

fn check_claim(input: Option<&str>, current: Option<String>) -> Result<Option<String>, ApiError> {
    match input.map(str::trim) {
        None => Ok(current),
        Some("") => Ok(None),
        Some(path) if presets::valid_claim_path(path) => Ok(Some(path.to_string())),
        Some(_) => Err(invalid(
            "A claim path is a claim name or a dotted path such as realm_access.roles (letters, digits, _ - : /).",
        )),
    }
}

/// `settings` JSON for a provider.
fn settings_json(
    userinfo: bool,
    tenant: Option<&str>,
    domains: &[String],
    groups: Option<&str>,
    roles: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "userinfo": userinfo,
        "tenant_id": tenant,
        "allowed_domains": domains,
        "groups_claim": groups,
        "roles_claim": roles,
    })
}

/// While single sign-on is required, the last enabled verified provider
/// cannot be disabled or deleted (people other than emergency
/// administrators would be locked out). Takes the policy lock.
async fn protect_last_provider(
    conn: &mut sqlx::PgConnection,
    state: &AppState,
    provider_id: i64,
) -> Result<(), ApiError> {
    let policy = super::policy::lock_update(conn)
        .await
        .map_err(internal("Failed to lock the sign-in policy"))?;
    check_last_provider(conn, state, provider_id, &policy).await
}

/// [`protect_last_provider`] with the policy already locked by the caller.
async fn check_last_provider(
    conn: &mut sqlx::PgConnection,
    state: &AppState,
    provider_id: i64,
    policy: &super::policy::Policy,
) -> Result<(), ApiError> {
    if !policy.required() {
        return Ok(());
    }
    let rows = sqlx::query(&format!(
        "SELECT {} FROM identity_providers WHERE enabled AND id <> $1",
        providers::SELECT_COLUMNS
    ))
    .bind(provider_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(internal("Failed to list providers"))?;
    let others = rows
        .iter()
        .filter_map(Provider::from_row)
        .any(|p| p.verified() && p.client_secret(&state.identity.cfg).is_ok());
    if others {
        Ok(())
    } else {
        Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "This is the last verified sign-in provider while single sign-on is required. Turn enforcement off first, or verify another provider.",
                "code": "last_sso_provider",
            })),
        ))
    }
}

/// `GET /api/identity-providers/presets`: what the dashboard's provider
/// cards show.
pub async fn presets_list(ctx: AuthContext) -> Result<Json<serde_json::Value>, ApiError> {
    admin_of(&ctx)?;
    Ok(Json(serde_json::Value::Array(
        Preset::ALL
            .iter()
            .map(|p| {
                let d = p.defaults();
                serde_json::json!({
                    "preset": p.as_str(),
                    "label": p.label(),
                    "compatibility": p.verification().as_str(),
                    "scopes": d.scopes,
                    "signing_algs": d.algs,
                    "allowed_algs": p.allowed_algs(),
                    "token_auth_method": d.token_auth.as_str(),
                    "subject_strategy": d.subject.as_str(),
                    "userinfo": d.userinfo,
                    "groups_claim": d.groups_claim,
                    "roles_claim": d.roles_claim,
                    "tenant_label": p.tenant_label(),
                    "public_only": p.public_only(),
                })
            })
            .collect(),
    )))
}

/// Conditions for an enabled provider. Returns a plain reason if unmet.
fn enable_blocker(state: &AppState, p: &Provider) -> Option<String> {
    if state.identity.cfg.public_url.is_none() {
        return Some(
            "Set CHECKGATE_PUBLIC_URL on every server (the address people use to open Checkgate) before enabling single sign-on.".to_string(),
        );
    }
    if let Err(why) = p.client_secret(&state.identity.cfg) {
        return Some(format!("The client secret is not available: {why}."));
    }
    None
}

fn unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.is_unique_violation())
}

async fn load_locked(
    conn: &mut sqlx::PgConnection,
    id: i64,
) -> Result<Option<Provider>, sqlx::Error> {
    let row = sqlx::query(&format!(
        "SELECT {} FROM identity_providers WHERE id = $1 FOR UPDATE",
        providers::SELECT_COLUMNS
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.as_ref().and_then(Provider::from_row))
}

/// Revokes the live sessions of `provider_id`; returns the affected accounts.
async fn revoke_provider_sessions(
    conn: &mut sqlx::PgConnection,
    provider_id: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH ended AS (UPDATE user_sessions SET revoked_at = NOW(), revoked_reason = $2 \
           WHERE provider_id = $1 AND revoked_at IS NULL RETURNING user_id) \
         SELECT DISTINCT user_id FROM ended",
    )
    .bind(provider_id)
    .bind(RevokeReason::ProviderRemoved.as_str())
    .fetch_all(&mut *conn)
    .await
}

async fn signal_all(state: &AppState, users: &[i64]) {
    for user_id in users {
        signal_recheck(state, *user_id).await;
    }
}

pub async fn create(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(input): Json<ProviderInput>,
) -> Result<(StatusCode, Json<ProviderView>), ApiError> {
    let (claims, _) = super::policy::require_recent_admin(&state, &ctx).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let preset = parse_preset(input.preset.as_deref(), Preset::Generic)?;
    let defaults = preset.defaults();
    let slug = input
        .slug
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    check_slug(&slug)?;
    let display_name = check_display_name(input.display_name.as_deref().unwrap_or_default())?;
    let issuer = check_issuer(&state, input.issuer.as_deref().unwrap_or_default())?;
    let client_id = check_client_id(input.client_id.as_deref().unwrap_or_default())?;
    let source = match input.secret_source.as_deref() {
        None => SecretSource::Db,
        Some(s) => {
            SecretSource::parse(s).ok_or_else(|| invalid("secret_source must be db or env."))?
        }
    };
    let auth = match input.token_auth_method.as_deref() {
        None => defaults.token_auth,
        Some(s) => TokenAuth::parse(s).ok_or_else(|| {
            invalid("token_auth_method must be client_secret_basic or client_secret_post.")
        })?,
    };
    let default_scopes: Vec<String> = defaults.scopes.iter().map(|s| (*s).to_string()).collect();
    let scopes = check_scopes(input.scopes.as_deref().unwrap_or(&default_scopes))?;
    let default_algs: Vec<String> = defaults.algs.iter().map(|s| (*s).to_string()).collect();
    let algs = check_algs(input.signing_algs.as_deref().unwrap_or(&default_algs))?;
    check_preset_algs(preset, &algs)?;
    let tenant = check_preset_issuer(&state, preset, &issuer, &client_id)?;
    let strategy = check_strategy(preset, input.subject_strategy.as_deref(), defaults.subject)?;
    let domains = check_domains(preset, input.allowed_domains.as_deref().unwrap_or(&[]))?;
    let groups_claim = check_claim(
        input.groups_claim.as_deref(),
        defaults.groups_claim.map(str::to_string),
    )?;
    let roles_claim = check_claim(
        input.roles_claim.as_deref(),
        defaults.roles_claim.map(str::to_string),
    )?;
    let settings = settings_json(
        input.userinfo.unwrap_or(defaults.userinfo),
        tenant.as_deref(),
        &domains,
        groups_claim.as_deref(),
        roles_claim.as_deref(),
    );
    let secret = input.client_secret.as_deref().filter(|s| !s.is_empty());
    if let Some(s) = secret {
        check_secret(s)?;
        if source == SecretSource::Env {
            return Err(invalid(
                "This provider reads its client secret from the environment; do not send one.",
            ));
        }
        if state.identity.cfg.secret_key.is_none() {
            return Err(invalid(
                "Set CHECKGATE_SECRET_KEY (the same value on every server) before storing a client secret, or provide the secret through the environment.",
            ));
        }
    }

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    // Serializes creations, so the cap holds.
    sqlx::query("LOCK TABLE identity_providers IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to lock providers"))?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_providers")
        .fetch_one(&mut *tx)
        .await
        .map_err(internal("Failed to count providers"))?;
    if count >= MAX_PROVIDERS {
        return Err(fail(
            StatusCode::CONFLICT,
            "At most 20 sign-in providers can be configured.",
        ));
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO identity_providers (slug, display_name, issuer, client_id, secret_source, \
             token_auth_method, scopes, signing_algs, settings, enabled, preset, subject_strategy) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, false, $10, $11) RETURNING id",
    )
    .bind(&slug)
    .bind(&display_name)
    .bind(&issuer)
    .bind(&client_id)
    .bind(source.as_str())
    .bind(auth.as_str())
    .bind(&scopes)
    .bind(&algs)
    .bind(&settings)
    .bind(preset.as_str())
    .bind(strategy.as_str())
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        if unique_violation(&e) {
            fail(
                StatusCode::CONFLICT,
                "A provider with this short name or issuer already exists.",
            )
        } else {
            internal("Failed to create provider")(e)
        }
    })?;
    if let (Some(s), Some(key)) = (secret, state.identity.cfg.secret_key.as_ref()) {
        let sealed = key
            .seal(&secrets::client_secret_context(id, &issuer, &client_id), s)
            .map_err(|()| fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error."))?;
        sqlx::query("UPDATE identity_providers SET client_secret_enc = $2 WHERE id = $1")
            .bind(id)
            .bind(sealed)
            .execute(&mut *tx)
            .await
            .map_err(internal("Failed to store client secret"))?;
    }
    if input.enabled == Some(true) {
        let p = load_locked(&mut tx, id)
            .await
            .map_err(internal("Failed to reload provider"))?
            .ok_or_else(|| fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error."))?;
        if let Some(why) = enable_blocker(&state, &p) {
            return Err(invalid(why));
        }
        sqlx::query("UPDATE identity_providers SET enabled = true WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal("Failed to enable provider"))?;
    }
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::IdpCreate,
            outcome: Outcome::Success,
            actor: &actor_of(&ctx, &claims),
            client: &client,
            target_type: Some("identity_provider"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({
                "slug": slug, "issuer": issuer, "preset": preset.as_str(),
                "enabled": input.enabled == Some(true),
                "client_secret_stored": secret.is_some(),
            })),
        },
    )
    .await
    .map_err(internal("Failed to audit provider creation"))?;
    let p = load_locked(&mut tx, id)
        .await
        .map_err(internal("Failed to reload provider"))?
        .ok_or_else(|| fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error."))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit provider"))?;
    info!(provider = %slug, by = claims.user_id, "Identity provider created");
    Ok((StatusCode::CREATED, Json(view(&state, &p, 0))))
}

pub async fn update(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ProviderInput>,
) -> Result<Json<ProviderView>, ApiError> {
    let (claims, _) = super::policy::require_recent_admin(&state, &ctx).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    // Lock order: the policy row before provider rows (as in delete). Every
    // change takes it: one may unverify the provider enforcement relies on
    // (review F5).
    let policy = super::policy::lock_update(&mut tx)
        .await
        .map_err(internal("Failed to lock the sign-in policy"))?;
    let current = load_locked(&mut tx, id)
        .await
        .map_err(internal("Failed to load provider"))?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Not found."))?;
    let mut changed: Vec<&'static str> = Vec::new();

    if let Some(slug) = input.slug.as_deref()
        && slug.trim() != current.slug
    {
        return Err(invalid(
            "The short name cannot change: it is part of the callback URL registered at the provider. Create a new provider instead.",
        ));
    }
    let display_name = match input.display_name.as_deref() {
        Some(n) => {
            changed.push("display_name");
            check_display_name(n)?
        }
        None => current.display_name.clone(),
    };
    let linked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM user_identities WHERE provider_id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(internal("Failed to count identities"))?;
    let issuer = match input.issuer.as_deref() {
        Some(i) => {
            let i = check_issuer(&state, i)?;
            if i != current.issuer {
                if linked > 0 {
                    return Err(fail(
                        StatusCode::CONFLICT,
                        "The issuer cannot change while accounts are linked to this provider: their identities belong to the old issuer. Create a new provider instead.",
                    ));
                }
                changed.push("issuer");
            }
            i
        }
        None => current.issuer.clone(),
    };
    let preset = parse_preset(input.preset.as_deref(), current.preset)?;
    let strategy = check_strategy(
        preset,
        input.subject_strategy.as_deref(),
        if preset == current.preset {
            current.subject_strategy
        } else {
            preset.defaults().subject
        },
    )?;
    let client_id = match input.client_id.as_deref() {
        Some(c) => {
            changed.push("client_id");
            check_client_id(c)?
        }
        None => current.client_id.clone(),
    };
    // Identities stay bound to what proved them (M2): no silent rebinding.
    if linked > 0 {
        let rebinding = if preset != current.preset {
            Some("preset")
        } else if strategy != current.subject_strategy {
            Some("identity key")
        } else if client_id != current.client_id && strategy == SubjectStrategy::Sub {
            // `sub` may be pairwise per client (Entra ID); `tid:oid` is not.
            Some("client ID")
        } else {
            None
        };
        if let Some(what) = rebinding {
            return Err(fail(
                StatusCode::CONFLICT,
                format!(
                    "The {what} cannot change while accounts are linked to this provider: their identities were proved under the current one. Create a new provider instead."
                ),
            ));
        }
    }
    if preset != current.preset {
        changed.push("preset");
    }
    if strategy != current.subject_strategy {
        changed.push("subject_strategy");
    }
    let source = match input.secret_source.as_deref() {
        Some(s) => {
            changed.push("secret_source");
            SecretSource::parse(s).ok_or_else(|| invalid("secret_source must be db or env."))?
        }
        None => current.secret_source,
    };
    let auth = match input.token_auth_method.as_deref() {
        Some(s) => {
            changed.push("token_auth_method");
            TokenAuth::parse(s).ok_or_else(|| {
                invalid("token_auth_method must be client_secret_basic or client_secret_post.")
            })?
        }
        None => current.token_auth,
    };
    let scopes = match input.scopes.as_deref() {
        Some(s) => {
            changed.push("scopes");
            check_scopes(s)?
        }
        None => current.scopes.clone(),
    };
    let algs = match input.signing_algs.as_deref() {
        Some(a) => {
            changed.push("signing_algs");
            check_algs(a)?
        }
        None if preset != current.preset => {
            changed.push("signing_algs");
            preset
                .defaults()
                .algs
                .iter()
                .map(|a| (*a).to_string())
                .collect()
        }
        None => current
            .signing_algs
            .iter()
            .map(|a| jose::alg_name(*a).to_string())
            .collect(),
    };
    check_preset_algs(preset, &algs)?;
    let tenant = check_preset_issuer(&state, preset, &issuer, &client_id)?;
    let domains = match input.allowed_domains.as_deref() {
        Some(d) => {
            changed.push("allowed_domains");
            check_domains(preset, d)?
        }
        None if preset != current.preset => check_domains(preset, &[])?,
        None => check_domains(preset, &current.allowed_domains)?,
    };
    let (groups_default, roles_default) = if preset == current.preset {
        (current.groups_claim.clone(), current.roles_claim.clone())
    } else {
        let d = preset.defaults();
        (
            d.groups_claim.map(str::to_string),
            d.roles_claim.map(str::to_string),
        )
    };
    if input.groups_claim.is_some() {
        changed.push("groups_claim");
    }
    if input.roles_claim.is_some() {
        changed.push("roles_claim");
    }
    let groups_claim = check_claim(input.groups_claim.as_deref(), groups_default)?;
    let roles_claim = check_claim(input.roles_claim.as_deref(), roles_default)?;
    let userinfo = input.userinfo.unwrap_or(current.userinfo);
    if input.userinfo.is_some() {
        changed.push("userinfo");
    }
    // Secret: omitted keeps it; "" removes it; a value replaces it. Moving
    // to the environment removes a stored one. A new issuer or client id
    // also removes it: a secret entered for one provider is never sent to
    // another (review M-1; the sealed value would not open anyway).
    let target_changed = issuer != current.issuer || client_id != current.client_id;
    let mut sealed = if target_changed {
        None
    } else {
        current.client_secret_enc.clone()
    };
    if source == SecretSource::Env {
        sealed = None;
        if input
            .client_secret
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        {
            return Err(invalid(
                "This provider reads its client secret from the environment; do not send one.",
            ));
        }
    } else if let Some(s) = input.client_secret.as_deref() {
        changed.push("client_secret");
        if s.is_empty() {
            sealed = None;
        } else {
            check_secret(s)?;
            let key = state.identity.cfg.secret_key.as_ref().ok_or_else(|| {
                invalid("Set CHECKGATE_SECRET_KEY (the same value on every server) before storing a client secret, or provide the secret through the environment.")
            })?;
            sealed = Some(
                key.seal(&secrets::client_secret_context(id, &issuer, &client_id), s)
                    .map_err(|()| fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error."))?,
            );
        }
    }
    let enabled = input.enabled.unwrap_or(current.enabled);
    if input.enabled.is_some_and(|e| e != current.enabled) {
        changed.push("enabled");
    }
    if current.enabled && !enabled {
        check_last_provider(&mut tx, &state, id, &policy).await?;
    }
    // A cosmetic change keeps the provider verified; a change to what
    // decides identity needs a new test sign-in, and is refused for the
    // last verified provider while single sign-on is required.
    let binding_changed = {
        let mut next = current.clone();
        next.issuer.clone_from(&issuer);
        next.client_id.clone_from(&client_id);
        next.preset = preset;
        next.subject_strategy = strategy;
        next.tenant_id.clone_from(&tenant);
        next.allowed_domains.clone_from(&domains);
        next.signing_algs = algs.iter().filter_map(|a| jose::parse_alg(a)).collect();
        next.binding() != current.binding()
    };
    if binding_changed && current.enabled && current.verified() && enabled {
        check_last_provider(&mut tx, &state, id, &policy).await?;
    }
    // Credentials, scopes and the client authentication method decide
    // nothing about identity, but a wrong one breaks every sign-in: the
    // provider is verified again by a test sign-in (review F5).
    let credentials_changed = input.client_secret.is_some()
        || source != current.secret_source
        || auth != current.token_auth
        || scopes != current.scopes
        || userinfo != current.userinfo
        || target_changed;
    let keep_verified = current.verified() && !binding_changed && !credentials_changed;
    let settings = settings_json(
        userinfo,
        tenant.as_deref(),
        &domains,
        groups_claim.as_deref(),
        roles_claim.as_deref(),
    );

    let row = sqlx::query(&format!(
        "UPDATE identity_providers SET display_name = $2, issuer = $3, client_id = $4, \
             client_secret_enc = $5, secret_source = $6, token_auth_method = $7, scopes = $8, \
             signing_algs = $9, settings = $10, enabled = $11, preset = $12, \
             subject_strategy = $13, updated_at = NOW(), \
             verified_at = CASE WHEN $14 THEN NOW() ELSE verified_at END \
         WHERE id = $1 RETURNING {}",
        providers::SELECT_COLUMNS
    ))
    .bind(id)
    .bind(&display_name)
    .bind(&issuer)
    .bind(&client_id)
    .bind(&sealed)
    .bind(source.as_str())
    .bind(auth.as_str())
    .bind(&scopes)
    .bind(&algs)
    .bind(&settings)
    .bind(enabled)
    .bind(preset.as_str())
    .bind(strategy.as_str())
    .bind(keep_verified)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        if unique_violation(&e) {
            fail(
                StatusCode::CONFLICT,
                "Another provider already uses this issuer.",
            )
        } else {
            internal("Failed to update provider")(e)
        }
    })?;
    let updated = Provider::from_row(&row)
        .ok_or_else(|| fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal error."))?;
    if updated.enabled
        && let Some(why) = enable_blocker(&state, &updated)
    {
        if target_changed && current.secret_source == SecretSource::Db && sealed.is_none() {
            return Err(invalid(
                "The issuer or client ID changed, so the stored client secret was removed. Enter the client secret again.",
            ));
        }
        return Err(invalid(why));
    }
    if target_changed {
        changed.push("client_secret_removed");
    }
    // Disabling ends the sessions this provider signed in.
    let mut ended = if current.enabled && !updated.enabled {
        revoke_provider_sessions(&mut tx, id)
            .await
            .map_err(internal("Failed to end provider sessions"))?
    } else {
        Vec::new()
    };
    // M4: group memberships from this provider end when it is disabled or
    // when what decides identity or groups changes; the next sign-in under
    // the new settings gives them again.
    let claims_changed =
        updated.groups_claim != current.groups_claim || updated.roles_claim != current.roles_claim;
    if (current.enabled && !updated.enabled) || binding_changed || claims_changed {
        let dropped = super::groups::drop_provider_memberships(&mut tx, id)
            .await
            .map_err(internal("Failed to end provider group memberships"))?;
        if !dropped.is_empty() {
            changed.push("group_memberships_removed");
        }
        for user in dropped {
            if !ended.contains(&user) {
                ended.push(user);
            }
        }
    }
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::IdpUpdate,
            outcome: Outcome::Success,
            actor: &actor_of(&ctx, &claims),
            client: &client,
            target_type: Some("identity_provider"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({
                "slug": updated.slug, "changed": changed, "enabled": updated.enabled,
                "accounts_signed_out": ended.len(),
            })),
        },
    )
    .await
    .map_err(internal("Failed to audit provider update"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit provider update"))?;
    state.identity.cache.forget(id);
    signal_all(&state, &ended).await;
    info!(provider = %updated.slug, by = claims.user_id, changed = ?changed, "Identity provider updated");
    Ok(Json(view(&state, &updated, linked)))
}

pub async fn delete(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let (claims, _) = super::policy::require_recent_admin(&state, &ctx).await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    // Policy lock first (order: policy, then provider rows).
    protect_last_provider(&mut tx, &state, id).await?;
    let current = load_locked(&mut tx, id)
        .await
        .map_err(internal("Failed to load provider"))?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Not found."))?;
    let mut ended = revoke_provider_sessions(&mut tx, id)
        .await
        .map_err(internal("Failed to end provider sessions"))?;
    // Its group memberships go with it (cascade): re-check those people's
    // streams too.
    for user in super::groups::provider_member_ids(&mut tx, id)
        .await
        .map_err(internal("Failed to read provider group memberships"))?
    {
        if !ended.contains(&user) {
            ended.push(user);
        }
    }
    let removed = sqlx::query("DELETE FROM user_identities WHERE provider_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to remove identities"))?
        .rows_affected();
    sqlx::query("DELETE FROM identity_providers WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to delete provider"))?;
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::IdpDelete,
            outcome: Outcome::Success,
            actor: &actor_of(&ctx, &claims),
            client: &client,
            target_type: Some("identity_provider"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({
                "slug": current.slug, "identities_removed": removed,
                "accounts_signed_out": ended.len(),
            })),
        },
    )
    .await
    .map_err(internal("Failed to audit provider deletion"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit provider deletion"))?;
    state.identity.cache.forget(id);
    signal_all(&state, &ended).await;
    info!(provider = %current.slug, by = claims.user_id, "Identity provider deleted");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct Check {
    name: &'static str,
    ok: bool,
    detail: String,
}

/// A plain-English explanation of a discovery or key failure.
fn explain(e: DiscoveryError) -> String {
    match e {
        DiscoveryError::Http(h) => match h {
            HttpError::Dns => "The issuer's host name does not resolve from this server.".into(),
            HttpError::Tls => "The TLS connection failed. If the provider uses a private certificate authority, set OIDC_EXTRA_CA_FILE.".into(),
            HttpError::Connect => "This server cannot connect to the provider.".into(),
            HttpError::Timeout => "The provider did not answer within 5 seconds.".into(),
            HttpError::Refused => "Checkgate does not connect to that address (link-local, cloud metadata, or a private network while OIDC_ALLOW_PRIVATE_ISSUERS=false).".into(),
            HttpError::InvalidUrl => "An address is not https:// (or contains credentials).".into(),
            HttpError::TooLarge => "The provider's response is larger than 64 KiB.".into(),
            HttpError::Redirect => "The provider answered with a redirect, which Checkgate does not follow. Check the issuer URL.".into(),
            HttpError::Busy => "Too many sign-ins are in progress; try again.".into(),
            HttpError::ClientUnavailable => "The outbound HTTP client could not be built (check OIDC_EXTRA_CA_FILE and OIDC_HTTPS_PROXY).".into(),
        },
        DiscoveryError::Status(s) => format!("The provider answered HTTP {s}."),
        DiscoveryError::InvalidDocument => "The discovery document is not valid OpenID Connect metadata.".into(),
        DiscoveryError::IssuerMismatch => "The provider reports a different issuer. Copy the issuer exactly, including any trailing slash.".into(),
        DiscoveryError::InvalidEndpoint => "An endpoint in the discovery document is not a valid https:// URL.".into(),
        DiscoveryError::PkceUnsupported => "The provider does not support PKCE with S256, which Checkgate requires.".into(),
        DiscoveryError::Keys("no_usable_keys") => "The provider publishes no signing key Checkgate can use (RSA ≥ 2048 bits, P-256, P-384 or Ed25519).".into(),
        DiscoveryError::Keys("too_many_keys") => "The provider publishes more than 64 keys.".into(),
        DiscoveryError::Keys(_) => "The provider's key set is not valid JSON Web Keys.".into(),
    }
}

/// `POST /api/identity-providers/{id}/test`.
pub async fn test(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let claims = admin_of(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let provider = providers::by_id(&state.db, id)
        .await
        .map_err(internal("Failed to load provider"))?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Not found."))?;
    if !state.identity.may_test(id) {
        return Err(fail(
            StatusCode::TOO_MANY_REQUESTS,
            "Wait a few seconds before testing again.",
        ));
    }
    let identity = &state.identity;
    let mut checks: Vec<Check> = Vec::new();
    checks.push(match &identity.cfg.public_url {
        Some(u) => Check {
            name: "callback_url",
            ok: true,
            detail: super::flow::redirect_uri(u, &provider.slug),
        },
        None => Check {
            name: "callback_url",
            ok: false,
            detail: "CHECKGATE_PUBLIC_URL is not set, so Checkgate cannot tell the provider where to send people back.".into(),
        },
    });
    checks.push(match provider.client_secret(&identity.cfg) {
        Ok(_) => Check {
            name: "client_secret",
            ok: true,
            detail: "Available.".into(),
        },
        Err(why) => Check {
            name: "client_secret",
            ok: false,
            detail: format!("Not available: {why}."),
        },
    });
    let meta = discovery::fetch_metadata(
        &identity.http,
        &provider.issuer,
        identity.cfg.allow_insecure_http,
        provider.preset.public_only(),
    )
    .await;
    let mut codes: Vec<&'static str> = Vec::new();
    match &meta {
        Ok(m) => {
            let reach = match m.reach {
                super::http::Reach::PublicOnly => {
                    " Its token, key and user-info endpoints must be on public addresses."
                }
                super::http::Reach::Configured => "",
            };
            checks.push(Check {
                name: "discovery",
                ok: true,
                detail: if m.iss_parameter_required {
                    format!("Found; the issuer matches. The provider sends the RFC 9207 iss parameter, which Checkgate will require.{reach}")
                } else {
                    format!("Found; the issuer matches.{reach}")
                },
            });
            match discovery::fetch_keys(&identity.http, &m.jwks_uri, m.reach).await {
                Ok((keys, _)) => {
                    let usable: Vec<&'static str> = provider
                        .signing_algs
                        .iter()
                        .filter(|a| keys.iter().any(|k| k.usable_for(**a)))
                        .map(|a| jose::alg_name(*a))
                        .collect();
                    checks.push(Check {
                        name: "signing_keys",
                        ok: !usable.is_empty(),
                        detail: if usable.is_empty() {
                            format!(
                                "{} key(s) published, none for the allowed algorithms ({}). The provider offers: {}.",
                                keys.len(),
                                provider.signing_algs.iter().map(|a| jose::alg_name(*a)).collect::<Vec<_>>().join(", "),
                                if m.signing_algs_offered.is_empty() { "not stated".to_string() } else { m.signing_algs_offered.join(", ") }
                            )
                        } else {
                            format!("{} key(s) published; usable for {}.", keys.len(), usable.join(", "))
                        },
                    });
                    if usable.is_empty() {
                        codes.push("no_key_for_allowed_algs");
                    }
                }
                Err(e) => {
                    codes.push(e.code());
                    checks.push(Check {
                        name: "signing_keys",
                        ok: false,
                        detail: explain(e),
                    });
                }
            }
        }
        Err(e) => {
            codes.push(e.code());
            checks.push(Check {
                name: "discovery",
                ok: false,
                detail: explain(*e),
            });
        }
    }
    let ok = checks.iter().all(|c| c.ok);
    // The next sign-in uses fresh metadata and keys.
    identity.cache.forget(id);
    let names: Vec<(&str, bool)> = checks.iter().map(|c| (c.name, c.ok)).collect();
    audit::record_attempt(
        &state.db,
        audit::Event {
            action: Action::IdpTest,
            outcome: if ok {
                Outcome::Success
            } else {
                Outcome::Failure
            },
            actor: &actor_of(&ctx, &claims),
            client: &client,
            target_type: Some("identity_provider"),
            target_id: Some(id.to_string()),
            details: Some(
                serde_json::json!({ "slug": provider.slug, "checks": names, "reasons": codes }),
            ),
        },
    )
    .await;
    Ok(Json(serde_json::json!({ "ok": ok, "checks": checks })))
}
