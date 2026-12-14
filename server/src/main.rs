#![forbid(unsafe_code)]
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects
    )
)]

mod analytics_retention;
mod api;
mod audit_events;
mod audit_retention;
mod auth;
mod authz;
mod client_ip;
mod identity;
mod ingest_quota;
mod integrations;
mod lifecycle;
mod limits;
mod metrics;
mod notify;
mod process_metrics;
mod rate_limit;
mod scheduler;
mod sessions;
mod setup;
mod state;
mod stream;
mod sync;
mod webhook_fire;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{Method, header},
    middleware,
    routing::get,
};
use axum_extra::extract::cookie::Key;
use dashmap::DashMap;
use rand::RngExt as _;
use rate_limit::{RateLimitConfig, RateLimiters};
use sqlx::{Row, postgres::PgPoolOptions};
use state::SdkKeyEntry;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, RwLock, broadcast};
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::{DefaultOnFailure, DefaultOnResponse, TraceLayer};
use tracing::{Level, error, info, warn};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_current_span(true)
                .with_span_list(false)
                .with_target(true),
        )
        .init();

    info!(
        version = env!("CARGO_PKG_VERSION"),
        "Starting Checkgate Control Plane"
    );

    // ── PostgreSQL ────────────────────────────────────────────────────────────

    let db_url = connection_url(
        "DATABASE_URL",
        "postgres://checkgate:password@localhost/checkgate",
    )?;

    let max_conns = std::env::var("DB_MAX_CONNECTIONS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(10);

    // Read every setting before touching a dependency, so a typo stops the
    // process at once with a message naming it.
    let sync_config = sync::SyncConfig::from_env().map_err(|e| {
        error!(error = %e, "Invalid synchronization setting");
        e
    })?;
    let lifecycle_config = lifecycle::LifecycleConfig::from_env().map_err(|e| {
        error!(error = %e, "Invalid shutdown/readiness setting");
        e
    })?;
    let playground_max =
        api::playground::PlaygroundLimits::init_from_env(max_conns).map_err(|e| {
            error!(error = %e, "Invalid PLAYGROUND_MAX_CONCURRENT");
            e
        })?;
    info!(
        max_concurrent = playground_max,
        "Evaluation playground: concurrent evaluations per instance (separate from SDK traffic)"
    );
    let sse_limits = Arc::new(stream::SseLimits::from_env(max_conns).map_err(|e| {
        error!(error = %e, "Invalid SSE limit");
        e
    })?);
    let retention_config = analytics_retention::RetentionConfig::from_env().map_err(|e| {
        error!(error = %e, "Invalid analytics retention setting");
        e
    })?;
    let audit_retention_config =
        audit_retention::AuditRetentionConfig::from_env().map_err(|e| {
            error!(error = %e, "Invalid audit retention setting");
            e
        })?;
    audit_retention::install(audit_retention_config);
    let ingest_quota_config = ingest_quota::IngestQuotaConfig::from_env().map_err(|e| {
        error!(error = %e, "Invalid ingest quota setting");
        e
    })?;
    // ── Session key ───────────────────────────────────────────────────────────
    //
    // Checked before any dependency is touched. `cookie::Key::derive_from`
    // panics on fewer than 32 bytes, so a short secret is refused here with a
    // message instead (S-10). With server-side sessions the key protects only
    // an opaque session id: rotating it signs everybody out once.

    const DEV_SESSION_KEY: &str = "INSECURE_DEFAULT_DEV_KEY_CHANGE_IN_PRODUCTION_CHECKGATE";

    let session_key = match std::env::var("SESSION_SECRET") {
        Ok(ref s) if s.len() >= 32 => {
            info!("SESSION_SECRET configured — session cookies are cryptographically secure");
            Key::derive_from(s.as_bytes())
        }
        Ok(ref s) if !s.is_empty() => {
            error!(
                length = s.len(),
                "SESSION_SECRET is too short: it must be at least 32 bytes. \
                 Generate one with `openssl rand -base64 48`"
            );
            return Err("SESSION_SECRET must be at least 32 bytes".into());
        }
        _ => {
            if cfg!(not(debug_assertions)) {
                error!(
                    "SESSION_SECRET is not set. \
                     Refusing to start with the insecure dev key in a release build. \
                     Set SESSION_SECRET to a cryptographically random string of ≥32 characters."
                );
                std::process::exit(1);
            }
            warn!(
                "SESSION_SECRET not set — using insecure dev key; \
                 set SESSION_SECRET to a random ≥32-char string in production"
            );
            Key::derive_from(DEV_SESSION_KEY.as_bytes())
        }
    };
    let mut session_config = sessions::SessionConfig::from_env().map_err(|e| {
        error!(error = %e, "Invalid session setting");
        e
    })?;
    if !session_config.cookie_secure {
        warn!(
            "COOKIE_SECURE=false — the session cookie is sent over plain HTTP and named \
             `cg_session` (browsers refuse `__Host-` cookies without Secure)"
        );
    }

    // Single sign-on settings. All optional: without a configured provider
    // the identity module builds no HTTP client and makes no request.
    let identity_config = identity::config::IdentityConfig::from_env().map_err(|e| {
        error!(error = %e, "Invalid single sign-on setting");
        e
    })?;
    if !identity::jose::ensure_provider() {
        error!("The ID token verifier could not be installed; refusing to start");
        return Err("ID token verifier unavailable".into());
    }
    if identity_config.allow_insecure_http {
        warn!(
            "OIDC_ALLOW_INSECURE_HTTP=true — identity providers may be reached over plain HTTP; \
             for local development and tests only"
        );
    }
    if identity_config.sso_recovery {
        warn!(
            "CHECKGATE_SSO_RECOVERY=admin-password — workspace administrators may sign in with \
             their password even if single sign-on is required. Every such sign-in is audited. \
             Remove the variable once access is restored."
        );
    }
    if identity_config.admin_bootstrap {
        warn!(
            "CHECKGATE_ADMIN_BOOTSTRAP=allow — the only enabled workspace administrator may add \
             one more without a second administrator's approval, once: the bootstrap is consumed \
             by its first use or as soon as two administrators exist. Every use is audited. \
             Remove the variable once a second administrator exists."
        );
    }
    let sso_recovery = identity_config.sso_recovery;
    let admin_bootstrap = identity_config.admin_bootstrap;
    info!(
        public_url = identity_config.public_url.as_ref().map(|u| u.as_str()),
        secret_key = identity_config.secret_key.is_some(),
        allow_private_issuers = identity_config.allow_private,
        extra_ca = identity_config.extra_ca_pem.is_some(),
        https_proxy = identity_config.https_proxy.is_some(),
        clock_skew_secs = identity_config.clock_skew.as_secs(),
        sso_session_max_age_minutes = session_config.sso_max_age.as_secs() / 60,
        "Single sign-on settings"
    );

    // A peer that stops reading leaves the SSE stream unpolled (its socket is
    // full), so no application timer can fire for it; the kernel can. With
    // TCP_USER_TIMEOUT, a connection whose sent data stays unacknowledged —
    // including behind a zero receive window — this long is aborted.
    let tcp_user_timeout = match std::env::var("TCP_USER_TIMEOUT_SECS") {
        Ok(v) if !v.trim().is_empty() => v.trim().parse::<u64>().map_err(|_| {
            error!(value = %v, "TCP_USER_TIMEOUT_SECS must be a non-negative integer");
            format!("invalid TCP_USER_TIMEOUT_SECS {v:?}")
        })?,
        _ => 60,
    };
    let tcp_user_timeout = (tcp_user_timeout > 0).then(|| Duration::from_secs(tcp_user_timeout));

    let metrics_addr = match std::env::var("METRICS_ADDR") {
        Ok(v) if !v.trim().is_empty() => {
            Some(v.trim().parse::<std::net::SocketAddr>().map_err(|_| {
                error!(value = %v, "METRICS_ADDR must be host:port, e.g. 0.0.0.0:9464");
                format!("invalid METRICS_ADDR {v:?}")
            })?)
        }
        _ => None,
    };
    info!(
        reconcile_interval = ?sync_config.reconcile_interval,
        reconcile_grace = ?sync_config.reconcile_grace,
        redis_channel = sync::updates_channel(),
        "Synchronization settings"
    );

    info!(max_connections = max_conns, "Connecting to PostgreSQL");

    // Checkgate's connections carry an application name (`checkgate`, unless
    // DATABASE_URL names one): the audit export window counts only their
    // open transactions (M8 review M3).
    let mut connect_options: sqlx::postgres::PgConnectOptions = db_url.parse().map_err(|e| {
        error!(error = %e, "DATABASE_URL is not a valid PostgreSQL URL");
        e
    })?;
    if !db_url.contains("application_name") {
        connect_options = connect_options.application_name("checkgate");
    }
    let db = PgPoolOptions::new()
        .max_connections(max_conns)
        // Fail a request that cannot get a connection, rather than holding it
        // for sqlx's default 30 s while the pool is exhausted.
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(connect_options)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to connect to PostgreSQL");
            e
        })?;

    info!("PostgreSQL connection established");

    sqlx::migrate!().run(&db).await.map_err(|e| {
        error!(error = %e, "Failed to run database migrations");
        e
    })?;

    info!("Migrations complete — schema ready");
    if sso_recovery {
        identity::policy::record_recovery_override(&db).await;
    }
    // M8: the one-time bootstrap marker (migration 042) and the operator's
    // re-arm. Runs whether or not CHECKGATE_ADMIN_BOOTSTRAP is set, so the
    // marker is consumed as soon as two administrators exist.
    let rearm = std::env::var("CHECKGATE_ADMIN_BOOTSTRAP_REARM")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let rearm = match rearm {
        Some(v) if v.len() > identity::admin_grants::REARM_MAX_LEN => {
            error!(
                max = identity::admin_grants::REARM_MAX_LEN,
                "CHECKGATE_ADMIN_BOOTSTRAP_REARM is too long; ignored"
            );
            None
        }
        other => other,
    };
    match identity::admin_grants::startup_bootstrap(&db, rearm.as_deref()).await {
        Ok(identity::admin_grants::BootstrapAtStartup::Rearmed) => warn!(
            "CHECKGATE_ADMIN_BOOTSTRAP_REARM applied: the one-time administrator bootstrap is \
             available again (audited). It takes effect with CHECKGATE_ADMIN_BOOTSTRAP=allow; \
             remove both variables once a second administrator exists."
        ),
        Ok(identity::admin_grants::BootstrapAtStartup::RearmRefused) => warn!(
            "CHECKGATE_ADMIN_BOOTSTRAP_REARM refused: two or more administrators are enabled, \
             so one of them approves instead (audited). Remove the variable."
        ),
        Ok(identity::admin_grants::BootstrapAtStartup::RearmAlreadyApplied) => info!(
            "CHECKGATE_ADMIN_BOOTSTRAP_REARM was already applied with this value; nothing \
             changed. Remove the variable."
        ),
        Ok(identity::admin_grants::BootstrapAtStartup::Consumed) if admin_bootstrap => warn!(
            "The one-time administrator bootstrap is consumed: remove CHECKGATE_ADMIN_BOOTSTRAP now. \
             It no longer applies; another administrator approves each new administrator."
        ),
        Ok(_) => {}
        Err(e) => error!(error = %e, "Could not read the administrator bootstrap marker"),
    }

    session_config.load_legacy_cutoff(&db).await.map_err(|e| {
        error!(error = %e, "Failed to read the legacy session cutoff");
        e
    })?;
    match session_config.legacy_until {
        Some(until) if until > time::OffsetDateTime::now_utc() => info!(
            accepted_until = %until,
            "Sessions from v0.2.x (lg_session) are accepted, each as a revocable session, until this time"
        ),
        _ => info!("Sessions from v0.2.x (lg_session) are no longer accepted"),
    }

    // ── First-run setup token ─────────────────────────────────────────────────

    let setup_token = setup::configured_token().map_err(|e| {
        error!(error = %e, "Invalid SETUP_TOKEN");
        e
    })?;
    setup::prepare(&db, setup_token.as_deref())
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to prepare first-run setup");
            e
        })?;

    // ── Redis ─────────────────────────────────────────────────────────────────

    let redis_url = connection_url("REDIS_URL", "redis://localhost:6379")?;

    info!("Connecting to Redis");

    let redis_client = redis::Client::open(redis_url).map_err(|e| {
        error!(error = %e, "Invalid Redis URL");
        e
    })?;

    // Shared connection used for pub/sub publishes from handlers. A
    // ConnectionManager is Clone (handlers clone it cheaply) and, unlike a bare
    // MultiplexedConnection, replaces itself after the connection breaks.
    // Short timeouts keep a Redis outage from stalling write requests.
    let redis_conn = redis_client
        .get_connection_manager_with_config(
            redis::aio::ConnectionManagerConfig::new()
                .set_connection_timeout(Some(Duration::from_secs(2)))
                .set_response_timeout(Some(Duration::from_secs(2)))
                .set_number_of_retries(3)
                .set_max_delay(Duration::from_secs(2)),
        )
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to connect to Redis");
            e
        })?;

    info!("Redis connection established");

    // ── SDK keys (DB-backed) ──────────────────────────────────────────────────

    let rows =
        sqlx::query("SELECT id, name, value, environment_id::text FROM sdk_keys ORDER BY id ASC")
            .fetch_all(&db)
            .await
            .map_err(|e| {
                error!(error = %e, "Failed to load SDK keys");
                e
            })?;

    let mut sdk_keys_data: Vec<SdkKeyEntry> = rows
        .iter()
        .map(|r| SdkKeyEntry {
            id: r.get("id"),
            name: r.get("name"),
            value: r.get("value"),
            environment_id: Some(r.get("environment_id")),
        })
        .collect();

    if sdk_keys_data.is_empty() {
        let mut bytes = [0u8; 16];
        rand::rng().fill(&mut bytes);
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let key_value = format!("sk_live_{hex}");

        let row = sqlx::query(
            "INSERT INTO sdk_keys (name, value, environment_id) \
             VALUES ('Default', $1, (SELECT id FROM environments WHERE is_default = true LIMIT 1)) \
             RETURNING id, name, value, environment_id::text",
        )
        .bind(&key_value)
        .fetch_one(&db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to insert initial SDK key");
            e
        })?;

        info!("Generated initial SDK key — open the dashboard to complete setup");
        sdk_keys_data.push(SdkKeyEntry {
            id: row.get("id"),
            name: row.get("name"),
            value: row.get("value"),
            environment_id: Some(row.get("environment_id")),
        });
    } else {
        info!(count = sdk_keys_data.len(), "SDK keys loaded from database");
    }

    // Legacy: SDK_KEY env var accepted as an extra in-memory key.
    if let Ok(env_key) = std::env::var("SDK_KEY")
        && !env_key.is_empty()
        && !sdk_keys_data.iter().any(|e| e.value == env_key)
    {
        warn!(
            "SDK_KEY env var detected — accepting it as a valid key. Consider migrating to DB-managed keys via the Settings page."
        );
        sdk_keys_data.push(SdkKeyEntry {
            id: -1,
            name: "env:SDK_KEY".into(),
            value: env_key,
            environment_id: None, // env var keys have no environment scope
        });
    }

    let sdk_keys = Arc::new(RwLock::new(sdk_keys_data));

    // ── Client identity & rate limits ─────────────────────────────────────────

    let trusted_proxies = client_ip::TrustedProxies::from_env().map_err(|e| {
        error!(error = %e, "Invalid TRUSTED_PROXIES");
        e
    })?;
    if trusted_proxies.is_empty() {
        info!("TRUSTED_PROXIES not set — clients are identified by their TCP peer address");
    } else {
        info!(
            header = ?trusted_proxies.header(),
            "TRUSTED_PROXIES set — the forwarding header is honoured from those peers only"
        );
    }
    let trusted_proxies = Arc::new(trusted_proxies);

    let egress = webhook_fire::EgressPolicy::init_from_env().map_err(|e| {
        error!(error = %e, "Invalid WEBHOOK_ALLOW_PRIVATE_TARGETS");
        e
    })?;
    if egress.allow_private {
        info!(
            "Webhook and integration destinations: loopback and private networks allowed (WEBHOOK_ALLOW_PRIVATE_TARGETS)"
        );
    } else {
        info!(
            "Webhook and integration destinations: loopback, private, CGNAT and ULA addresses refused (WEBHOOK_ALLOW_PRIVATE_TARGETS=false)"
        );
    }

    let login_policy = api::session::LoginPolicy::init_from_env().map_err(|e| {
        error!(error = %e, "Invalid login lockout configuration");
        e
    })?;
    info!(
        per_client = login_policy.per_client,
        per_account = login_policy.per_account,
        "Login lockout: failed attempts per 10 min window, per client address and per account"
    );

    let rate_limit_config = RateLimitConfig::from_env().map_err(|e| {
        error!(error = %e, "Invalid rate limit configuration");
        e
    })?;
    info!(config = ?rate_limit_config, "Rate limits per client per minute");
    let rate_limiters = Arc::new(RateLimiters::new(rate_limit_config));
    info!(
        requests = ?ingest_quota_config.requests,
        rows = ?ingest_quota_config.rows,
        "Ingest quota per SDK key or user per minute (shared through Redis)"
    );
    match retention_config.days {
        Some(days) => info!(
            retention_days = days,
            interval_secs = retention_config.interval.as_secs(),
            batch_size = retention_config.batch_size,
            "Analytics retention: impressions and events older than this are deleted \
             (rows of running or paused experiments are kept)"
        ),
        None => warn!(
            "ANALYTICS_RETENTION_DAYS=0 — impressions and events are kept forever; \
             the database grows with ingestion"
        ),
    }

    // ── Broadcast channel ─────────────────────────────────────────────────────

    // Per-instance fan-out to SSE connections. A connection that falls this
    // many events behind is closed and reconnects (see `stream.rs`).
    const BROADCAST_CHANNEL_CAPACITY: usize = 256;
    let (flag_tx, _) = broadcast::channel::<Arc<sync::SyncEvent>>(BROADCAST_CHANNEL_CAPACITY);

    // ── App state ─────────────────────────────────────────────────────────────

    // Fail closed (#113): never fall back to a default client, which would
    // have no destination filter, follow redirects and never time out.
    let webhook_client = webhook_fire::delivery_client().map_err(|e| {
        error!(error = %e, "Cannot build the webhook and integration HTTP client; refusing to start");
        e
    })?;

    let metrics = metrics::Metrics::new(max_conns);
    let lifecycle = Arc::new(lifecycle::Lifecycle::new(lifecycle_config));
    let ingest_quota = Arc::new(ingest_quota::IngestQuota::new(
        ingest_quota_config,
        redis_conn.clone(),
        sync::updates_channel(),
        Arc::clone(&metrics),
    ));
    let app_state = state::AppState {
        db: db.clone(),
        redis_client: redis_client.clone(),
        redis_conn,
        resync_pending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        flag_tx,
        sdk_keys,
        session_key,
        sessions: Arc::new(session_config),
        connected_clients: Arc::new(DashMap::new()),
        webhook_client,
        identity: Arc::new(identity::Identity::new(identity_config, max_conns)),
        setup_token,
        sync: sync::SyncState::new(sync_config),
        metrics: Arc::clone(&metrics),
        lifecycle: Arc::clone(&lifecycle),
        sse_limits,
        ingest_quota: Arc::clone(&ingest_quota),
    };
    let shutdown = lifecycle.shutdown.clone();
    rate_limiters.spawn_eviction(shutdown.clone());
    ingest_quota.spawn_eviction(shutdown.clone());

    // ── Redis subscriber and reconciliation ──────────────────────────────────
    //
    // Order matters for the reconciliation index: subscribe first, then seed
    // the index from PostgreSQL, then accept connections. A change committed
    // after the seed either arrives on the subscription or is caught by the
    // next reconciliation pass.

    let subscribed = Arc::new(Notify::new());
    let subscriber = tokio::spawn(sync::run_subscriber(
        app_state.clone(),
        redis_client,
        shutdown.clone(),
        Arc::clone(&subscribed),
    ));
    if tokio::time::timeout(Duration::from_secs(5), subscribed.notified())
        .await
        .is_err()
    {
        warn!("Redis subscription not established yet — continuing; clients resync once it is");
    }
    if app_state.sync.config.reconcile_interval.is_some()
        && let Err(e) = sync::reconcile_once(&app_state).await
    {
        warn!(error = %e, "Initial sync index seed failed — the reconciler will retry");
    }
    let reconciler = tokio::spawn(sync::run_reconciler(app_state.clone(), shutdown.clone()));

    // ── Middleware stack ───────────────────────────────────────────────────────

    // CORS: restrict allowed request headers to what SDK clients actually need.
    // By NOT listing X-Checkgate-Request here, cross-origin requests cannot include
    // it (the browser will block the preflight), making the CSRF header check
    // effective against third-party origins.
    let cors = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        .allow_origin(tower_http::cors::Any)
        .expose_headers([header::HeaderName::from_static(
            "x-checkgate-environment-id",
        )]);

    let trace_layer = TraceLayer::new_for_http()
        // The path only: browser EventSource clients authenticate with
        // `?sdk_key=`, and the default span records the full URI — query
        // string included — on every log line of the request.
        .make_span_with(|req: &axum::http::Request<axum::body::Body>| {
            tracing::info_span!(
                "request",
                method = %req.method(),
                path = %req.uri().path(),
                version = ?req.version(),
            )
        })
        .on_response(DefaultOnResponse::new().level(Level::INFO))
        .on_failure(DefaultOnFailure::new().level(Level::ERROR));

    let public_dir = std::env::var("PUBLIC_DIR").unwrap_or_else(|_| "public".to_string());
    // The dashboard build writes `.br` / `.gz` copies of its text assets
    // (M8): served when the browser accepts them, with no compression work
    // per request.
    let serve_dashboard = ServeDir::new(&public_dir)
        .precompressed_br()
        .precompressed_gzip()
        .fallback(
            ServeFile::new(format!("{public_dir}/index.html"))
                .precompressed_br()
                .precompressed_gzip(),
        );

    // ── Routing ───────────────────────────────────────────────────────────────
    //
    // Public: /api/auth/* and /api/setup/* — no auth middleware.
    // Protected read: any valid auth (session or SDK key).
    // Protected write: additionally requires admin role.
    //
    // Layer execution order for a write request (outermost → innermost):
    //   cors → client_ip → rate_limit → csrf → require_auth → require_project_write /
    //   require_project_admin_write / require_admin → handler (permission check, crate::authz)

    let auth_routes = api::auth_router();
    let setup_routes = api::setup_router();

    // Spawn scheduled-change executor (checks every 60 s, multi-instance safe).
    let scheduler = tokio::spawn(scheduler::run(app_state.clone(), shutdown.clone()));
    // Expired session cleanup (hourly, one instance at a time cluster-wide).
    let session_cleanup = tokio::spawn(sessions::run_cleanup(db.clone(), shutdown.clone()));
    // This instance's CHECKGATE_AUDIT_RETENTION_DAYS, for the others to
    // compare (recorded now, refreshed hourly, removed at shutdown).
    if let Err(e) = audit_retention::record_pin(&db, audit_retention_config).await {
        warn!(error = %e, "Could not record this instance's audit retention setting");
    }
    let retention_pin = tokio::spawn(audit_retention::run_pin_heartbeat(
        db.clone(),
        audit_retention_config,
        shutdown.clone(),
    ));
    // Analytics retention (multi-instance safe: one pass at a time cluster-wide).
    let retention = tokio::spawn(analytics_retention::run(
        db.clone(),
        retention_config,
        audit_retention_config,
        Arc::clone(&metrics),
        shutdown.clone(),
    ));

    // Project write routes (flags, change requests, segments, schedules,
    // experiments): each handler checks the permission it needs.
    let editor_write_api = api::editor_write_router()
        .merge(api::segment_write_router())
        .merge(api::scheduled_write_router())
        .merge(api::experiment_write_router())
        .layer(middleware::from_fn_with_state(
            app_state.clone(),
            auth::require_project_write,
        ));

    // Project administration (members, environments, SDK keys, projects):
    // workspace admins and holders of the delegated project permissions.
    let project_admin_write_api = api::project_admin_write_router().layer(
        middleware::from_fn_with_state(app_state.clone(), auth::require_project_admin_write),
    );

    // Workspace-admin write routes: users, roles, single sign-on, webhooks.
    let admin_write_api = api::admin_write_router()
        .merge(api::webhook_write_router())
        .layer(middleware::from_fn_with_state(
            app_state.clone(),
            auth::require_admin,
        ));

    const API_BODY_LIMIT: usize = 65_536;
    const INGEST_BODY_LIMIT: usize = 256 * 1024;

    // Standard API routes (65 KB body limit).
    let api_routes = api::read_router()
        .merge(api::self_service_router())
        .merge(editor_write_api)
        .merge(project_admin_write_api)
        .merge(admin_write_api)
        .layer(DefaultBodyLimit::max(API_BODY_LIMIT));

    // Impression ingest — kept separate so its 256 KB body limit is not overridden
    // by the smaller limit applied to api_routes above.
    let ingest_routes = api::ingest_router().layer(DefaultBodyLimit::max(INGEST_BODY_LIMIT));

    let protected = Router::new()
        .nest("/api", api_routes)
        .nest("/api", ingest_routes)
        .route("/stream", get(stream::sse_handler))
        .route("/flags/snapshot", get(stream::flags_snapshot_handler))
        .layer(middleware::from_fn_with_state(
            app_state.clone(),
            auth::require_auth,
        ));

    // The dashboard fallback is added before the layers: `Router::layer` only
    // wraps what the router already has, and static files need the security
    // headers too.
    let app = Router::new()
        .route("/health", get(|| async { "OK" }))
        .route("/health/live", get(lifecycle::live))
        .route("/health/ready", get(lifecycle::ready))
        .nest("/api/auth", auth_routes)
        .nest("/api", setup_routes)
        .merge(protected)
        .fallback_service(serve_dashboard)
        .layer(trace_layer)
        .layer(middleware::from_fn(api::security_headers))
        .layer(middleware::from_fn(api::csrf_protection))
        .layer(middleware::from_fn_with_state(
            rate_limiters,
            rate_limit::rate_limit,
        ))
        .layer(middleware::from_fn_with_state(
            trusted_proxies,
            client_ip::resolve_client_ip,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&metrics),
            metrics::track_http,
        ))
        .layer(cors)
        .with_state(app_state.clone());

    // ── Listen ────────────────────────────────────────────────────────────────

    let port = std::env::var("PORT").unwrap_or_else(|_| "3000".to_string());
    let bind_addr = format!("0.0.0.0:{port}");
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| {
            error!(error = %e, bind_addr, "Failed to bind TCP listener");
            e
        })?;

    info!(addr = %listener.local_addr()?, tcp_user_timeout = ?tcp_user_timeout, "Server listening");
    let listener = {
        use axum::serve::ListenerExt as _;
        listener.tap_io(move |tcp| {
            #[cfg(any(target_os = "linux", target_os = "android", target_os = "fuchsia"))]
            if let Some(timeout) = tcp_user_timeout
                && let Err(e) = socket2::SockRef::from(&*tcp).set_tcp_user_timeout(Some(timeout))
            {
                tracing::debug!(error = %e, "Could not set TCP_USER_TIMEOUT");
            }
            #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "fuchsia")))]
            let _ = (tcp, tcp_user_timeout);
        })
    };

    // ── Metrics listener ─────────────────────────────────────────────────────
    //
    // Separate from the public port so `/metrics` is only reachable where the
    // operator binds it (a private interface, or a port that is not
    // published). Off unless METRICS_ADDR is set.
    let metrics_server = match metrics_addr {
        Some(addr) => {
            let listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| {
                error!(error = %e, %addr, "Failed to bind metrics listener");
                e
            })?;
            info!(addr = %listener.local_addr()?, "Metrics listening on /metrics");
            let router = Router::new()
                .route("/metrics", get(metrics::metrics_handler))
                .with_state(app_state.clone());
            let token = shutdown.clone();
            Some(tokio::spawn(async move {
                axum::serve(listener, router)
                    .with_graceful_shutdown(token.cancelled_owned())
                    .await
            }))
        }
        None => {
            info!("METRICS_ADDR not set — /metrics is disabled");
            None
        }
    };

    metrics.ready.set(1);
    let mut server = tokio::spawn(
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .into_future(),
    );

    // ── Shutdown ─────────────────────────────────────────────────────────────

    tokio::select! {
        () = lifecycle::shutdown_signal() => {}
        result = &mut server => {
            error!("HTTP server stopped unexpectedly");
            result??;
            return Err("HTTP server stopped".into());
        }
    }
    let config = lifecycle.config.clone();
    let signalled = tokio::time::Instant::now();
    lifecycle.begin_drain();
    metrics.ready.set(0);
    info!(
        drain_delay = ?config.drain_delay,
        grace_period = ?config.grace_period,
        open_streams = app_state.connected_clients.len(),
        "Draining: readiness now fails; streams close after the drain delay"
    );
    tokio::time::sleep(config.drain_delay).await;
    // Stops accepting connections, ends every SSE stream, and stops the
    // subscriber, reconciler, scheduler, analytics retention, resync retries
    // and limiter eviction.
    shutdown.cancel();

    let deadline = signalled
        .checked_add(config.grace_period)
        .unwrap_or(signalled);
    match tokio::time::timeout_at(deadline, &mut server).await {
        Ok(Ok(Ok(()))) => info!("HTTP server drained"),
        Ok(Ok(Err(e))) => error!(error = %e, "HTTP server failed while draining"),
        Ok(Err(e)) => error!(error = %e, "HTTP server task failed"),
        Err(_) => {
            warn!(
                open_streams = app_state.connected_clients.len(),
                "Grace period elapsed with requests still in flight — exiting anyway"
            );
            server.abort();
        }
    }
    for (name, task) in [
        ("subscriber", subscriber),
        ("reconciler", reconciler),
        ("scheduler", scheduler),
        ("analytics retention", retention),
        ("session cleanup", session_cleanup),
        ("audit retention setting", retention_pin),
    ] {
        // Each was cancelled above and stops at its next await point.
        if tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .is_err()
        {
            warn!(task = name, "Background task did not stop in time");
        }
    }
    if let Some(task) = metrics_server {
        task.abort();
    }
    if tokio::time::timeout(Duration::from_secs(5), db.close())
        .await
        .is_err()
    {
        warn!("PostgreSQL pool did not close within 5s");
    }

    info!(
        elapsed_ms = u64::try_from(signalled.elapsed().as_millis()).unwrap_or(u64::MAX),
        "Server shut down gracefully"
    );
    Ok(())
}

/// Reads a required connection string. Release builds refuse to start without
/// it rather than quietly connecting to a local default — in a container that
/// could be a different database than the operator intended. Debug builds keep
/// the localhost default for `cargo run`.
fn connection_url(name: &str, dev_default: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(url) if !url.trim().is_empty() => Ok(url),
        _ if cfg!(debug_assertions) => {
            warn!(
                variable = name,
                "Not set — using the local development default"
            );
            Ok(dev_default.to_string())
        }
        _ => {
            error!(variable = name, "Required connection setting is not set");
            Err(format!("{name} is not set"))
        }
    }
}
