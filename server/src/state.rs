use axum::extract::FromRef;
use axum_extra::extract::cookie::Key;
use dashmap::DashMap;
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::{RwLock, broadcast};

use crate::ingest_quota::IngestQuota;
use crate::lifecycle::Lifecycle;
use crate::metrics::Metrics;
use crate::stream::SseLimits;
use crate::sync::{SyncEvent, SyncState};

/// A single SDK key row loaded from the database.
#[derive(Clone)]
pub struct SdkKeyEntry {
    pub id: i64,
    pub name: String,
    pub value: String,
    /// UUID of the environment this key is scoped to (used for SSE stream filtering).
    /// `None` for legacy env-var keys that carry no environment scope.
    pub environment_id: Option<String>,
}

/// The key value (including the operator's `SDK_KEY`) never appears in debug
/// output (M8, review C-I1).
impl std::fmt::Debug for SdkKeyEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SdkKeyEntry")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .field("environment_id", &self.environment_id)
            .finish()
    }
}

/// Live SSE connection tracked in-memory for the SDK health dashboard.
#[derive(Clone, Debug)]
pub struct ConnectedClient {
    /// Random UUID assigned when the connection opens.
    pub connection_id: String,
    /// Environment the client is scoped to (None for session-auth / dashboard connections).
    pub environment_id: Option<String>,
    /// Human-readable SDK key name resolved at connect time.
    pub sdk_key_name: Option<String>,
    /// Client address, as resolved by `crate::client_ip`.
    pub client_ip: std::net::IpAddr,
    /// Unix timestamp (seconds) when the connection was established.
    pub connected_at: i64,
    /// Highest flag revision this server has written to the stream (the
    /// bootstrap replay, then each change event); -1 before the replay was
    /// sent. Delivery as the server sees it — not proof the SDK applied it.
    pub last_delivered_revision: Arc<std::sync::atomic::AtomicI64>,
}

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub redis_client: redis::Client,
    /// Shared Redis connection for pub/sub publishes. A `ConnectionManager`
    /// reconnects by itself after the connection breaks.
    pub redis_conn: ConnectionManager,
    /// Set while a publish has failed and a `RESYNC` broadcast is still being
    /// retried (see `flags::publish_update`).
    pub resync_pending: Arc<AtomicBool>,
    /// Broadcast channel: change events relayed by `sync::relay` (from the
    /// Redis subscriber, or locally after a failed publish or a resync);
    /// each SSE handler subscribes instead of opening its own Redis connection.
    pub flag_tx: broadcast::Sender<Arc<SyncEvent>>,
    /// Relay index and reconciliation settings (see `crate::sync`).
    pub sync: Arc<SyncState>,
    pub metrics: Arc<Metrics>,
    /// Readiness, draining and the shutdown signal for streams and tasks.
    pub lifecycle: Arc<Lifecycle>,
    /// SSE connection cap and bootstrap concurrency.
    pub sse_limits: Arc<SseLimits>,
    /// Local key-management cache. Authentication always checks PostgreSQL.
    pub sdk_keys: Arc<RwLock<Vec<SdkKeyEntry>>>,
    /// Encryption key for `PrivateCookieJar`. Derived from `SESSION_SECRET` env var.
    pub session_key: Key,
    /// Session lifetimes, cookie name and the legacy-cookie cutoff.
    pub sessions: Arc<crate::sessions::SessionConfig>,
    /// Live SSE connections keyed by connection_id. Per-instance only: each
    /// server reports its own clients on the SDK health page.
    pub connected_clients: Arc<DashMap<String, ConnectedClient>>,
    /// Shared HTTP client for outbound webhook delivery.
    pub webhook_client: reqwest::Client,
    /// OpenID Connect: settings, the provider HTTP client (built on first
    /// use) and the metadata and key cache.
    pub(crate) identity: Arc<crate::identity::Identity>,
    /// Operator-configured `SETUP_TOKEN`; `None` means per-instance generated
    /// tokens, verified by hash against `settings` (see `crate::setup`).
    pub setup_token: Option<Arc<str>>,
    /// Per-credential analytics ingest quota, shared through Redis.
    pub ingest_quota: Arc<IngestQuota>,
}

/// Allows `PrivateCookieJar` extractors to pull the key out of `AppState` automatically.
impl FromRef<AppState> for Key {
    fn from_ref(state: &AppState) -> Self {
        state.session_key.clone()
    }
}
