//! Provider metadata (OpenID Connect Discovery 1.0) and signing keys, cached
//! per provider and instance.
//!
//! - **Lazy.** Nothing is fetched until a sign-in (or a connection test)
//!   needs it; there is no background refresh task, so an idle instance makes
//!   no provider requests.
//! - **Single flight.** One fetch per provider at a time; concurrent callers
//!   wait for it and use its result.
//! - **Bounded.** Discovery and key documents are capped at 64 KiB, a key set
//!   at [`jose::MAX_KEYS`] usable keys, the cache at one entry per configured
//!   provider (replaced when the provider's settings change).
//! - **Lifetimes.** Metadata is refreshed after 24 h. Keys follow the
//!   response's `Cache-Control: max-age`, clamped to 5 min – 24 h (1 h
//!   without one). A token signed by an unknown `kid` triggers one refresh,
//!   at most every 5 minutes per provider, so attacker-chosen `kid`s cannot
//!   turn sign-in attempts into outbound requests.
//! - **Failures.** A failed fetch is not retried for 60 s (negative cache).
//!   Until then, and while a refresh keeps failing, the last good metadata and
//!   keys stay in use, but never once they are more than [`MAX_STALE`] old:
//!   after that, sign-in with that provider fails closed until a fetch
//!   succeeds.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::http::{HttpError, IdpHttp, Reach};
use super::jose::{self, Jwk};

pub(crate) const MAX_DOCUMENT: usize = 64 * 1024;
const METADATA_TTL: Duration = Duration::from_secs(24 * 3600);
const KEYS_TTL_DEFAULT: Duration = Duration::from_secs(3600);
const KEYS_TTL_MIN: Duration = Duration::from_secs(300);
const KEYS_TTL_MAX: Duration = Duration::from_secs(24 * 3600);
/// Minimum time between unknown-`kid` refreshes per provider.
pub(crate) const KID_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
/// How long a failed fetch is not retried.
pub(crate) const NEGATIVE_TTL: Duration = Duration::from_secs(60);
/// Metadata and keys older than this are never used.
pub(crate) const MAX_STALE: Duration = Duration::from_secs(48 * 3600);
/// Cache entries kept per instance (M1b L-9). Providers are capped at 20 per
/// workspace; the margin covers entries of providers deleted or changed on
/// another instance. Past it, the least recently used entry is dropped.
pub(crate) const MAX_ENTRIES: usize = 48;

const WELL_KNOWN: &str = "/.well-known/openid-configuration";

/// The discovery URL of `issuer` (OIDC Discovery §4: the issuer, without a
/// trailing slash, followed by the well-known path).
pub(crate) fn discovery_url(issuer: &str) -> Result<reqwest::Url, HttpError> {
    reqwest::Url::parse(&format!("{}{WELL_KNOWN}", issuer.trim_end_matches('/')))
        .map_err(|_| HttpError::InvalidUrl)
}

/// An issuer as an administrator may paste it: the discovery URL itself is
/// accepted and reduced to the issuer.
pub(crate) fn normalize_issuer(input: &str) -> String {
    let t = input.trim();
    t.strip_suffix(WELL_KNOWN).unwrap_or(t).to_string()
}

/// Why metadata or keys are unavailable. Stable codes for audit, logs and
/// the connection test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiscoveryError {
    Http(HttpError),
    Status(u16),
    InvalidDocument,
    IssuerMismatch,
    InvalidEndpoint,
    PkceUnsupported,
    Keys(&'static str),
}

impl DiscoveryError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            DiscoveryError::Http(e) => e.code(),
            DiscoveryError::Status(_) => "http_status",
            DiscoveryError::InvalidDocument => "invalid_discovery_document",
            DiscoveryError::IssuerMismatch => "issuer_mismatch",
            DiscoveryError::InvalidEndpoint => "invalid_endpoint",
            DiscoveryError::PkceUnsupported => "pkce_s256_unsupported",
            DiscoveryError::Keys(code) => code,
        }
    }
}

/// What Checkgate uses from a discovery document.
#[derive(Debug, Clone)]
pub(crate) struct Metadata {
    pub authorization_endpoint: reqwest::Url,
    pub token_endpoint: reqwest::Url,
    pub jwks_uri: reqwest::Url,
    pub userinfo_endpoint: Option<reqwest::Url>,
    /// RFC 9207: the provider sends `iss` in the authorization response, so
    /// Checkgate requires it.
    pub iss_parameter_required: bool,
    /// Algorithms the provider says it signs ID tokens with (informational).
    pub signing_algs_offered: Vec<String>,
    /// Where the token, key and userinfo endpoints may be (M1b L-7).
    pub reach: Reach,
}

#[derive(Deserialize)]
struct RawMetadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    userinfo_endpoint: Option<String>,
    authorization_response_iss_parameter_supported: Option<bool>,
    id_token_signing_alg_values_supported: Option<Vec<String>>,
    code_challenge_methods_supported: Option<Vec<String>>,
}

/// Validates a discovery document for `issuer`. Every server-side endpoint
/// is checked against the egress policy now (and again before each request);
/// the browser-facing authorization endpoint must be `https` (or `http` when
/// insecure HTTP is allowed).
pub(crate) fn parse_metadata(
    http: &IdpHttp,
    issuer: &str,
    body: &[u8],
    allow_insecure_http: bool,
    reach: Reach,
) -> Result<Metadata, DiscoveryError> {
    let raw: RawMetadata =
        serde_json::from_slice(body).map_err(|_| DiscoveryError::InvalidDocument)?;
    if raw.issuer != issuer {
        return Err(DiscoveryError::IssuerMismatch);
    }
    if raw
        .code_challenge_methods_supported
        .as_ref()
        .is_some_and(|m| !m.iter().any(|m| m == "S256"))
    {
        return Err(DiscoveryError::PkceUnsupported);
    }
    let server_url = |s: &str| -> Result<reqwest::Url, DiscoveryError> {
        let url = reqwest::Url::parse(s).map_err(|_| DiscoveryError::InvalidEndpoint)?;
        http.check_url(&url, reach).map_err(DiscoveryError::Http)?;
        Ok(url)
    };
    let authorization_endpoint = reqwest::Url::parse(&raw.authorization_endpoint)
        .map_err(|_| DiscoveryError::InvalidEndpoint)?;
    let browser_ok = match authorization_endpoint.scheme() {
        "https" => true,
        "http" => allow_insecure_http,
        _ => false,
    };
    if !browser_ok
        || authorization_endpoint.host_str().is_none()
        || authorization_endpoint.fragment().is_some()
    {
        return Err(DiscoveryError::InvalidEndpoint);
    }
    let mut offered = raw
        .id_token_signing_alg_values_supported
        .unwrap_or_default();
    offered.truncate(32);
    offered.retain(|a| a.len() <= 16);
    Ok(Metadata {
        authorization_endpoint,
        token_endpoint: server_url(&raw.token_endpoint)?,
        jwks_uri: server_url(&raw.jwks_uri)?,
        userinfo_endpoint: raw
            .userinfo_endpoint
            .as_deref()
            .map(server_url)
            .transpose()?,
        iss_parameter_required: raw
            .authorization_response_iss_parameter_supported
            .unwrap_or(false),
        signing_algs_offered: offered,
        reach,
    })
}

/// Fetches and validates `issuer`'s discovery document. A SaaS preset
/// (`public_only`) reaches public addresses only, for the document too; any
/// other issuer is fetched under the operator's policy, and the endpoints it
/// names get the issuer's own address class ([`IdpHttp::endpoint_reach`]).
pub(crate) async fn fetch_metadata(
    http: &IdpHttp,
    issuer: &str,
    allow_insecure_http: bool,
    public_only: bool,
) -> Result<Metadata, DiscoveryError> {
    let url = discovery_url(issuer).map_err(DiscoveryError::Http)?;
    let issuer_reach = if public_only && !http.issuer_excepted(issuer) {
        Reach::PublicOnly
    } else {
        Reach::Configured
    };
    let r = http
        .get(&url, None, MAX_DOCUMENT, issuer_reach)
        .await
        .map_err(DiscoveryError::Http)?;
    if r.status != 200 {
        return Err(DiscoveryError::Status(r.status));
    }
    let reach = http.endpoint_reach(issuer, public_only).await;
    parse_metadata(http, issuer, &r.body, allow_insecure_http, reach)
}

pub(crate) async fn fetch_keys(
    http: &IdpHttp,
    jwks_uri: &reqwest::Url,
    reach: Reach,
) -> Result<(Vec<Jwk>, Duration), DiscoveryError> {
    let r = http
        .get(jwks_uri, None, MAX_DOCUMENT, reach)
        .await
        .map_err(DiscoveryError::Http)?;
    if r.status != 200 {
        return Err(DiscoveryError::Status(r.status));
    }
    let keys = jose::parse_jwks(&r.body).map_err(DiscoveryError::Keys)?;
    let ttl = r
        .max_age
        .map_or(KEYS_TTL_DEFAULT, Duration::from_secs)
        .clamp(KEYS_TTL_MIN, KEYS_TTL_MAX);
    Ok((keys, ttl))
}

// ── Cache ───────────────────────────────────────────────────────────────────

/// Identifies a provider's configuration; a change replaces its entry.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CacheKey {
    pub provider_id: i64,
    pub issuer: String,
    /// `identity_providers.updated_at`, in microseconds.
    pub version: i128,
    /// The preset is a SaaS provider: public addresses only.
    pub public_only: bool,
}

struct Timed<T> {
    value: Arc<T>,
    fetched: Instant,
    ttl: Duration,
}

impl<T> Timed<T> {
    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.fetched) < self.ttl
    }

    fn usable(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.fetched) < MAX_STALE
    }
}

#[derive(Default)]
struct SlotState {
    metadata: Option<Timed<Metadata>>,
    keys: Option<Timed<Vec<Jwk>>>,
    metadata_failed: Option<(Instant, DiscoveryError)>,
    keys_failed: Option<(Instant, DiscoveryError)>,
    last_kid_refresh: Option<Instant>,
}

struct Slot {
    key: CacheKey,
    /// Held across a fetch so that only one runs per provider.
    fetch: tokio::sync::Mutex<()>,
    /// Never held across an `.await`.
    state: Mutex<SlotState>,
    /// For eviction past [`MAX_ENTRIES`]; written under the map lock.
    last_used: Mutex<Instant>,
}

impl Slot {
    fn state(&self) -> std::sync::MutexGuard<'_, SlotState> {
        // The state is a cache of immutable values: a panic while it was
        // held cannot leave it half-updated in a way that matters, so a
        // poisoned lock is recovered rather than propagated.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn failed_recently(
    failed: Option<(Instant, DiscoveryError)>,
    now: Instant,
) -> Option<DiscoveryError> {
    failed.and_then(|(at, e)| (now.saturating_duration_since(at) < NEGATIVE_TTL).then_some(e))
}

/// Per-instance cache of provider metadata and keys.
#[derive(Default)]
pub(crate) struct ProviderCache {
    slots: Mutex<HashMap<i64, Arc<Slot>>>,
    /// Tests move the cache's clock forward (stale limits, refresh
    /// intervals) instead of waiting.
    #[cfg(test)]
    advanced_secs: std::sync::atomic::AtomicU64,
}

impl ProviderCache {
    /// The cache's clock: the monotonic clock (plus the test offset).
    fn now(&self) -> Instant {
        let now = Instant::now();
        #[cfg(test)]
        let now = now
            .checked_add(Duration::from_secs(
                self.advanced_secs.load(std::sync::atomic::Ordering::SeqCst),
            ))
            .unwrap_or(now);
        now
    }

    /// Moves the cache's clock forward.
    #[cfg(test)]
    pub(crate) fn advance(&self, by: Duration) {
        self.advanced_secs
            .fetch_add(by.as_secs(), std::sync::atomic::Ordering::SeqCst);
    }

    fn slot(&self, key: &CacheKey) -> Arc<Slot> {
        let now = self.now();
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = slots.get(&key.provider_id)
            && slot.key == *key
        {
            *slot
                .last_used
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = now;
            return Arc::clone(slot);
        }
        // A changed provider replaces its own entry; a new one may push out
        // the least recently used (M1b L-9: bounded under admin churn and
        // across replicas, which never hear about deletions elsewhere).
        if !slots.contains_key(&key.provider_id) && slots.len() >= MAX_ENTRIES {
            let oldest = slots
                .iter()
                .min_by_key(|(_, s)| *s.last_used.lock().unwrap_or_else(PoisonError::into_inner))
                .map(|(id, _)| *id);
            if let Some(id) = oldest {
                slots.remove(&id);
            }
        }
        let slot = Arc::new(Slot {
            key: key.clone(),
            fetch: tokio::sync::Mutex::new(()),
            state: Mutex::new(SlotState::default()),
            last_used: Mutex::new(now),
        });
        slots.insert(key.provider_id, Arc::clone(&slot));
        slot
    }

    /// Entries held (tests and the resource report).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Drops a provider's entry (deleted or changed).
    pub(crate) fn forget(&self, provider_id: i64) {
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&provider_id);
    }

    pub(crate) async fn metadata(
        &self,
        http: &IdpHttp,
        key: &CacheKey,
        allow_insecure_http: bool,
    ) -> Result<Arc<Metadata>, DiscoveryError> {
        let slot = self.slot(key);
        if let Some(m) = slot
            .state()
            .metadata
            .as_ref()
            .filter(|m| m.fresh(self.now()))
        {
            return Ok(Arc::clone(&m.value));
        }
        let _flight = slot.fetch.lock().await;
        let now = self.now();
        let stale = {
            let st = slot.state();
            if let Some(m) = st.metadata.as_ref().filter(|m| m.fresh(now)) {
                return Ok(Arc::clone(&m.value));
            }
            if let Some(e) = failed_recently(st.metadata_failed, now) {
                return st
                    .metadata
                    .as_ref()
                    .filter(|m| m.usable(now))
                    .map(|m| Arc::clone(&m.value))
                    .ok_or(e);
            }
            st.metadata
                .as_ref()
                .filter(|m| m.usable(now))
                .map(|m| Arc::clone(&m.value))
        };
        match fetch_metadata(http, &key.issuer, allow_insecure_http, key.public_only).await {
            Ok(m) => {
                let m = Arc::new(m);
                let mut st = slot.state();
                st.metadata = Some(Timed {
                    value: Arc::clone(&m),
                    fetched: self.now(),
                    ttl: METADATA_TTL,
                });
                st.metadata_failed = None;
                Ok(m)
            }
            Err(e) => {
                slot.state().metadata_failed = Some((self.now(), e));
                tracing::warn!(
                    provider_id = key.provider_id,
                    reason = e.code(),
                    stale = stale.is_some(),
                    "OpenID Connect discovery failed"
                );
                stale.ok_or(e)
            }
        }
    }

    /// The provider's keys. With `unknown_kid`, refreshes them first if the
    /// last such refresh is at least [`KID_REFRESH_INTERVAL`] old; otherwise
    /// returns the cached set (the caller then refuses the token).
    pub(crate) async fn keys(
        &self,
        http: &IdpHttp,
        key: &CacheKey,
        jwks_uri: &reqwest::Url,
        reach: Reach,
        unknown_kid: bool,
    ) -> Result<Arc<Vec<Jwk>>, DiscoveryError> {
        let slot = self.slot(key);
        let wants_refresh = |st: &SlotState, now: Instant| -> bool {
            if unknown_kid {
                st.last_kid_refresh
                    .is_none_or(|t| now.saturating_duration_since(t) >= KID_REFRESH_INTERVAL)
            } else {
                st.keys.as_ref().is_none_or(|k| !k.fresh(now))
            }
        };
        {
            let st = slot.state();
            if !wants_refresh(&st, self.now())
                && let Some(k) = st.keys.as_ref().filter(|k| k.usable(self.now()))
            {
                return Ok(Arc::clone(&k.value));
            }
        }
        let _flight = slot.fetch.lock().await;
        let now = self.now();
        let stale = {
            let mut st = slot.state();
            if !wants_refresh(&st, now)
                && let Some(k) = st.keys.as_ref().filter(|k| k.usable(now))
            {
                return Ok(Arc::clone(&k.value));
            }
            let stale = st
                .keys
                .as_ref()
                .filter(|k| k.usable(now))
                .map(|k| Arc::clone(&k.value));
            if let Some(e) = failed_recently(st.keys_failed, now) {
                return stale.ok_or(e);
            }
            if unknown_kid {
                st.last_kid_refresh = Some(now);
            }
            stale
        };
        match fetch_keys(http, jwks_uri, reach).await {
            Ok((keys, ttl)) => {
                let keys = Arc::new(keys);
                let mut st = slot.state();
                st.keys = Some(Timed {
                    value: Arc::clone(&keys),
                    fetched: self.now(),
                    ttl,
                });
                st.keys_failed = None;
                Ok(keys)
            }
            Err(e) => {
                slot.state().keys_failed = Some((self.now(), e));
                tracing::warn!(
                    provider_id = key.provider_id,
                    reason = e.code(),
                    stale = stale.is_some(),
                    "OpenID Connect key set fetch failed"
                );
                stale.ok_or(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A key set server: counts fetches, can fail, can be slow.
    struct KeyServer {
        url: reqwest::Url,
        hits: Arc<AtomicUsize>,
        fail: Arc<AtomicBool>,
    }

    async fn key_server(delay_ms: u64) -> KeyServer {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let jwk = super::super::jose::testing::TestKey::es256().jwk("k1");
        let body = serde_json::json!({ "keys": [jwk] }).to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(false));
        let (h, f) = (Arc::clone(&hits), Arc::clone(&fail));
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (h, f, body) = (Arc::clone(&h), Arc::clone(&f), body.clone());
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = socket.read(&mut buf).await;
                    h.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    let resp = if f.load(Ordering::SeqCst) {
                        "HTTP/1.1 500 Oops\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    };
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        KeyServer {
            url: reqwest::Url::parse(&format!("http://{addr}/jwks")).unwrap(),
            hits,
            fail,
        }
    }

    fn insecure_http() -> IdpHttp {
        IdpHttp::new(Arc::new(super::super::config::IdentityConfig::for_tests(
            true, true,
        )))
    }

    fn cache_key(id: i64) -> CacheKey {
        CacheKey {
            provider_id: id,
            issuer: format!("http://127.0.0.1/{id}"),
            version: 1,
            public_only: false,
        }
    }

    /// Stale keys serve through a provider outage, but never past
    /// [`MAX_STALE`]; then sign-in fails closed until a fetch succeeds.
    #[tokio::test]
    async fn stale_keys_expire_after_the_limit() {
        let (cache, http, srv) = (
            ProviderCache::default(),
            insecure_http(),
            key_server(0).await,
        );
        let key = cache_key(1);
        let r = Reach::Configured;
        assert_eq!(
            cache
                .keys(&http, &key, &srv.url, r, false)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(srv.hits.load(Ordering::SeqCst), 1);
        srv.fail.store(true, Ordering::SeqCst);
        // Past the 1 h TTL: one refresh attempt fails, the stale set serves.
        cache.advance(Duration::from_secs(2 * 3600));
        assert!(cache.keys(&http, &key, &srv.url, r, false).await.is_ok());
        assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
        // Within the negative-cache minute: no new request, still stale keys.
        assert!(cache.keys(&http, &key, &srv.url, r, false).await.is_ok());
        assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
        // 47 h after the last good fetch: still served.
        cache.advance(Duration::from_secs(45 * 3600));
        assert!(cache.keys(&http, &key, &srv.url, r, false).await.is_ok());
        // Past 48 h: refused, even though a set is cached.
        cache.advance(Duration::from_secs(2 * 3600));
        assert_eq!(
            cache.keys(&http, &key, &srv.url, r, false).await.err(),
            Some(DiscoveryError::Status(500))
        );
        // Recovery: the next successful fetch is used at once.
        srv.fail.store(false, Ordering::SeqCst);
        cache.advance(NEGATIVE_TTL);
        assert!(cache.keys(&http, &key, &srv.url, r, false).await.is_ok());
    }

    /// Concurrent refreshes for one provider make one request, and unknown
    /// `kid`s refresh at most once per [`KID_REFRESH_INTERVAL`].
    #[tokio::test]
    async fn refreshes_are_single_flight_and_rate_limited() {
        let (http, srv) = (insecure_http(), key_server(150).await);
        let cache = Arc::new(ProviderCache::default());
        let http = Arc::new(http);
        let key = cache_key(2);
        let mut tasks = Vec::new();
        for _ in 0..20 {
            let (cache, http, key, url) = (
                Arc::clone(&cache),
                Arc::clone(&http),
                key.clone(),
                srv.url.clone(),
            );
            tasks.push(tokio::spawn(async move {
                cache
                    .keys(&http, &key, &url, Reach::Configured, true)
                    .await
                    .is_ok()
            }));
        }
        for t in tasks {
            assert!(t.await.unwrap());
        }
        assert_eq!(srv.hits.load(Ordering::SeqCst), 1, "single flight");
        // Another unknown kid right away: no request (rate limit).
        assert!(
            cache
                .keys(&http, &key, &srv.url, Reach::Configured, true)
                .await
                .is_ok()
        );
        assert_eq!(srv.hits.load(Ordering::SeqCst), 1);
        cache.advance(KID_REFRESH_INTERVAL);
        assert!(
            cache
                .keys(&http, &key, &srv.url, Reach::Configured, true)
                .await
                .is_ok()
        );
        assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
    }

    /// One provider's outage never touches another's cached keys.
    #[tokio::test]
    async fn providers_are_isolated() {
        let (cache, http) = (ProviderCache::default(), insecure_http());
        let (a, b) = (key_server(0).await, key_server(0).await);
        let r = Reach::Configured;
        assert!(
            cache
                .keys(&http, &cache_key(10), &a.url, r, false)
                .await
                .is_ok()
        );
        assert!(
            cache
                .keys(&http, &cache_key(11), &b.url, r, false)
                .await
                .is_ok()
        );
        a.fail.store(true, Ordering::SeqCst);
        cache.advance(Duration::from_secs(49 * 3600));
        assert!(
            cache
                .keys(&http, &cache_key(10), &a.url, r, false)
                .await
                .is_err()
        );
        // B refetches successfully on its own schedule.
        assert!(
            cache
                .keys(&http, &cache_key(11), &b.url, r, false)
                .await
                .is_ok()
        );
        assert_eq!(b.hits.load(Ordering::SeqCst), 2);
        // A changed provider (new version) starts a new entry.
        let mut changed = cache_key(11);
        changed.version = 2;
        assert!(cache.keys(&http, &changed, &b.url, r, false).await.is_ok());
        assert_eq!(b.hits.load(Ordering::SeqCst), 3);
    }

    /// M1b L-9: the cache holds at most [`MAX_ENTRIES`] providers.
    #[test]
    fn cache_entries_are_bounded() {
        let cache = ProviderCache::default();
        let n = i64::try_from(MAX_ENTRIES).unwrap();
        for id in 0..(n + 10) {
            let _ = cache.slot(&cache_key(id));
        }
        assert_eq!(cache.len(), MAX_ENTRIES);
        // The most recent entries survive.
        let last = n + 9;
        let before = cache.len();
        let _ = cache.slot(&cache_key(last));
        assert_eq!(cache.len(), before);
        cache.forget(last);
        assert_eq!(cache.len(), MAX_ENTRIES - 1);
    }

    #[test]
    fn issuer_forms() {
        assert_eq!(
            discovery_url("https://idm.example.com/oauth2/openid/cg")
                .unwrap()
                .as_str(),
            "https://idm.example.com/oauth2/openid/cg/.well-known/openid-configuration"
        );
        assert_eq!(
            discovery_url("https://auth.example.com/application/o/cg/")
                .unwrap()
                .as_str(),
            "https://auth.example.com/application/o/cg/.well-known/openid-configuration"
        );
        assert_eq!(
            normalize_issuer(
                " https://idm.example.com/oauth2/openid/cg/.well-known/openid-configuration "
            ),
            "https://idm.example.com/oauth2/openid/cg"
        );
        assert_eq!(normalize_issuer("https://a.example/"), "https://a.example/");
    }

    fn http() -> IdpHttp {
        IdpHttp::new(std::sync::Arc::new(
            super::super::config::IdentityConfig::for_tests(true, false),
        ))
    }

    fn doc(patch: serde_json::Value) -> Vec<u8> {
        let mut d = serde_json::json!({
            "issuer": "https://idm.example.com",
            "authorization_endpoint": "https://idm.example.com/ui/oauth2",
            "token_endpoint": "https://idm.example.com/oauth2/token",
            "jwks_uri": "https://idm.example.com/oauth2/openid/cg/public_key.jwk",
            "userinfo_endpoint": "https://idm.example.com/oauth2/openid/cg/userinfo",
            "code_challenge_methods_supported": ["S256"],
        });
        for (k, v) in patch.as_object().unwrap() {
            d[k] = v.clone();
        }
        d.to_string().into_bytes()
    }

    #[test]
    fn metadata_validation() {
        let h = http();
        let iss = "https://idm.example.com";
        let m = parse_metadata(
            &h,
            iss,
            &doc(serde_json::json!({})),
            false,
            Reach::Configured,
        )
        .unwrap();
        assert!(!m.iss_parameter_required);
        let m = parse_metadata(
            &h,
            iss,
            &doc(serde_json::json!({ "authorization_response_iss_parameter_supported": true })),
            false,
            Reach::Configured,
        )
        .unwrap();
        assert!(m.iss_parameter_required);
        let cases = [
            (
                serde_json::json!({ "issuer": "https://evil.example.com" }),
                DiscoveryError::IssuerMismatch,
            ),
            (
                serde_json::json!({ "issuer": "https://idm.example.com/" }),
                DiscoveryError::IssuerMismatch,
            ),
            (
                serde_json::json!({ "jwks_uri": "https://169.254.169.254/keys" }),
                DiscoveryError::Http(HttpError::Refused),
            ),
            (
                serde_json::json!({ "token_endpoint": "http://idm.example.com/token" }),
                DiscoveryError::Http(HttpError::InvalidUrl),
            ),
            (
                serde_json::json!({ "userinfo_endpoint": "https://[fd00:ec2::254]/" }),
                DiscoveryError::Http(HttpError::Refused),
            ),
            (
                serde_json::json!({ "authorization_endpoint": "javascript:alert(1)" }),
                DiscoveryError::InvalidEndpoint,
            ),
            (
                serde_json::json!({ "code_challenge_methods_supported": ["plain"] }),
                DiscoveryError::PkceUnsupported,
            ),
            (
                serde_json::json!({ "jwks_uri": 5 }),
                DiscoveryError::InvalidDocument,
            ),
        ];
        for (patch, want) in cases {
            assert_eq!(
                parse_metadata(&h, iss, &doc(patch.clone()), false, Reach::Configured).unwrap_err(),
                want,
                "{patch}"
            );
        }
        // Without the field, S256 is still sent (Entra does not advertise it).
        let mut d: serde_json::Value = serde_json::from_slice(&doc(serde_json::json!({}))).unwrap();
        d.as_object_mut()
            .unwrap()
            .remove("code_challenge_methods_supported");
        assert!(
            parse_metadata(&h, iss, d.to_string().as_bytes(), false, Reach::Configured).is_ok()
        );
    }
}
