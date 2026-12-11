//! OpenID Connect sign-in (v0.3.0 M1b, issue #106): one generic engine for
//! every provider. Provider presets (Kanidm, Keycloak, Entra ID, Okta,
//! Google Workspace) are configuration on top of it, not separate engines.
//!
//! Modules:
//! - [`config`]: environment settings;
//! - [`secrets`]: client secrets sealed at rest (D-02);
//! - [`http`]: the outbound client (fail closed, destination checks, bounds);
//! - [`discovery`]: metadata and key cache;
//! - [`jose`]: ID token verification (D-03);
//! - [`providers`]: provider rows;
//! - [`flow`]: sign-in and linking;
//! - [`admin`]: provider management API;
//! - [`account`]: linked identities in My account.
//!
//! The SDK evaluation, snapshot, stream and ingest paths never call into this
//! module, and with no provider configured it makes no outbound request and
//! builds no HTTP client.

pub(crate) mod account;
pub(crate) mod admin;
pub(crate) mod config;
pub(crate) mod discovery;
pub(crate) mod flow;
pub(crate) mod http;
pub(crate) mod jose;
pub(crate) mod providers;
pub(crate) mod secrets;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use self::config::IdentityConfig;
use self::discovery::{DiscoveryError, Metadata, ProviderCache};
use self::http::IdpHttp;
use self::providers::Provider;

/// Minimum interval between connection tests of one provider (per instance).
const TEST_INTERVAL: Duration = Duration::from_secs(6);
/// Sign-in completions in flight per provider and instance: a slow or
/// unreachable provider cannot take every outbound slot from the others.
pub(crate) const PER_PROVIDER_CONCURRENT: usize = 8;

pub(crate) struct Identity {
    pub cfg: Arc<IdentityConfig>,
    pub http: IdpHttp,
    pub cache: ProviderCache,
    last_test: Mutex<HashMap<i64, Instant>>,
    provider_slots: Mutex<HashMap<i64, Arc<tokio::sync::Semaphore>>>,
}

impl Identity {
    pub(crate) fn new(cfg: IdentityConfig) -> Self {
        let cfg = Arc::new(cfg);
        Self {
            http: IdpHttp::new(Arc::clone(&cfg)),
            cfg,
            cache: ProviderCache::default(),
            last_test: Mutex::new(HashMap::new()),
            provider_slots: Mutex::new(HashMap::new()),
        }
    }

    /// One of the provider's completion slots, waiting at most
    /// [`http::PERMIT_WAIT`]; `None` when it stays busy.
    pub(crate) async fn provider_permit(
        &self,
        provider_id: i64,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let sem =
            {
                let mut slots = self
                    .provider_slots
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                Arc::clone(slots.entry(provider_id).or_insert_with(|| {
                    Arc::new(tokio::sync::Semaphore::new(PER_PROVIDER_CONCURRENT))
                }))
            };
        tokio::time::timeout(http::PERMIT_WAIT, sem.acquire_owned())
            .await
            .ok()?
            .ok()
    }

    /// The provider's metadata, from the cache or fetched.
    pub(crate) async fn metadata(
        &self,
        provider: &Provider,
    ) -> Result<Arc<Metadata>, DiscoveryError> {
        self.cache
            .metadata(
                &self.http,
                &provider.cache_key(),
                self.cfg.allow_insecure_http,
            )
            .await
    }

    /// Whether a connection test of `provider_id` may run now (at most one
    /// every few seconds per provider and instance); records it if so.
    pub(crate) fn may_test(&self, provider_id: i64) -> bool {
        let mut last = self
            .last_test
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if last
            .get(&provider_id)
            .is_some_and(|t| now.saturating_duration_since(*t) < TEST_INTERVAL)
        {
            return false;
        }
        // Bounded by the number of providers, which is capped.
        last.retain(|_, t| now.saturating_duration_since(*t) < TEST_INTERVAL);
        last.insert(provider_id, now);
        true
    }
}

/// `pg_try_advisory_lock`-free cleanup of consumed transaction markers: run
/// by the hourly session cleanup on the instance that holds its lock.
pub(crate) async fn cleanup_consumed(db: &sqlx::PgPool) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "DELETE FROM oidc_consumed_transactions WHERE consumed_at < NOW() - interval '1 day'",
    )
    .execute(db)
    .await?;
    Ok(r.rows_affected())
}
