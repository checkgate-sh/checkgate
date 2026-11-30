//! Liveness, readiness, and graceful shutdown.
//!
//! - `GET /health/live`: the process is serving requests. Never consults a
//!   dependency, so a PostgreSQL or Redis outage cannot get healthy pods
//!   restarted in a loop.
//! - `GET /health/ready`: whether this instance should receive traffic.
//!   PostgreSQL is required (every read and write goes to it). Redis is not
//!   by default: without it, writes still commit and are delivered locally,
//!   and other instances recover through reconciliation, so the instance is
//!   reported `degraded` but kept in service. `READY_REQUIRES_REDIS=true`
//!   makes a lost Redis subscription fail readiness instead. A draining
//!   instance is never ready. The database probe (`SELECT 1`, 2 s timeout)
//!   is cached for [`READY_DB_CACHE`] (1 s) and concurrent callers share one
//!   in-flight probe, so frequent or bursty probes cost at most one query per
//!   second per instance. Readiness therefore reports a lost database within
//!   cache + timeout (≤ 3 s) and a recovered one within about 1 s.
//! - `GET /health`: unchanged plain `OK`, kept for existing probes.
//!
//! Shutdown (SIGTERM/SIGINT): readiness fails at once; after
//! `SHUTDOWN_DRAIN_DELAY_SECS` (time for load balancers to notice) every SSE
//! stream is closed and background tasks are cancelled; in-flight requests
//! get until `SHUTDOWN_GRACE_PERIOD_SECS` after the signal, then the process
//! exits regardless.

use crate::state::AppState;
use axum::{Json, extract::State, http::StatusCode};
use futures_util::FutureExt as _;
use futures_util::future::{BoxFuture, Shared};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tracing::info;

const DEPENDENCY_CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a database probe result answers `/health/ready` (both outcomes:
/// an outage is exactly when probes must not multiply).
pub const READY_DB_CACHE: Duration = Duration::from_secs(1);

type Probe = Shared<BoxFuture<'static, bool>>;

/// The cached result of the readiness database probe, and the probe in
/// flight. The mutex is only held to read or swap these fields, never across
/// the query: the probe runs in its own task, so a caller that gives up (the
/// request is cancelled) cannot strand it, and every waiter shares its result.
#[derive(Default)]
struct DbProbe {
    state: std::sync::Mutex<DbProbeState>,
}

#[derive(Default)]
struct DbProbeState {
    /// When the last probe finished, and whether the database answered.
    last: Option<(Instant, bool)>,
    /// The running probe and an id, so only it clears itself.
    in_flight: Option<(u64, Probe)>,
    next_id: u64,
}

impl DbProbe {
    fn lock(&self) -> std::sync::MutexGuard<'_, DbProbeState> {
        // The guarded fields are plain values with no invariant spanning
        // them; a panic elsewhere cannot leave them half-updated.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the database answers, at most one query per [`READY_DB_CACHE`].
    async fn check(
        self: &std::sync::Arc<Self>,
        db: &sqlx::PgPool,
        metrics: &std::sync::Arc<crate::metrics::Metrics>,
    ) -> bool {
        let (db, metrics) = (db.clone(), std::sync::Arc::clone(metrics));
        self.check_with(move || async move {
            metrics.readiness_db_probes.inc();
            matches!(
                tokio::time::timeout(
                    DEPENDENCY_CHECK_TIMEOUT,
                    sqlx::query("SELECT 1").execute(&db)
                )
                .await,
                Ok(Ok(_))
            )
        })
        .await
    }

    /// [`Self::check`] with the probe itself supplied by the caller: `run`
    /// is started (in its own task) only when no cached result is fresh and
    /// no probe is in flight.
    async fn check_with<F, Fut>(self: &std::sync::Arc<Self>, run: F) -> bool
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = bool> + Send + 'static,
    {
        let probe = {
            let mut state = self.lock();
            if let Some((at, ok)) = state.last
                && at.elapsed() < READY_DB_CACHE
            {
                return ok;
            }
            if let Some((_, probe)) = &state.in_flight {
                probe.clone()
            } else {
                let id = state.next_id;
                state.next_id = state.next_id.wrapping_add(1);
                let this = std::sync::Arc::clone(self);
                let fut = run();
                let task = tokio::spawn(async move {
                    let ok = fut.await;
                    let mut state = this.lock();
                    state.last = Some((Instant::now(), ok));
                    if state.in_flight.as_ref().is_some_and(|(i, _)| *i == id) {
                        state.in_flight = None;
                    }
                    ok
                });
                // A probe task that panicked or was aborted reports unready
                // once and clears itself, so the next caller probes again
                // instead of waiting on a result that never comes.
                let this = std::sync::Arc::clone(self);
                let probe = async move {
                    task.await.unwrap_or_else(|_| {
                        let mut state = this.lock();
                        state.last = Some((Instant::now(), false));
                        if state.in_flight.as_ref().is_some_and(|(i, _)| *i == id) {
                            state.in_flight = None;
                        }
                        false
                    })
                }
                .boxed()
                .shared();
                state.in_flight = Some((id, probe.clone()));
                probe
            }
        };
        probe.await
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LifecycleConfig {
    pub drain_delay: Duration,
    pub grace_period: Duration,
    pub ready_requires_redis: bool,
}

impl LifecycleConfig {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let secs = |name: &str, default: u64| -> Result<Duration, String> {
            match lookup(name) {
                None => Ok(Duration::from_secs(default)),
                Some(v) => v
                    .trim()
                    .parse::<u64>()
                    .map(Duration::from_secs)
                    .map_err(|_| format!("{name} must be a non-negative integer, got {v:?}")),
            }
        };
        let drain_delay = secs("SHUTDOWN_DRAIN_DELAY_SECS", 0)?;
        let grace_period = secs("SHUTDOWN_GRACE_PERIOD_SECS", 20)?;
        if drain_delay > grace_period {
            return Err(
                "SHUTDOWN_DRAIN_DELAY_SECS must not exceed SHUTDOWN_GRACE_PERIOD_SECS".into(),
            );
        }
        let ready_requires_redis = match lookup("READY_REQUIRES_REDIS").as_deref().map(str::trim) {
            None | Some("" | "false" | "0") => false,
            Some("true" | "1") => true,
            Some(other) => {
                return Err(format!(
                    "READY_REQUIRES_REDIS must be true or false, got {other:?}"
                ));
            }
        };
        Ok(Self {
            drain_delay,
            grace_period,
            ready_requires_redis,
        })
    }
}

pub struct Lifecycle {
    pub config: LifecycleConfig,
    draining: AtomicBool,
    db_probe: std::sync::Arc<DbProbe>,
    /// Fired when SSE streams and background tasks must stop.
    pub shutdown: CancellationToken,
}

impl Lifecycle {
    pub fn new(config: LifecycleConfig) -> Self {
        Self {
            config,
            draining: AtomicBool::new(false),
            db_probe: std::sync::Arc::default(),
            shutdown: CancellationToken::new(),
        }
    }

    pub fn is_ready(&self) -> bool {
        !self.draining.load(Ordering::Acquire)
    }

    pub fn begin_drain(&self) {
        self.draining.store(true, Ordering::Release);
    }
}

pub async fn live() -> Json<Value> {
    Json(json!({ "status": "alive" }))
}

pub async fn ready(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    if !state.lifecycle.is_ready() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "draining" })),
        );
    }
    let database_ok = state
        .lifecycle
        .db_probe
        .check(&state.db, &state.metrics)
        .await;
    state.metrics.db_up.set(i64::from(database_ok));
    let redis_ok = state.metrics.redis_subscriber_connected.get() == 1;
    let ready = database_ok && (redis_ok || !state.lifecycle.config.ready_requires_redis);
    let status = match (ready, redis_ok) {
        (false, _) => "unavailable",
        (true, true) => "ready",
        (true, false) => "degraded",
    };
    (
        if ready {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(json!({
            "status": status,
            "checks": {
                "database": if database_ok { "ok" } else { "unavailable" },
                "redis": if redis_ok { "ok" } else { "unavailable" },
            }
        })),
    )
}

#[allow(
    clippy::expect_used,
    reason = "process startup: a kernel that will not install a signal handler is a fatal, non-recoverable condition and there is no request in flight to fail"
)]
pub async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => info!(signal = "SIGINT", "Shutdown requested"),
        () = terminate => info!(signal = "SIGTERM", "Shutdown requested"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review finding 8 (0.2.1): a probe task that panics must not leave
    /// readiness stuck. It reports unready once (cached for
    /// `READY_DB_CACHE`), then the next check probes again.
    #[tokio::test]
    async fn readiness_probe_recovers_after_the_probe_task_panics() {
        let probe = std::sync::Arc::new(DbProbe::default());
        let panicked = probe
            .check_with(|| async {
                panic!("probe task panicked (test)");
            })
            .await;
        assert!(!panicked, "a panicked probe must report unready");
        assert!(
            probe.lock().in_flight.is_none(),
            "a panicked probe must not stay in flight"
        );
        // Within the cache window the unready result is reused, not re-probed.
        assert!(!probe.check_with(|| async { true }).await);
        tokio::time::sleep(READY_DB_CACHE + Duration::from_millis(50)).await;
        assert!(
            probe.check_with(|| async { true }).await,
            "readiness stayed stuck after a probe task panic"
        );
    }

    /// Concurrent callers share one probe in flight.
    #[tokio::test]
    async fn concurrent_checks_share_one_probe() {
        let probe = std::sync::Arc::new(DbProbe::default());
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut waiters = Vec::new();
        for _ in 0..50 {
            let (probe, runs) = (std::sync::Arc::clone(&probe), std::sync::Arc::clone(&runs));
            waiters.push(tokio::spawn(async move {
                probe
                    .check_with(move || async move {
                        runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        true
                    })
                    .await
            }));
        }
        for w in waiters {
            assert!(w.await.unwrap());
        }
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn config_defaults_and_validation() {
        let c = LifecycleConfig::from_lookup(|_| None).unwrap();
        assert_eq!(c.drain_delay, Duration::ZERO);
        assert_eq!(c.grace_period, Duration::from_secs(20));
        assert!(!c.ready_requires_redis);
        let set = |pairs: &'static [(&'static str, &'static str)]| {
            LifecycleConfig::from_lookup(move |n| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == n)
                    .map(|(_, v)| v.to_string())
            })
        };
        assert!(
            set(&[("READY_REQUIRES_REDIS", "true")])
                .unwrap()
                .ready_requires_redis
        );
        assert!(set(&[("READY_REQUIRES_REDIS", "maybe")]).is_err());
        assert!(set(&[("SHUTDOWN_DRAIN_DELAY_SECS", "30")]).is_err());
        assert!(set(&[("SHUTDOWN_GRACE_PERIOD_SECS", "-1")]).is_err());
    }
}
