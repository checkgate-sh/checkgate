//! Identity provider management (workspace administrators) and the public
//! list of sign-in buttons.
//!
//! - `GET    /api/identity-providers`            list (admin)
//! - `POST   /api/identity-providers`            create (admin, write)
//! - `PATCH  /api/identity-providers/{id}`       update (admin, write)
//! - `DELETE /api/identity-providers/{id}`       delete (admin, write)
//! - `POST   /api/identity-providers/{id}/test`  connection test (admin, write)
//! - `GET    /api/auth/providers`                enabled providers: slug and name (public)
//!
//! The client secret is write-only: no response ever contains it, only
//! `has_client_secret`. The connection test reports one plain result per
//! check (never a response body), at most one test every few seconds per
//! provider, and every change and test is audited.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tracing::{error, info, warn};

use super::discovery::{self, DiscoveryError};
use super::http::HttpError;
use super::jose;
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
        .filter(|c| c.role == "admin")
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
    preset: String,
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
        preset: p.preset.clone(),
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
    if let Err(e) = state.identity.http.check_url(&url) {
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
    let claims = admin_of(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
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
        None => TokenAuth::Basic,
        Some(s) => TokenAuth::parse(s).ok_or_else(|| {
            invalid("token_auth_method must be client_secret_basic or client_secret_post.")
        })?,
    };
    let scopes = check_scopes(input.scopes.as_deref().unwrap_or(&[
        "openid".to_string(),
        "profile".to_string(),
        "email".to_string(),
    ]))?;
    let algs = check_algs(input.signing_algs.as_deref().unwrap_or(&[
        "RS256".to_string(),
        "ES256".to_string(),
        "EdDSA".to_string(),
    ]))?;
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
             token_auth_method, scopes, signing_algs, settings, enabled) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, false) RETURNING id",
    )
    .bind(&slug)
    .bind(&display_name)
    .bind(&issuer)
    .bind(&client_id)
    .bind(source.as_str())
    .bind(auth.as_str())
    .bind(&scopes)
    .bind(&algs)
    .bind(serde_json::json!({ "userinfo": input.userinfo.unwrap_or(false) }))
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
                "slug": slug, "issuer": issuer, "enabled": input.enabled == Some(true),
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
    let claims = admin_of(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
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
    let client_id = match input.client_id.as_deref() {
        Some(c) => {
            changed.push("client_id");
            check_client_id(c)?
        }
        None => current.client_id.clone(),
    };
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
        None => current
            .signing_algs
            .iter()
            .map(|a| jose::alg_name(*a).to_string())
            .collect(),
    };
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

    let row = sqlx::query(&format!(
        "UPDATE identity_providers SET display_name = $2, issuer = $3, client_id = $4, \
             client_secret_enc = $5, secret_source = $6, token_auth_method = $7, scopes = $8, \
             signing_algs = $9, settings = settings || $10, enabled = $11, updated_at = NOW() \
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
    .bind(serde_json::json!({ "userinfo": userinfo }))
    .bind(enabled)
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
    let ended = if current.enabled && !updated.enabled {
        revoke_provider_sessions(&mut tx, id)
            .await
            .map_err(internal("Failed to end provider sessions"))?
    } else {
        Vec::new()
    };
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
    let claims = admin_of(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let current = load_locked(&mut tx, id)
        .await
        .map_err(internal("Failed to load provider"))?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Not found."))?;
    let ended = revoke_provider_sessions(&mut tx, id)
        .await
        .map_err(internal("Failed to end provider sessions"))?;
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
    )
    .await;
    let mut codes: Vec<&'static str> = Vec::new();
    match &meta {
        Ok(m) => {
            checks.push(Check {
                name: "discovery",
                ok: true,
                detail: if m.iss_parameter_required {
                    "Found; the issuer matches. The provider sends the RFC 9207 iss parameter, which Checkgate will require.".into()
                } else {
                    "Found; the issuer matches.".into()
                },
            });
            match discovery::fetch_keys(&identity.http, &m.jwks_uri).await {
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
