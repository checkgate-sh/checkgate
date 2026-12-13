use crate::auth::{AuthContext, get_session_claims};
use crate::client_ip::ClientIp;
use crate::metrics::{DisconnectReason, Metrics, RejectReason};
use crate::state::SdkKeyEntry;
use crate::state::{AppState, ConnectedClient};
use crate::sync::EventKind;
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
};
use checkgate_core::evaluator::TargetingRule;
use dashmap::DashMap;
use futures_util::stream::Stream;
use rand::RngExt as _;
use sqlx::Row;
use sqlx::types::Json as DbJson;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast};
use tracing::{info, warn};

/// Admission control for SSE streams and full-environment reads.
///
/// - At most `SSE_MAX_CONNECTIONS` streams are open per instance (default
///   10 000; `0` = unlimited). Beyond that, `/stream` answers 503 with
///   `Retry-After`; SDKs back off and, after repeated failures, poll
///   `/flags/snapshot` instead.
/// - At most `SSE_BOOTSTRAP_CONCURRENCY` bootstraps and snapshots read
///   PostgreSQL at once (default: half of `DB_MAX_CONNECTIONS`, at least 1),
///   so a reconnect wave cannot take every pool connection from the REST API.
///   A request that waits longer than `SSE_BOOTSTRAP_QUEUE_TIMEOUT_SECS`
///   (default 10) for a slot gets 503 with `Retry-After`.
/// - A stream that has been quiet for `SSE_HEARTBEAT_INTERVAL_SECS` (default
///   15, 1–300) gets an `event: heartbeat`. The interval is announced in the
///   `connected` event (`heartbeat_ms`), so SDKs can treat a stream that
///   stays silent for several intervals as dead and reconnect.
pub struct SseLimits {
    max_connections: Option<usize>,
    active: AtomicUsize,
    bootstrap: Arc<Semaphore>,
    bootstrap_wait: Duration,
    heartbeat: Duration,
    session_recheck: Duration,
}

/// Bounds of `SSE_SESSION_RECHECK_SECS`.
const SESSION_RECHECK_SECS_RANGE: std::ops::RangeInclusive<u64> = 1..=3600;

/// Bounds of `SSE_HEARTBEAT_INTERVAL_SECS`. Below 1 s the heartbeat is load,
/// not liveness; above 300 s common proxies close the idle stream first.
const HEARTBEAT_SECS_RANGE: std::ops::RangeInclusive<u64> = 1..=300;

impl SseLimits {
    pub fn from_env(db_max_connections: u32) -> Result<Self, String> {
        Self::from_lookup(db_max_connections, |n| std::env::var(n).ok())
    }

    fn from_lookup(
        db_max_connections: u32,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let read = |name: &str, default: u64| -> Result<u64, String> {
            match lookup(name) {
                None => Ok(default),
                Some(v) => v
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| format!("{name} must be a non-negative integer, got {v:?}")),
            }
        };
        let max = read("SSE_MAX_CONNECTIONS", 10_000)?;
        let concurrency = read(
            "SSE_BOOTSTRAP_CONCURRENCY",
            u64::from((db_max_connections / 2).max(1)),
        )?;
        if concurrency == 0 {
            return Err("SSE_BOOTSTRAP_CONCURRENCY must be at least 1".into());
        }
        let wait = read("SSE_BOOTSTRAP_QUEUE_TIMEOUT_SECS", 10)?;
        let heartbeat = read("SSE_HEARTBEAT_INTERVAL_SECS", 15)?;
        if !HEARTBEAT_SECS_RANGE.contains(&heartbeat) {
            return Err(format!(
                "SSE_HEARTBEAT_INTERVAL_SECS must be between {} and {}, got {heartbeat}",
                HEARTBEAT_SECS_RANGE.start(),
                HEARTBEAT_SECS_RANGE.end()
            ));
        }
        let recheck = read("SSE_SESSION_RECHECK_SECS", 30)?;
        if !SESSION_RECHECK_SECS_RANGE.contains(&recheck) {
            return Err(format!(
                "SSE_SESSION_RECHECK_SECS must be between {} and {}, got {recheck}",
                SESSION_RECHECK_SECS_RANGE.start(),
                SESSION_RECHECK_SECS_RANGE.end()
            ));
        }
        let to_usize = |v: u64| usize::try_from(v).unwrap_or(usize::MAX);
        Ok(Self {
            max_connections: (max > 0).then(|| to_usize(max)),
            active: AtomicUsize::new(0),
            bootstrap: Arc::new(Semaphore::new(
                to_usize(concurrency).min(Semaphore::MAX_PERMITS),
            )),
            bootstrap_wait: Duration::from_secs(wait),
            heartbeat: Duration::from_secs(heartbeat),
            session_recheck: Duration::from_secs(recheck),
        })
    }

    /// How often a long-lived authenticated response re-checks its caller
    /// (`SSE_SESSION_RECHECK_SECS`): streams, and audit exports.
    pub(crate) fn session_recheck(&self) -> Duration {
        self.session_recheck
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    /// Reserves a stream slot, or `None` at capacity.
    fn try_reserve(self: &Arc<Self>) -> Option<StreamSlot> {
        let limits = Arc::clone(self);
        self.active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                match self.max_connections {
                    Some(max) if n >= max => None,
                    _ => n.checked_add(1),
                }
            })
            .ok()
            .map(|_| StreamSlot { limits })
    }

    /// Waits (bounded) for a bootstrap slot.
    async fn bootstrap_permit(&self) -> Option<OwnedSemaphorePermit> {
        tokio::time::timeout(
            self.bootstrap_wait,
            Arc::clone(&self.bootstrap).acquire_owned(),
        )
        .await
        .ok()
        .and_then(Result::ok)
    }
}

/// One reserved stream; released on drop.
struct StreamSlot {
    limits: Arc<SseLimits>,
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        self.limits.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 503 with a `Retry-After` jittered over a few seconds, so refused clients
/// do not come back in lockstep.
fn unavailable(message: &str) -> Response {
    let retry_after = rand::rng().random_range(2u32..=10);
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({ "error": message, "retry_after_seconds": retry_after })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(retry_after));
    response
}

/// Unregisters the client from the health dashboard, releases its stream
/// slot and records why it ended — when the stream is dropped, whether or
/// not it was ever polled.
struct ConnectionGuard {
    clients: Arc<DashMap<String, ConnectedClient>>,
    connection_id: String,
    metrics: Arc<Metrics>,
    reason: DisconnectReason,
    _slot: StreamSlot,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.clients.remove(&self.connection_id);
        self.metrics.disconnect(self.reason);
        info!(
            connection_id = %self.connection_id,
            reason = ?self.reason,
            "SSE client disconnected"
        );
    }
}

fn random_connection_id() -> String {
    let mut bytes = [0u8; 8];
    rand::rng().fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a session- or token-authenticated stream (a person, not an SDK key)
/// was allowed to see when it opened. Streams authenticate once, so the
/// stream itself must notice when that access ends:
///
/// - **Member removal** publishes an [`EventKind::RevokeMember`] through Redis
///   (`api::projects::remove_member`); every instance closes that user's
///   streams covering the project, and no one else's.
/// - **Credential changes** (a session or token revoked, the password
///   changed, the account disabled or deleted) publish an
///   [`EventKind::RecheckAccess`] for the user: every instance re-checks that
///   user's streams at once, and closes those whose credential ended.
/// - **Group changes** (M4: someone removed from a group, a group's project
///   role changed or removed, a group deleted, a provider mapping removed, a
///   sign-in that dropped external groups) publish one
///   [`EventKind::RecheckAccess`] for up to 500 affected users: their streams
///   are re-checked against effective grants (direct and group). An external
///   membership that expires is caught by the periodic recheck.
/// - **Backstop:** Redis Pub/Sub is at-most-once, so every
///   `SSE_SESSION_RECHECK_SECS` (default 30, jittered) the stream re-reads the
///   user's role and effective grants (direct memberships and unexpired
///   group grants) and closes if any project it covers is no longer readable, if the account is disabled, if its session was revoked
///   or expired (absolute or idle), or if its personal access token has been
///   revoked or expired, or (M5) the single sign-on policy now refuses it. A
///   lost signal
///   therefore leaves access open for at most that interval. A database error
///   keeps the stream (it grants nothing new) and is retried next interval.
///
/// The reconnect is authorized afresh: a user left with no readable
/// environment gets `403`.
struct StreamScope {
    user_id: i64,
    /// Workspace admins read every environment regardless of membership.
    admin: bool,
    projects: HashSet<String>,
    /// Unix seconds; `i64::MAX` for a token that never expires.
    expires_at: i64,
    /// The personal access token the stream was opened with, if any: the
    /// recheck also closes the stream once the token is revoked.
    token_id: Option<i64>,
    /// Opened by a service account (M5) with this token: `user_id` is the
    /// service account's id, and the recheck reads the service account,
    /// its grants and this token instead.
    service_token_id: Option<i64>,
    /// The dashboard session the stream was opened with, if any: the recheck
    /// also closes the stream once the session ends.
    session_id: Option<i64>,
}

impl StreamScope {
    fn revoked_by(&self, revocation: &crate::sync::Revocation) -> bool {
        !self.admin
            && self.user_id == revocation.user_id
            && self.projects.contains(&revocation.project_id)
    }

    /// Whether the stream may stay open. `Err` = could not tell (keep it).
    async fn still_authorized(&self, db: &sqlx::PgPool) -> Result<bool, ()> {
        if self.expires_at <= unix_now() {
            return Ok(false);
        }
        let projects: Vec<String> = self.projects.iter().cloned().collect();
        if let Some(token_id) = self.service_token_id {
            // A service account: enabled, its token live, and a readable
            // grant in every project the stream covers.
            let row: Option<(i64, bool)> = tokio::time::timeout(
                Duration::from_secs(2),
                sqlx::query_as(concat!(
                    "SELECT (SELECT count(DISTINCT s.project_id) \
                       FROM service_account_project_roles s JOIN roles r ON r.id = s.role_id \
                      WHERE s.service_account_id = sa.id AND s.project_id::text = ANY($2) AND ",
                    crate::authz::role_reads_project_sql!(),
                    "), ",
                    crate::auth::service_token_live_sql!("$3"),
                    " FROM service_accounts sa WHERE sa.id = $1 AND sa.disabled_at IS NULL"
                ))
                .bind(self.user_id)
                .bind(&projects)
                .bind(token_id)
                .fetch_optional(db),
            )
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
            return Ok(row.is_some_and(|(members, token_live)| {
                token_live && usize::try_from(members).unwrap_or(0) >= self.projects.len()
            }));
        }
        let row: Option<(String, i64, bool)> = tokio::time::timeout(
            Duration::from_secs(2),
            sqlx::query_as(concat!(
                "SELECT u.role, (SELECT count(DISTINCT g.project_id) FROM ",
                crate::authz::effective_grants_sql!(),
                " g JOIN roles r ON r.id = g.role_id \
                   WHERE g.user_id = u.id AND g.project_id::text = ANY($2) AND ",
                crate::authz::role_reads_project_sql!(),
                "), ",
                crate::auth::user_credential_live_sql!("$3", "$4"),
                " FROM users u WHERE u.id = $1 AND u.disabled_at IS NULL"
            ))
            .bind(self.user_id)
            .bind(&projects)
            .bind(self.token_id)
            .bind(self.session_id)
            .fetch_optional(db),
        )
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
        let Some((role, members, credential_valid)) = row else {
            return Ok(false); // the user was deleted or disabled
        };
        if !credential_valid {
            return Ok(false); // the session or token ended
        }
        if crate::authz::WorkspaceRole::from_stored(&role) == crate::authz::WorkspaceRole::Admin {
            return Ok(true);
        }
        if self.admin {
            // Demoted: the stream was scoped to every environment.
            return Ok(false);
        }
        Ok(usize::try_from(members).unwrap_or(0) >= self.projects.len())
    }
}

#[allow(
    clippy::cast_possible_wrap,
    reason = "seconds since the Unix epoch; wrapping i64 would require a clock set beyond the year 292 billion"
)]
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": "No access to any environment." })),
    )
        .into_response()
}

/// What the stream loop does next.
enum Step {
    /// A change event's payload and its revision (absent from old publishers).
    Forward(String, Option<i64>),
    Wait,
    End(DisconnectReason),
}

#[allow(
    clippy::result_large_err,
    reason = "axum handler: the error is the response itself, built once per refused request"
)]
pub async fn sse_handler(
    ClientIp(client_ip): ClientIp,
    State(state): State<AppState>,
    ctx: AuthContext,
    req: axum::http::Request<axum::body::Body>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, Response> {
    let metrics = Arc::clone(&state.metrics);
    if !state.lifecycle.is_ready() {
        metrics.reject(RejectReason::draining);
        return Err(unavailable("This instance is shutting down."));
    }
    let Some(slot) = state.sse_limits.try_reserve() else {
        metrics.reject(RejectReason::capacity);
        warn!(client_ip = %client_ip, "SSE connection refused — instance at SSE_MAX_CONNECTIONS");
        return Err(unavailable("Too many open streams on this instance."));
    };
    let internal = || {
        metrics.reject(RejectReason::bootstrap_error);
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    };

    let sdk_key = req.extensions().get::<SdkKeyEntry>();
    let environment_id = sdk_key.and_then(|key| key.environment_id.clone());
    let sdk_key_name = sdk_key.map(|key| key.name.clone());
    let claims = get_session_claims(&ctx);
    let token_expires_at = crate::auth::credential_expires_at(&ctx);

    let started = Instant::now();
    let Some(permit) = state.sse_limits.bootstrap_permit().await else {
        metrics.reject(RejectReason::bootstrap_busy);
        warn!(client_ip = %client_ip, "SSE bootstrap queue full — refusing connection");
        return Err(unavailable("Server busy; retry shortly."));
    };
    // Subscribe before reading what the caller may see. Subscribing first
    // means no event committed after the snapshot is missed, and a member
    // removal committed after the access read publishes its revocation after
    // this point, so this stream receives it.
    let rx = state.flag_tx.subscribe();
    let mut scope: Option<StreamScope> = None;
    let env_ids: Vec<String> = if let Some(env_id) = &environment_id {
        vec![env_id.clone()]
    } else if let Some(claims) = &claims {
        let rows: Vec<(String, String)> = sqlx::query_as(concat!(
            "SELECT e.id::text, e.project_id::text FROM environments e WHERE $2 = 'admin' OR EXISTS( \
             SELECT 1 FROM ",
            crate::authz::effective_grants_sql!(),
            " g JOIN roles r ON r.id = g.role_id \
             WHERE g.project_id = e.project_id AND g.user_id = $1 AND ",
            crate::authz::role_reads_project_sql!(),
            ")"
        )).bind(claims.user_id).bind(&claims.role).fetch_all(&state.db).await
            .map_err(|_| internal())?;
        let admin = crate::authz::is_workspace_admin(claims);
        if rows.is_empty() && !admin {
            metrics.reject(RejectReason::forbidden);
            return Err(forbidden());
        }
        scope = Some(StreamScope {
            user_id: claims.user_id,
            admin,
            projects: rows.iter().map(|(_, project)| project.clone()).collect(),
            expires_at: token_expires_at,
            token_id: crate::auth::pat_id(&ctx),
            service_token_id: crate::auth::token(&ctx)
                .and_then(|(kind, id)| (kind == crate::auth::Principal::Service).then_some(id)),
            session_id: crate::auth::session(&ctx).and_then(|c| c.session_id),
        });
        rows.into_iter().map(|(env, _)| env).collect()
    } else {
        // Only validated legacy SDK_KEY credentials have unscoped machine access.
        sqlx::query_scalar("SELECT id::text FROM environments")
            .fetch_all(&state.db)
            .await
            .map_err(|_| internal())?
    };
    // The middleware read the credential before `rx` existed, and this
    // handler may then have waited up to SSE_BOOTSTRAP_QUEUE_TIMEOUT_SECS for
    // a permit: a session or token revoked meanwhile published its
    // RECHECK_ACCESS before this stream could hear it. Check once now; any
    // later revocation reaches `rx` (review M8, B1).
    if let Some(s) = &scope {
        match s.still_authorized(&state.db).await {
            Ok(true) => {}
            Ok(false) => {
                metrics.reject(RejectReason::forbidden);
                return Err(forbidden());
            }
            Err(()) => return Err(internal()),
        }
    }
    let allowed_envs: HashSet<String> = env_ids.iter().cloned().collect();
    // Read bootstrap before opening the stream. A query failure must not signal an empty, ready store.
    let mut bootstrap = Vec::new();
    let mut flag_count = 0usize;
    // Highest revision in the replay, for the SDK health page.
    let mut bootstrap_revision: i64 = -1;
    // One consistent snapshot: each flag's revision must match the segments it
    // is expanded with, and a tombstone must not race the flags it shadows.
    let mut tx = state.db.begin().await.map_err(|_| internal())?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    for env_id in &env_ids {
        let segments = crate::api::segments::load_env_segments(env_id, &mut *tx)
            .await
            .map_err(|_| internal())?;
        let rows = sqlx::query(
            "SELECT data, revision FROM flags WHERE environment_id = $1::uuid ORDER BY key",
        )
        .bind(env_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| internal())?;
        for row in rows {
            let DbJson(flag) = row
                .try_get::<DbJson<checkgate_core::evaluator::Flag>, _>("data")
                .map_err(|_| internal())?;
            let revision: i64 = row.try_get("revision").map_err(|_| internal())?;
            let flag = crate::api::segments::expand_flag_with_segments(flag, &segments);
            bootstrap_revision = bootstrap_revision.max(revision);
            bootstrap.push(crate::api::flags::upsert_message(env_id, &flag, revision));
            flag_count = flag_count.saturating_add(1);
        }
        // Recently deleted flags, so a change event published before the
        // delete but delivered after this bootstrap can't bring one back.
        let tombstones = sqlx::query(
            "SELECT t.key, t.revision FROM flag_tombstones t \
             WHERE t.environment_id = $1::uuid AND NOT EXISTS ( \
                 SELECT 1 FROM flags f WHERE f.environment_id = t.environment_id AND f.key = t.key) \
             ORDER BY t.key",
        )
        .bind(env_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| internal())?;
        for row in tombstones {
            let key: String = row.try_get("key").map_err(|_| internal())?;
            let revision: i64 = row.try_get("revision").map_err(|_| internal())?;
            bootstrap_revision = bootstrap_revision.max(revision);
            bootstrap.push(crate::api::flags::delete_message(env_id, &key, revision));
        }
    }
    tx.commit().await.map_err(|_| internal())?;
    drop(permit);
    metrics
        .sse_bootstrap_duration
        .observe(started.elapsed().as_secs_f64());

    // Register this connection for the SDK health dashboard.
    let connection_id = random_connection_id();
    let delivered = Arc::new(std::sync::atomic::AtomicI64::new(-1));
    let connected_at = unix_now();

    state.connected_clients.insert(
        connection_id.clone(),
        ConnectedClient {
            connection_id: connection_id.clone(),
            environment_id: environment_id.clone(),
            sdk_key_name: sdk_key_name.clone(),
            client_ip,
            connected_at,
            last_delivered_revision: Arc::clone(&delivered),
        },
    );
    metrics.sse_connections.inc();

    info!(
        client_ip = %client_ip,
        connection_id = %connection_id,
        environment_id = ?environment_id,
        sdk_key_name = ?sdk_key_name,
        bootstrap_flags = flag_count,
        bootstrap_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "SSE client connected"
    );

    // Created here, not inside the stream, so dropping a stream that was
    // never polled still unregisters the client and frees its slot.
    let mut guard = ConnectionGuard {
        clients: Arc::clone(&state.connected_clients),
        connection_id,
        metrics: Arc::clone(&metrics),
        reason: DisconnectReason::client,
        _slot: slot,
    };
    let mut rx = rx;
    let shutdown = state.lifecycle.shutdown.clone();
    let spread = state.sync.config.resync_spread;
    let heartbeat = state.sse_limits.heartbeat;
    let heartbeat_ms = u64::try_from(heartbeat.as_millis()).unwrap_or(u64::MAX);
    let db = state.db.clone();
    // The first check lands at a random point of the first interval, so
    // streams opened together do not query together.
    let mut recheck = scope.as_ref().map(|_| {
        let period = state.sse_limits.session_recheck;
        let first = period.mul_f64(rand::rng().random_range(0.5..=1.0));
        let now = tokio::time::Instant::now();
        tokio::time::interval_at(now.checked_add(first).unwrap_or(now), period)
    });

    let stream = async_stream::stream! {
        // Announce the resolved environment so SDK clients know where to report
        // impressions (POST /api/environments/{environment_id}/impressions).
        // `null` for session-auth (dashboard) connections, which do not report.
        // `heartbeat_ms` is the longest this stream stays silent while healthy:
        // SDKs derive their dead-stream deadline from it. SDKs that predate it
        // ignore the field.
        let connected_payload = serde_json::json!({
            "environment_id": environment_id.clone(),
            "heartbeat_ms": heartbeat_ms,
        })
        .to_string();
        yield Ok(Event::default().event("connected").data(connected_payload));

        for payload in bootstrap {
            yield Ok(Event::default().event("update").data(payload));
        }

        // Signal end of the initial state dump so SDK clients can resolve connect()
        // deterministically (instead of guessing when bootstrap finished). Sent on
        // every (re)connect after the full flag set has been replayed.
        yield Ok(Event::default().event("ready").data(flag_count.to_string()));
        delivered.fetch_max(bootstrap_revision, Ordering::Relaxed);

        // Stream live deltas, filtering by environment. A resync closes the
        // stream after a random delay within SSE_RESYNC_SPREAD_MS, so the
        // clients of a whole instance do not reconnect in the same instant;
        // newer events keep flowing until then.
        let mut resync_at: Option<tokio::time::Instant> = None;
        loop {
            let step = tokio::select! {
                biased;
                () = shutdown.cancelled() => Step::End(DisconnectReason::shutdown),
                () = async {
                    match resync_at {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => Step::End(DisconnectReason::resync),
                _ = async {
                    match recheck.as_mut() {
                        Some(interval) => interval.tick().await,
                        None => std::future::pending().await,
                    }
                } => match scope.as_ref() {
                    Some(s) => match s.still_authorized(&db).await {
                        Ok(true) => Step::Wait,
                        Ok(false) => {
                            info!(user_id = s.user_id, "Stream access ended (membership, role or expiry recheck) — closing");
                            Step::End(DisconnectReason::access_revoked)
                        }
                        Err(()) => {
                            warn!(user_id = s.user_id, "Stream access recheck failed — keeping the stream, retrying next interval");
                            Step::Wait
                        }
                    },
                    None => Step::Wait,
                },
                msg = rx.recv() => match msg {
                    Ok(event) => match event.kind {
                        EventKind::Resync => {
                            let ours = event.env_id.as_ref().is_none_or(|e| allowed_envs.contains(e));
                            if ours && resync_at.is_none() {
                                let now = tokio::time::Instant::now();
                                resync_at = Some(now.checked_add(crate::sync::resync_delay(spread)).unwrap_or(now));
                            }
                            Step::Wait
                        }
                        EventKind::RevokeMember
                            if scope.as_ref().zip(event.revocation.as_ref()).is_some_and(|(s, r)| s.revoked_by(r)) =>
                        {
                            info!(user_id = ?event.revocation.as_ref().map(|r| r.user_id), "Member removed — closing their stream");
                            Step::End(DisconnectReason::access_revoked)
                        }
                        EventKind::RecheckAccess => match scope.as_ref() {
                            Some(s) if event.recheck_user_ids.contains(&s.user_id) => {
                                match s.still_authorized(&db).await {
                                    Ok(false) => {
                                        info!(user_id = s.user_id, "Credential ended — closing the stream");
                                        Step::End(DisconnectReason::access_revoked)
                                    }
                                    // Still valid, or could not tell: the
                                    // periodic recheck decides next.
                                    Ok(true) | Err(()) => Step::Wait,
                                }
                            }
                            _ => Step::Wait,
                        },
                        EventKind::Upsert | EventKind::Delete
                            if event.env_id.as_ref().is_some_and(|e| allowed_envs.contains(e)) =>
                        {
                            Step::Forward(event.payload.clone(), event.revision)
                        }
                        _ => Step::Wait,
                    },
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        metrics.sse_lagged_messages.inc_by(n);
                        warn!(
                            client_ip = %client_ip,
                            missed_messages = n,
                            "SSE client lagged — closing connection to trigger reconnect"
                        );
                        Step::End(DisconnectReason::lagged)
                    }
                    Err(broadcast::error::RecvError::Closed) => Step::End(DisconnectReason::shutdown),
                },
            };
            match step {
                Step::Forward(payload, revision) => {
                    yield Ok(Event::default().event("update").data(payload));
                    if let Some(revision) = revision {
                        delivered.fetch_max(revision, Ordering::Relaxed);
                    }
                }
                Step::Wait => {}
                Step::End(reason) => {
                    guard.reason = reason;
                    break;
                }
            }
        }
        drop(guard);
    };

    // The keep-alive is a named event, not a comment: `EventSource` (browsers,
    // the Node `eventsource` package, React Native polyfills) never surfaces
    // comments, so a comment cannot tell an SDK that the stream is alive. The
    // timer restarts after every event, so a busy stream sends none. SDKs that
    // predate it have no `heartbeat` listener and ignore it.
    Ok(Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(heartbeat)
            .event(heartbeat_event()),
    ))
}

/// The event a quiet stream sends every heartbeat interval. It carries data
/// because `EventSource` does not dispatch an event whose data is empty.
fn heartbeat_event() -> Event {
    Event::default().event("heartbeat").data("{}")
}

/// Whether a `GET /flags/snapshot` query asks for the revisioned format: its
/// first `v` parameter is a number of at least [`SNAPSHOT_FORMAT`]. Absent,
/// `1` or anything unparsable means the bare array every SDK before 0.1.31
/// expects. Parsed by hand rather than with an extractor, so no query string
/// is ever rejected: servers before 0.1.31 ignored the query entirely.
fn wants_revisions(query: Option<&str>) -> bool {
    query
        .into_iter()
        .flat_map(|q| q.split('&'))
        .find_map(|pair| pair.strip_prefix("v="))
        .and_then(|v| v.trim().parse::<u32>().ok())
        .is_some_and(|v| v >= SNAPSHOT_FORMAT)
}

/// The revisioned snapshot format, and the `v` it answers with.
const SNAPSHOT_FORMAT: u32 = 2;

/// `GET /flags/snapshot?v=2`: the flags with the revision of each, and the
/// environment's tombstones (flags deleted within the retention window, at
/// the revision of the version deleted). The same versions, in the same
/// order (`sync::Version`), as the SSE bootstrap and change events, so an SDK
/// can merge a poll with a stream replay per flag and never go back (R20).
#[derive(Debug, serde::Serialize)]
struct RevisionedSnapshot<'a> {
    v: u32,
    flags: &'a [checkgate_core::evaluator::Flag],
    revisions: KeyedRevisions<'a>,
    tombstones: Tombstones<'a>,
}

/// `{ "<flag key>": revision }`, from the flags and their revisions held
/// side by side, so no key is copied to build the response.
#[derive(Debug)]
struct KeyedRevisions<'a>(&'a [checkgate_core::evaluator::Flag], &'a [i64]);

impl serde::Serialize for KeyedRevisions<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.0
                .iter()
                .zip(self.1)
                .map(|(flag, revision)| (flag.key.as_str(), revision)),
        )
    }
}

/// `{ "<deleted key>": revision }`.
#[derive(Debug)]
struct Tombstones<'a>(&'a [(String, i64)]);

impl serde::Serialize for Tombstones<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.0
                .iter()
                .map(|(key, revision)| (key.as_str(), revision)),
        )
    }
}

/// An environment's flags, expanded with its segments, as of one moment.
/// `revisions[i]` is the revision of `flags[i]`; both revision lists are
/// empty unless they were asked for.
struct Snapshot {
    flags: Vec<checkgate_core::evaluator::Flag>,
    revisions: Vec<i64>,
    tombstones: Vec<(String, i64)>,
}

/// GET /flags/snapshot — SDK-key-authed, segment-expanding full flag snapshot.
///
/// SDK clients poll this as a fallback when the SSE stream at `/stream` cannot be
/// established (e.g. a proxy or firewall blocking long-lived connections, or after
/// repeated reconnect failures). Unlike `GET /api/environments/{env_id}/flags`
/// (session-cookie only, no segment expansion — see `server/src/api/flags.rs`),
/// this route is keyed by SDK key alone, exactly like `/stream`, and returns flags
/// with segment references already expanded so the response is ready to evaluate
/// against directly, matching what SSE bootstrap sends.
///
/// Without a query it answers a bare array of flags, as every release did.
/// With `?v=2` (SDKs from 0.1.31) it answers a [`RevisionedSnapshot`]. Servers
/// before 0.1.31 ignore the parameter, so an SDK tells the two apart by the
/// shape of the body.
///
/// Returns 400 if called with session-cookie auth (dashboard) rather than an SDK
/// key — the dashboard isn't scoped to a single environment the way an SDK key is.
#[allow(
    clippy::result_large_err,
    reason = "axum handler: the error is the response itself, built once per refused request"
)]
pub async fn flags_snapshot_handler(
    State(state): State<AppState>,
    req: axum::http::Request<axum::body::Body>,
) -> Result<Response, Response> {
    let env_id = req
        .extensions()
        .get::<SdkKeyEntry>()
        .and_then(|key| key.environment_id.clone())
        .ok_or_else(|| StatusCode::BAD_REQUEST.into_response())?;
    let revisioned = wants_revisions(req.uri().query());

    // Polling fallback is what SDKs do when streams fail en masse, so it
    // shares the bootstrap slots rather than adding its own load.
    let started = Instant::now();
    let Some(permit) = state.sse_limits.bootstrap_permit().await else {
        state
            .metrics
            .snapshot_request(crate::metrics::SnapshotOutcome::busy, revisioned);
        warn!("flags_snapshot: bootstrap queue full — refusing request");
        return Err(unavailable("Server busy; retry shortly."));
    };
    let snapshot = read_snapshot(&state, &env_id, revisioned)
        .await
        .map_err(|e| {
            state
                .metrics
                .snapshot_request(crate::metrics::SnapshotOutcome::error, revisioned);
            warn!(error = %e, "flags_snapshot: failed to read a consistent snapshot");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        })?;
    drop(permit);
    state
        .metrics
        .snapshot_duration
        .observe(started.elapsed().as_secs_f64());
    state
        .metrics
        .snapshot_request(crate::metrics::SnapshotOutcome::ok, revisioned);

    info!(
        env_id = %env_id,
        flag_count = snapshot.flags.len(),
        revisioned,
        "Flags snapshot served (poll fallback)"
    );

    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        HeaderName::from_static("x-checkgate-environment-id"),
        HeaderValue::from_str(&env_id)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?,
    );
    if revisioned {
        let body = RevisionedSnapshot {
            v: SNAPSHOT_FORMAT,
            flags: &snapshot.flags,
            revisions: KeyedRevisions(&snapshot.flags, &snapshot.revisions),
            tombstones: Tombstones(&snapshot.tombstones),
        };
        Ok((headers, Json(body)).into_response())
    } else {
        Ok((headers, Json(snapshot.flags)).into_response())
    }
}

/// The pre-0.1.31 snapshot statement, unchanged, for the bare array.
const SNAPSHOT_SQL: &str = "SELECT 'f' AS kind, key, data FROM flags WHERE environment_id = $1::uuid \
     UNION ALL \
     SELECT 's' AS kind, key, rules AS data FROM segments WHERE environment_id = $1::uuid \
     ORDER BY kind, key";

/// The same, plus each flag's revision and the environment's tombstones.
const REVISIONED_SNAPSHOT_SQL: &str = "SELECT 'f' AS kind, key, data, revision FROM flags \
     WHERE environment_id = $1::uuid \
     UNION ALL \
     SELECT 's' AS kind, key, rules AS data, NULL::bigint AS revision FROM segments \
     WHERE environment_id = $1::uuid \
     UNION ALL \
     SELECT 't' AS kind, t.key, NULL::jsonb AS data, t.revision FROM flag_tombstones t \
     WHERE t.environment_id = $1::uuid AND NOT EXISTS ( \
         SELECT 1 FROM flags f WHERE f.environment_id = t.environment_id AND f.key = t.key) \
     ORDER BY kind, key";

/// Reads an environment's flags, expanded with its segments, as of one moment.
///
/// Segments, flags and (when `revisioned`) their revisions and the
/// tombstones come from a single statement, so they share one snapshot even
/// under READ COMMITTED: a segment edit that commits between two separate
/// reads can no longer pair a flag with segments of a different moment, and a
/// revision always belongs to the flag version it is served with (a segment
/// edit re-revisions the flags it expands into, in the same transaction). It
/// is also one round trip instead of two. The bare array keeps the exact
/// statement and work of earlier releases.
///
/// A flag row that does not decode fails the whole read, as it does for the
/// SSE bootstrap: leaving it out would make every polling SDK treat the flag
/// as deleted and fall back to its default. A segment that does not decode is
/// skipped, as `load_env_segments` does everywhere else.
async fn read_snapshot(
    state: &AppState,
    env_id: &str,
    revisioned: bool,
) -> Result<Snapshot, String> {
    let raw = read_raw_snapshot(state, env_id, revisioned).await?;
    Ok(Snapshot {
        flags: raw
            .flags
            .into_iter()
            .map(|flag| crate::api::segments::expand_flag_with_segments(flag, &raw.segment_map))
            .collect(),
        revisions: raw.revisions,
        tombstones: raw.tombstones,
    })
}

/// One snapshot statement's rows, decoded but not yet segment-expanded.
pub(crate) struct RawSnapshot {
    pub(crate) segment_map: std::collections::HashMap<String, Vec<TargetingRule>>,
    /// Flags as stored, in key order.
    pub(crate) flags: Vec<checkgate_core::evaluator::Flag>,
    /// Each flag's revision (same order as `flags`); empty unless revisioned.
    pub(crate) revisions: Vec<i64>,
    pub(crate) tombstones: Vec<(String, i64)>,
}

/// Reads and decodes an environment's snapshot rows with one statement (see
/// [`read_snapshot`] for why one). Shared by the SDK snapshot and the
/// evaluation playground, so the playground evaluates exactly what SDKs are
/// served.
pub(crate) async fn read_raw_snapshot(
    state: &AppState,
    env_id: &str,
    revisioned: bool,
) -> Result<RawSnapshot, String> {
    let sql = if revisioned {
        REVISIONED_SNAPSHOT_SQL
    } else {
        SNAPSHOT_SQL
    };
    let rows = sqlx::query(sql)
        .bind(env_id)
        .fetch_all(&state.db)
        .await
        .map_err(|e| e.to_string())?;

    // Each `jsonb` value is decoded straight into its type (`sqlx::types::Json<T>`), not
    // through an intermediate `serde_json::Value` tree: about 3x less CPU per
    // flag (bench/benches/snapshot_decode.rs).
    let mut segment_map = std::collections::HashMap::new();
    let mut flags = Vec::new();
    let mut revisions = Vec::new();
    let mut tombstones = Vec::new();
    for row in &rows {
        let kind: &str = row.try_get("kind").map_err(|e| e.to_string())?;
        let key: String = row.try_get("key").map_err(|e| e.to_string())?;
        match kind {
            "s" => {
                if let Ok(DbJson(rules)) = row.try_get::<DbJson<Vec<TargetingRule>>, _>("data") {
                    segment_map.insert(key, rules);
                }
            }
            "t" => {
                let revision: i64 = row.try_get("revision").map_err(|e| e.to_string())?;
                tombstones.push((key, revision));
            }
            _ => {
                let DbJson(flag) = row
                    .try_get::<DbJson<checkgate_core::evaluator::Flag>, _>("data")
                    .map_err(|e| format!("flag {key:?} does not decode: {e}"))?;
                if revisioned {
                    revisions.push(
                        row.try_get::<i64, _>("revision")
                            .map_err(|e| e.to_string())?,
                    );
                }
                flags.push(flag);
            }
        }
    }
    Ok(RawSnapshot {
        segment_map,
        flags,
        revisions,
        tombstones,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_defaults_and_validation() {
        let l = SseLimits::from_lookup(10, |_| None).unwrap();
        assert_eq!(l.max_connections, Some(10_000));
        assert_eq!(l.bootstrap.available_permits(), 5);
        assert_eq!(
            SseLimits::from_lookup(1, |_| None)
                .unwrap()
                .bootstrap
                .available_permits(),
            1
        );
        let unlimited =
            SseLimits::from_lookup(10, |n| (n == "SSE_MAX_CONNECTIONS").then(|| "0".into()))
                .unwrap();
        assert_eq!(unlimited.max_connections, None);
        assert!(
            SseLimits::from_lookup(10, |n| (n == "SSE_BOOTSTRAP_CONCURRENCY")
                .then(|| "0".into()))
            .is_err()
        );
    }

    #[test]
    fn heartbeat_interval_defaults_and_bounds() {
        let at = |v: &str| {
            let v = v.to_string();
            SseLimits::from_lookup(10, move |n| {
                (n == "SSE_HEARTBEAT_INTERVAL_SECS").then(|| v.clone())
            })
        };
        assert_eq!(
            SseLimits::from_lookup(10, |_| None).unwrap().heartbeat,
            Duration::from_secs(15)
        );
        assert_eq!(at("1").unwrap().heartbeat, Duration::from_secs(1));
        assert_eq!(at("300").unwrap().heartbeat, Duration::from_secs(300));
        for bad in ["0", "301", "-1", "fast"] {
            assert!(at(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[tokio::test]
    async fn heartbeat_is_a_named_event_with_data() {
        // `EventSource` drops comments and events without data, so both the
        // name and a data line must be on the wire.
        let events = futures_util::stream::iter([Ok::<_, Infallible>(heartbeat_event())]);
        let body = Sse::new(events).into_response().into_body();
        let bytes = axum::body::to_bytes(body, 1024).await.unwrap();
        assert_eq!(&bytes[..], b"event: heartbeat\ndata: {}\n\n");
    }

    #[test]
    fn snapshot_format_is_revisioned_from_v2() {
        assert!(!wants_revisions(None), "no query: the bare array");
        for old in [
            "v=1",
            "v=0",
            "v=",
            "v=two",
            "v=-2",
            "v=2.0",
            "v=99999999999",
            "sdk_key=x",
            "vv=2",
            "",
            "v=1&v=2",
            "%zz",
            "v",
            "v=%32",
        ] {
            assert!(!wants_revisions(Some(old)), "{old:?}");
        }
        for new in ["v=2", "v=3", "sdk_key=x&v=2", "v=2&v=1", "v=4294967295"] {
            assert!(wants_revisions(Some(new)), "{new:?}");
        }
    }

    #[test]
    fn revisioned_snapshot_serializes_as_documented() {
        let flags: Vec<checkgate_core::evaluator::Flag> =
            serde_json::from_value(serde_json::json!(
                [{"key": "a", "is_enabled": true}, {"key": "b", "is_enabled": false}]
            ))
            .unwrap();
        let tombstones = [("gone".to_string(), 5)];
        let body = RevisionedSnapshot {
            v: SNAPSHOT_FORMAT,
            flags: &flags,
            revisions: KeyedRevisions(&flags, &[7, 9]),
            tombstones: Tombstones(&tombstones),
        };
        let v = serde_json::to_value(&body).unwrap();
        assert_eq!(v["v"], 2);
        assert_eq!(v["flags"][0]["key"], "a");
        assert_eq!(v["revisions"], serde_json::json!({"a": 7, "b": 9}));
        assert_eq!(v["tombstones"], serde_json::json!({"gone": 5}));
    }

    #[test]
    fn slots_are_capped_and_released() {
        let l = Arc::new(
            SseLimits::from_lookup(10, |n| (n == "SSE_MAX_CONNECTIONS").then(|| "2".into()))
                .unwrap(),
        );
        let a = l.try_reserve().unwrap();
        let _b = l.try_reserve().unwrap();
        assert!(l.try_reserve().is_none());
        drop(a);
        assert_eq!(l.active(), 1);
        assert!(l.try_reserve().is_some());
    }
}
