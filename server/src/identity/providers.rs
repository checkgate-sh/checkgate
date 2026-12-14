//! `identity_providers` rows and their client secrets.

use jsonwebtoken::Algorithm;
use sqlx::{PgPool, Row};
use time::OffsetDateTime;

use sha2::{Digest as _, Sha256};

use super::config::{IdentityConfig, read_limited};
use super::discovery::CacheKey;
use super::jose;
use super::presets::{ClaimRules, Preset, SubjectStrategy};
use super::secrets::{self, SecretString};

/// Where a provider's client secret comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SecretSource {
    /// `client_secret_enc`, sealed under `CHECKGATE_SECRET_KEY`.
    Db,
    /// `CHECKGATE_OIDC_<SLUG>_CLIENT_SECRET` or `..._FILE`.
    Env,
}

impl SecretSource {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "db" => Some(SecretSource::Db),
            "env" => Some(SecretSource::Env),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            SecretSource::Db => "db",
            SecretSource::Env => "env",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenAuth {
    Basic,
    Post,
}

impl TokenAuth {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "client_secret_basic" => Some(TokenAuth::Basic),
            "client_secret_post" => Some(TokenAuth::Post),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            TokenAuth::Basic => "client_secret_basic",
            TokenAuth::Post => "client_secret_post",
        }
    }
}

/// One configured provider.
#[derive(Clone)]
pub(crate) struct Provider {
    pub id: i64,
    pub slug: String,
    pub display_name: String,
    pub preset: Preset,
    pub subject_strategy: SubjectStrategy,
    /// Entra ID: the tenant every token must come from (`settings.tenant_id`).
    pub tenant_id: Option<String>,
    /// Google: accepted `hd` values (`settings.allowed_domains`).
    pub allowed_domains: Vec<String>,
    /// Where groups and roles are read from (`settings.groups_claim`,
    /// `settings.roles_claim`); extracted for the preview and M4 only.
    pub groups_claim: Option<String>,
    pub roles_claim: Option<String>,
    /// Last successful test sign-in.
    pub verified_at: Option<OffsetDateTime>,
    /// Just-in-time accounts (M4): off unless an administrator turns it on.
    pub jit_mode: super::groups::JitMode,
    /// `jit_mode = claim`: group or role claim values that admit.
    pub jit_values: Vec<String>,
    /// How long external group memberships last without a new sign-in.
    pub group_grant_hours: i32,
    pub issuer: String,
    pub client_id: String,
    pub client_secret_enc: Option<Vec<u8>>,
    pub secret_source: SecretSource,
    pub token_auth: TokenAuth,
    pub scopes: Vec<String>,
    pub signing_algs: Vec<Algorithm>,
    /// Fetch `/userinfo` for display claims (its `sub` must match).
    pub userinfo: bool,
    pub enabled: bool,
    pub updated_at: OffsetDateTime,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider")
            .field("id", &self.id)
            .field("slug", &self.slug)
            .field("issuer", &self.issuer)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

pub(crate) const SELECT_COLUMNS: &str = "id, slug, display_name, preset, issuer, client_id, \
     client_secret_enc, secret_source, token_auth_method, scopes, signing_algs, settings, \
     enabled, updated_at, subject_strategy, verified_at, jit_mode, jit_values, group_grant_hours";

fn setting_str(settings: &serde_json::Value, key: &str) -> Option<String> {
    settings
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl Provider {
    pub(crate) fn from_row(row: &sqlx::postgres::PgRow) -> Option<Self> {
        let settings: serde_json::Value = row.try_get("settings").ok()?;
        let algs: Vec<String> = row.try_get("signing_algs").ok()?;
        Some(Self {
            id: row.try_get("id").ok()?,
            slug: row.try_get("slug").ok()?,
            display_name: row.try_get("display_name").ok()?,
            preset: Preset::parse(row.try_get::<&str, _>("preset").ok()?)?,
            subject_strategy: SubjectStrategy::parse(
                row.try_get::<&str, _>("subject_strategy").ok()?,
            )?,
            tenant_id: setting_str(&settings, "tenant_id"),
            allowed_domains: settings
                .get("allowed_domains")
                .and_then(serde_json::Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            groups_claim: setting_str(&settings, "groups_claim"),
            roles_claim: setting_str(&settings, "roles_claim"),
            verified_at: row.try_get("verified_at").ok()?,
            jit_mode: super::groups::JitMode::parse(row.try_get::<&str, _>("jit_mode").ok()?)?,
            jit_values: row.try_get("jit_values").ok()?,
            group_grant_hours: row.try_get("group_grant_hours").ok()?,
            issuer: row.try_get("issuer").ok()?,
            client_id: row.try_get("client_id").ok()?,
            client_secret_enc: row.try_get("client_secret_enc").ok()?,
            secret_source: SecretSource::parse(row.try_get::<&str, _>("secret_source").ok()?)?,
            token_auth: TokenAuth::parse(row.try_get::<&str, _>("token_auth_method").ok()?)?,
            scopes: row.try_get("scopes").ok()?,
            // Symmetric or unknown names never become an allowed algorithm.
            signing_algs: algs.iter().filter_map(|a| jose::parse_alg(a)).collect(),
            userinfo: settings
                .get("userinfo")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            enabled: row.try_get("enabled").ok()?,
            updated_at: row.try_get("updated_at").ok()?,
        })
    }

    pub(crate) fn cache_key(&self) -> CacheKey {
        CacheKey {
            provider_id: self.id,
            issuer: self.issuer.clone(),
            version: self.updated_at.unix_timestamp_nanos() / 1000,
            public_only: self.preset.public_only(),
        }
    }

    /// The `iss` values an ID token from this provider may carry.
    pub(crate) fn issuer_aliases(&self) -> Vec<String> {
        self.preset.issuer_aliases(&self.issuer)
    }

    pub(crate) fn claim_rules(&self) -> ClaimRules {
        ClaimRules {
            preset: self.preset,
            subject: self.subject_strategy,
            tenant_id: self.tenant_id.clone(),
            allowed_domains: self.allowed_domains.clone(),
            groups_claim: self.groups_claim.clone(),
            roles_claim: self.roles_claim.clone(),
        }
    }

    /// Whether a test sign-in succeeded since the last configuration change.
    pub(crate) fn verified(&self) -> bool {
        self.verified_at.is_some_and(|v| v >= self.updated_at)
    }

    /// A hash of everything that decides whose identity a token proves:
    /// a sign-in started under one configuration never completes under
    /// another (the transaction carries it).
    pub(crate) fn binding(&self) -> String {
        let mut h = Sha256::new();
        for part in [
            self.issuer.as_str(),
            self.client_id.as_str(),
            self.preset.as_str(),
            self.subject_strategy.as_str(),
            self.tenant_id.as_deref().unwrap_or_default(),
        ] {
            h.update(part.as_bytes());
            h.update([0]);
        }
        for d in &self.allowed_domains {
            h.update(d.as_bytes());
            h.update([1]);
        }
        for a in &self.signing_algs {
            h.update(jose::alg_name(*a).as_bytes());
            h.update([2]);
        }
        h.finalize()
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// `CHECKGATE_OIDC_<SLUG>_CLIENT_SECRET` for this provider.
    pub(crate) fn env_secret_name(&self) -> String {
        env_secret_name(&self.slug)
    }

    /// The client secret, or a plain-English reason it is unavailable.
    pub(crate) fn client_secret(&self, cfg: &IdentityConfig) -> Result<SecretString, String> {
        match self.secret_source {
            SecretSource::Db => {
                let sealed = self
                    .client_secret_enc
                    .as_deref()
                    .ok_or_else(|| "no client secret is stored".to_string())?;
                let key = cfg.secret_key.as_ref().ok_or_else(|| {
                    "CHECKGATE_SECRET_KEY is not set on this server, so the stored client secret \
                     cannot be decrypted"
                        .to_string()
                })?;
                key.open(
                    &secrets::client_secret_context(self.id, &self.issuer, &self.client_id),
                    sealed,
                )
                .map_err(|e| e.to_string())
            }
            SecretSource::Env => env_secret(&self.slug, &self.issuer),
        }
    }

    /// Whether a client secret is configured (without decrypting it).
    pub(crate) fn has_client_secret(&self) -> bool {
        match self.secret_source {
            SecretSource::Db => self.client_secret_enc.is_some(),
            SecretSource::Env => env_secret(&self.slug, &self.issuer).is_ok(),
        }
    }
}

pub(crate) fn env_secret_name(slug: &str) -> String {
    format!(
        "CHECKGATE_OIDC_{}_CLIENT_SECRET",
        slug.to_ascii_uppercase().replace('-', "_")
    )
}

/// `CHECKGATE_OIDC_<SLUG>_ISSUER`: the issuer an environment-supplied secret
/// may be sent to.
pub(crate) fn env_issuer_name(slug: &str) -> String {
    format!(
        "CHECKGATE_OIDC_{}_ISSUER",
        slug.to_ascii_uppercase().replace('-', "_")
    )
}

/// Reads an environment-supplied secret, directly or from `<NAME>_FILE`.
///
/// The operator who sets the secret also pins the issuer it belongs to
/// (`CHECKGATE_OIDC_<SLUG>_ISSUER`): an administrator who edits the provider,
/// or deletes and recreates it with the same short name, cannot redirect the
/// secret to another host (review M-1).
fn env_secret(slug: &str, issuer: &str) -> Result<SecretString, String> {
    let pin_name = env_issuer_name(slug);
    match std::env::var(&pin_name) {
        Ok(pinned) if pinned.trim() == issuer => {}
        Ok(_) => {
            return Err(format!(
                "{pin_name} on this server names a different issuer; the environment secret is only sent to that issuer"
            ));
        }
        Err(_) => {
            return Err(format!(
                "{pin_name} is not set on this server; set it to the provider's issuer next to the client secret"
            ));
        }
    }
    let name = env_secret_name(slug);
    if let Ok(v) = std::env::var(&name)
        && !v.is_empty()
    {
        return Ok(SecretString::new(v));
    }
    let file_var = format!("{name}_FILE");
    let path = std::env::var(&file_var)
        .ok()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| format!("{name} (or {file_var}) is not set on this server"))?;
    let max = u64::try_from(secrets::MAX_SECRET_LEN).unwrap_or(u64::MAX);
    let raw = read_limited(&path, max).map_err(|e| format!("{file_var}: {e}"))?;
    let text = String::from_utf8(raw).map_err(|_| format!("{file_var} is not UTF-8 text"))?;
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Err(format!("{file_var} is empty"));
    }
    Ok(SecretString::new(trimmed.to_string()))
}

pub(crate) async fn by_slug(db: &PgPool, slug: &str) -> Result<Option<Provider>, sqlx::Error> {
    let row = sqlx::query(&format!(
        "SELECT {SELECT_COLUMNS} FROM identity_providers WHERE slug = $1"
    ))
    .bind(slug)
    .fetch_optional(db)
    .await?;
    Ok(row.as_ref().and_then(Provider::from_row))
}

pub(crate) async fn by_id(db: &PgPool, id: i64) -> Result<Option<Provider>, sqlx::Error> {
    let row = sqlx::query(&format!(
        "SELECT {SELECT_COLUMNS} FROM identity_providers WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.as_ref().and_then(Provider::from_row))
}

/// The enabled providers for the sign-in page: slug and display name only.
pub(crate) async fn enabled_list(db: &PgPool) -> Result<Vec<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT slug, display_name FROM identity_providers WHERE enabled ORDER BY display_name, id",
    )
    .fetch_all(db)
    .await
}
