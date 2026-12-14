use crate::audit_events::{self as audit, FlagAction, FlagChange};
use crate::auth::{Actor, AuthContext, SessionClaims, get_session_claims};
use crate::authz::{self, EnvAccess, Permission};
use crate::sessions::ClientInfo;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use checkgate_core::evaluator::Flag;
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use tracing::{error, info, instrument, warn};

// ---------------------------------------------------------------------------
// Lifecycle metadata (tags / ownership / archival)
// ---------------------------------------------------------------------------
//
// Tags, owner, and archival state are management/UI metadata, not evaluation
// inputs — kept as discrete `flags` table columns rather than inside `data`
// so they never flow into the evaluation core or over SSE to SDK clients.
// `core::Flag` (and therefore the SSE/`/flags/snapshot` wire format) is
// untouched by this feature.

/// A flag as returned by the dashboard-facing REST API — the evaluation `Flag`
/// plus lifecycle metadata. Never sent over SSE or `/flags/snapshot`; those
/// paths serialize bare `Flag` values read directly from the `data` column.
#[derive(Debug, Serialize)]
pub struct FlagWithMetadata {
    #[serde(flatten)]
    pub flag: Flag,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_email: Option<String>,
    /// `time`'s default (de)serialization is a proprietary space-separated,
    /// triple-colon-offset format that JavaScript's `Date` cannot parse —
    /// `time::serde::rfc3339` gives proper RFC 3339 (`"2026-07-04T03:19:17Z"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(with = "time::serde::rfc3339::option")]
    pub archived_at: Option<time::OffsetDateTime>,
}

/// Request body for `POST /flags` — the evaluation `Flag` plus optional
/// lifecycle metadata set at creation time. In an environment that requires
/// approval, a creation that would serve anything is stored in this shape as
/// the `patch` of a pending `create` change request (see [`create_flag`]).
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct CreateFlagRequest {
    #[serde(flatten)]
    flag: Flag,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    owner_email: Option<String>,
}

// ---------------------------------------------------------------------------
// Environment-scoped path params
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct EnvFlagPath {
    env_id: String,
    key: String,
}

// ---------------------------------------------------------------------------
// Project access helper
// ---------------------------------------------------------------------------

/// Verifies the caller can read the project that owns `env_id`
/// ([`Permission::ProjectRead`]). Workspace admins always pass, an SDK key
/// only for its bound environment.
pub(super) async fn check_env_access(
    db: &sqlx::PgPool,
    jar: &AuthContext,
    env_id: &str,
) -> Result<(), StatusCode> {
    if get_session_claims(jar).is_some() {
        authz::env_access(db, jar, env_id, Permission::ProjectRead).await?;
    } else {
        check_sdk_key_env(jar, env_id)?;
    }
    Ok(())
}

/// An SDK key may only act on the environment it is bound to (the legacy
/// `SDK_KEY` env var has no binding). A no-op for user identities.
pub(super) fn check_sdk_key_env(jar: &AuthContext, env_id: &str) -> Result<(), StatusCode> {
    match crate::auth::sdk_key(jar).and_then(|k| k.environment_id.as_deref()) {
        Some(bound) if bound != env_id => Err(StatusCode::FORBIDDEN),
        _ => Ok(()),
    }
}

/// Authorizes analytics ingest (impressions and goal events). SDK keys may
/// report only for their own environment; users and PATs need
/// [`Permission::AnalyticsIngest`] (and a writing token), so a viewer or
/// `read_only` token cannot skew experiments.
pub(super) async fn check_ingest_access(
    db: &sqlx::PgPool,
    jar: &AuthContext,
    env_id: &str,
) -> Result<(), StatusCode> {
    if get_session_claims(jar).is_some() {
        crate::auth::check_write_scope_ctx(jar)?;
        authz::env_access(db, jar, env_id, Permission::AnalyticsIngest).await?;
        return Ok(());
    }
    check_sdk_key_env(jar, env_id)
}

/// The caller's access for a flag write in `env_id`: [`Permission::FlagWrite`],
/// or [`Permission::FlagWriteProtected`] when the environment is protected.
/// The protection is read again under the environment lock
/// ([`lock_environment_state`]) before the write commits.
pub(crate) async fn flag_write_access(
    db: &sqlx::PgPool,
    jar: &AuthContext,
    env_id: &str,
) -> Result<EnvAccess, StatusCode> {
    let access = authz::env_access(db, jar, env_id, Permission::ProjectRead).await?;
    access.require_flag_write(access.protected)?;
    Ok(access)
}

/// The environment's policy, read under a lock.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EnvLock {
    pub require_approval: bool,
    pub protected: bool,
}

/// [`lock_environment`], returning protection too: write handlers re-check
/// [`EnvAccess::require_flag_write`] with it, so a protection change
/// committed after the first check cannot let the write through (the
/// policy update needs a row lock this shared lock excludes).
pub(crate) async fn lock_environment_state(
    tx: &mut sqlx::PgTransaction<'_>,
    env_id: &str,
) -> Result<EnvLock, StatusCode> {
    let row: (bool, bool) = sqlx::query_as(
        "SELECT require_approval, protected FROM environments WHERE id = $1::uuid FOR SHARE",
    )
    .bind(env_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Environment lock failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    Ok(EnvLock {
        require_approval: row.0,
        protected: row.1,
    })
}

/// Serialize approval-policy changes with mutations of this environment.
///
/// Every flag write takes this shared lock; segment writes take
/// [`lock_environment_for_segment_write`], which excludes it.
pub(crate) async fn lock_environment(
    tx: &mut sqlx::PgTransaction<'_>,
    env_id: &str,
) -> Result<bool, StatusCode> {
    sqlx::query_scalar("SELECT require_approval FROM environments WHERE id = $1::uuid FOR SHARE")
        .bind(env_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Environment lock failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)
}

/// Like [`lock_environment`], but exclusive with every flag write in the
/// environment. A segment change re-expands (and re-revisions) the flags that
/// reference it from inside its transaction; a flag created or re-pointed at
/// the segment concurrently would miss that scan and be published against the
/// old segment, with no corrective event. Excluding flag writes closes that
/// gap: either the flag write commits first and the scan includes it, or it
/// waits and expands against the committed segment. `NO KEY UPDATE` still
/// lets unrelated rows reference the environment (impressions, events).
pub(crate) async fn lock_environment_for_segment_write(
    tx: &mut sqlx::PgTransaction<'_>,
    env_id: &str,
) -> Result<EnvLock, StatusCode> {
    let row: (bool, bool) = sqlx::query_as(
        "SELECT require_approval, protected FROM environments WHERE id = $1::uuid FOR NO KEY UPDATE",
    )
    .bind(env_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Environment lock failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    Ok(EnvLock {
        require_approval: row.0,
        protected: row.1,
    })
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Flag keys must be non-empty, at most 100 characters, and contain only
/// ASCII alphanumerics, underscores, or hyphens. This prevents ambiguous
/// routing, log pollution, and surprises in SDK consumers that use the key
/// as a cache key or filename.
pub(super) fn is_valid_flag_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 100
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The checks every new flag passes, whether it is written at once or when a
/// `create` change request is approved.
fn validate_new_flag(flag: &Flag) -> Result<(), StatusCode> {
    if !is_valid_flag_key(&flag.key) {
        warn!(key = %flag.key, "Rejected create_flag: invalid key");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if flag.rollout_percentage.is_some_and(|p| p > 100) {
        warn!(
            rollout_percentage = ?flag.rollout_percentage,
            "Rejected create_flag: rollout_percentage out of range"
        );
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if let Err(reason) = crate::limits::check_flag(flag) {
        warn!(%reason, "Rejected create_flag: configuration exceeds limits");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    Ok(())
}

/// True when a new flag serves nothing anyone approved could object to: it is
/// switched off and its off value is the built-in `false`. Evaluation of a
/// disabled flag returns `disabled_value` (default `false`) before it looks at
/// rules, rollout, variants or prerequisites, and a disabled flag never
/// satisfies another flag's prerequisite, so none of those fields takes
/// effect until someone enables the flag — which, in an environment that
/// requires approval, is itself a change request.
///
/// A disabled flag with a custom `disabled_value` is not inert: SDKs are
/// served that value.
pub(crate) fn is_inert(flag: &Flag) -> bool {
    !flag.is_enabled
        && matches!(
            flag.disabled_value,
            None | Some(checkgate_core::evaluator::FlagValue::Bool(false))
        )
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// Read-only routes — available to any authenticated user (admin or viewer).
pub fn read_router() -> Router<AppState> {
    Router::new()
        .route("/environments/{env_id}/flags", get(list_flags))
        .route("/environments/{env_id}/flags/{key}", get(get_flag))
}

pub fn write_router() -> Router<AppState> {
    Router::new()
        .route("/environments/{env_id}/flags", post(create_flag))
        .route(
            "/environments/{env_id}/flags/{key}",
            axum::routing::delete(delete_flag).patch(patch_flag),
        )
        .route(
            "/environments/{env_id}/flags/{key}/promote",
            post(promote_flag),
        )
        .route(
            "/environments/{env_id}/flags/{key}/archive",
            post(archive_flag),
        )
        .route(
            "/environments/{env_id}/flags/{key}/unarchive",
            post(unarchive_flag),
        )
}

// ---------------------------------------------------------------------------
// Pagination
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Pagination {
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    offset: usize,
    /// Include archived flags in the results. Defaults to false — archived
    /// flags are hidden from the default dashboard list view.
    #[serde(default)]
    include_archived: bool,
    /// Filter to flags carrying this exact tag.
    #[serde(default)]
    tag: Option<String>,
}

fn default_limit() -> usize {
    200
}

/// Hard ceiling on `limit`, whatever the client asks for. Two reasons: an
/// uncapped `limit` lets one authenticated request pull the entire flag table,
/// and a `usize` too large for `i64` used to wrap to a negative `LIMIT`, which
/// Postgres rejects with a 500 rather than a 4xx.
pub(crate) const MAX_PAGE_LIMIT: i64 = 500;

/// Ceiling on `offset`. Paging deeper than this is a sequential scan, not a query.
pub(crate) const MAX_PAGE_OFFSET: i64 = 1_000_000;

impl Pagination {
    /// `limit` clamped into `0..=MAX_PAGE_LIMIT`, as the `i64` Postgres binds.
    fn limit_i64(&self) -> i64 {
        i64::try_from(self.limit)
            .unwrap_or(MAX_PAGE_LIMIT)
            .clamp(0, MAX_PAGE_LIMIT)
    }

    /// `offset` clamped into `0..=MAX_PAGE_OFFSET`.
    fn offset_i64(&self) -> i64 {
        i64::try_from(self.offset)
            .unwrap_or(MAX_PAGE_OFFSET)
            .clamp(0, MAX_PAGE_OFFSET)
    }
}

/// Builds a `FlagWithMetadata` from a `flags` row that selected
/// `data, tags, owner_email, archived_at`. Returns `None` if `data` doesn't
/// deserialize into a valid `Flag` (defensive — should not happen for rows
/// written by this server).
fn row_to_flag_with_metadata(row: &sqlx::postgres::PgRow) -> Option<FlagWithMetadata> {
    let data: serde_json::Value = row.try_get("data").ok()?;
    let flag: Flag = serde_json::from_value(data).ok()?;
    Some(FlagWithMetadata {
        flag,
        tags: row.try_get("tags").unwrap_or_default(),
        owner_email: row.try_get("owner_email").unwrap_or(None),
        archived_at: row.try_get("archived_at").unwrap_or(None),
    })
}

/// SDK keys ship in browser and mobile bundles, so anyone can read with one:
/// they get the flag and its tags, never the owner's email address. The field
/// is already optional (omitted for flags without an owner).
fn for_caller(mut flag: FlagWithMetadata, sdk_key: bool) -> FlagWithMetadata {
    if sdk_key {
        flag.owner_email = None;
    }
    flag
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[instrument(skip(state, jar))]
async fn list_flags(
    State(state): State<AppState>,
    jar: AuthContext,
    Path(env_id): Path<String>,
    Query(page): Query<Pagination>,
) -> Result<Json<Vec<FlagWithMetadata>>, StatusCode> {
    check_env_access(&state.db, &jar, &env_id).await?;

    let rows = sqlx::query(
        "SELECT data, tags, owner_email, archived_at FROM flags \
         WHERE environment_id = $1::uuid \
           AND ($4 OR archived_at IS NULL) \
           AND ($5::text IS NULL OR tags @> ARRAY[$5]) \
         ORDER BY key ASC LIMIT $2 OFFSET $3",
    )
    .bind(&env_id)
    .bind(page.limit_i64())
    .bind(page.offset_i64())
    .bind(page.include_archived)
    .bind(page.tag.as_deref())
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list flags");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let sdk_key = crate::auth::sdk_key(&jar).is_some();
    let flags: Vec<FlagWithMetadata> = rows
        .iter()
        .filter_map(row_to_flag_with_metadata)
        .map(|flag| for_caller(flag, sdk_key))
        .collect();

    info!(
        count = flags.len(),
        offset = page.offset,
        limit = page.limit,
        env_id = %env_id,
        "Listed flags"
    );
    Ok(Json(flags))
}

/// POST /api/environments/:env_id/flags
///
/// Where no approval is required, the flag is written (an existing key is
/// replaced) and served to SDKs at once — `200` with the flag.
///
/// Where the environment requires approval, an existing key is never
/// replaced (`409`), and only an [inert](is_inert) flag — disabled, serving
/// the built-in `false` — is written at once. Anything else is captured as a
/// pending `create` change request and `202 Accepted` is returned with it
/// (the same contract as a queued PATCH): nothing reaches `flags`, SDK
/// snapshots or the stream until a different person approves it. A second
/// pending creation of the same key is `409`.
#[instrument(skip(state, jar, client, req), fields(flag_key = %req.flag.key))]
async fn create_flag(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path(env_id): Path<String>,
    Json(req): Json<CreateFlagRequest>,
) -> Result<axum::response::Response, StatusCode> {
    use axum::response::IntoResponse;

    flag_write_access(&state.db, &jar, &env_id).await?;
    // A `propose` token never creates flags (`require_project_write` already refuses
    // the route; this is defence in depth). A created flag is served to SDKs at
    // once, and even a disabled one changes what code that already reads the
    // key gets (`false` instead of its own default) — with no review. Creating
    // flags goes through a person.
    if crate::auth::is_propose_token(&jar) {
        warn!(key = %req.flag.key, "Rejected create_flag: propose tokens cannot create flags");
        return Err(StatusCode::FORBIDDEN);
    }
    validate_new_flag(&req.flag)?;

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let env = lock_environment_state(&mut tx, &env_id).await?;
    authz::require_locked(
        &mut tx,
        &jar,
        &env_id,
        &[authz::flag_write_permission(env.protected)],
    )
    .await?;
    let claims = get_session_claims(&jar);
    let actor = claims.as_ref().map(SessionClaims::actor);

    if env.require_approval && !is_inert(&req.flag) {
        let requested_by = actor.ok_or(StatusCode::UNAUTHORIZED)?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM flags WHERE key = $1 AND environment_id = $2::uuid)",
        )
        .bind(&req.flag.key)
        .bind(&env_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| {
            error!(error = %e, "PostgreSQL read failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        if exists {
            return Err(StatusCode::CONFLICT);
        }
        let body = serde_json::to_value(&req).map_err(|e| {
            error!(error = %e, "Failed to serialize flag for a change request");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        let cr = super::change_requests::create_change_request(
            &mut *tx,
            &env_id,
            &req.flag.key,
            &body,
            requested_by,
            super::change_requests::Action::Create,
        )
        .await?;
        super::change_requests::audit_request(
            &mut tx,
            &audit::Actor::from_request(&jar),
            &client,
            audit::Action::ChangeRequestCreate,
            (cr.id, &env_id),
            json!({ "flag_key": cr.flag_key, "kind": cr.action, "requested_by": cr.requested_by }),
        )
        .await?;
        tx.commit()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

        crate::notify::notify(
            state.clone(),
            env_id.clone(),
            crate::integrations::change_request_payload(
                "change_request.opened",
                &env_id,
                &req.flag.key,
                cr.id,
                Some(requested_by.email),
                None,
            ),
        );
        info!(env_id = %env_id, change_request_id = cr.id, "Flag creation queued for approval");
        return Ok((StatusCode::ACCEPTED, Json(cr)).into_response());
    }

    // An existing key is never overwritten in an approval-gated environment (that
    // would bypass approval).
    let created = insert_flag_in_tx(&mut tx, &env_id, req, !env.require_approval).await?;
    audit_flag(
        &mut tx,
        &audit::Actor::from_request(&jar),
        &client,
        FlagChange {
            environment_id: &env_id,
            flag_key: &created.result.flag.key,
            action: FlagAction::Create,
            before: None,
            after: Some(&created.data),
            metadata: None,
        },
    )
    .await?;
    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let created = emit_create(&state, &env_id, created, actor, None).await;
    info!(env_id = %env_id, "Flag created/replaced");
    Ok(Json(created).into_response())
}

/// A flag written by [`insert_flag_in_tx`], held until the transaction commits.
pub(crate) struct CreatedFlag {
    pub result: FlagWithMetadata,
    pub data: serde_json::Value,
    pub revision: i64,
}

/// Inserts a new flag. With `overwrite`, an existing key is replaced;
/// without, an existing key is `409`. The caller holds the environment lock.
pub(crate) async fn insert_flag_in_tx(
    tx: &mut sqlx::PgTransaction<'_>,
    env_id: &str,
    req: CreateFlagRequest,
    overwrite: bool,
) -> Result<CreatedFlag, StatusCode> {
    let data = serde_json::to_value(&req.flag).map_err(|e| {
        error!(error = %e, "Failed to serialize flag for DB write");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let written = sqlx::query(
        "INSERT INTO flags (key, environment_id, data, tags, owner_email) \
         VALUES ($1, $2::uuid, $3, $4, $5) \
         ON CONFLICT (key, environment_id) \
         DO UPDATE SET data = EXCLUDED.data, tags = EXCLUDED.tags, owner_email = EXCLUDED.owner_email WHERE $6 \
         RETURNING revision",
    )
    .bind(&req.flag.key)
    .bind(env_id)
    .bind(&data)
    .bind(&req.tags)
    .bind(&req.owner_email)
    .bind(overwrite)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| {
        error!(error = %e, "PostgreSQL write failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::CONFLICT)?;
    Ok(CreatedFlag {
        revision: written.get("revision"),
        data,
        result: FlagWithMetadata {
            flag: req.flag,
            tags: req.tags,
            owner_email: req.owner_email,
            archived_at: None,
        },
    })
}

/// Inserts the flag a `create` change request holds, on its approval. The
/// stored body is validated again (limits may have changed since it was
/// queued); a key created in the meantime is `409` and the request stays
/// pending.
pub(crate) async fn create_from_request_in_tx(
    tx: &mut sqlx::PgTransaction<'_>,
    env_id: &str,
    key: &str,
    body: serde_json::Value,
) -> Result<CreatedFlag, StatusCode> {
    let req: CreateFlagRequest = serde_json::from_value(body).map_err(|e| {
        error!(error = %e, "Stored flag creation is not a valid flag");
        StatusCode::UNPROCESSABLE_ENTITY
    })?;
    if req.flag.key != key {
        error!(stored = %req.flag.key, key, "Stored flag creation names another key");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    validate_new_flag(&req.flag)?;
    lock_environment(tx, env_id).await?;
    insert_flag_in_tx(tx, env_id, req, false).await
}

/// Writes a flag change to both audit logs inside the change's transaction
/// (M6): if either insert fails, the change rolls back.
pub(crate) async fn audit_flag(
    conn: &mut sqlx::PgConnection,
    actor: &audit::Actor,
    client: &ClientInfo,
    change: FlagChange<'_>,
) -> Result<(), StatusCode> {
    audit::record_flag(conn, actor, client, change)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to write the flag audit records; change rolled back");
            StatusCode::INTERNAL_SERVER_ERROR
        })
}

/// Side effects of a committed creation (its audit records were written in
/// its transaction): publish, webhook.
pub(crate) async fn emit_create(
    state: &AppState,
    env_id: &str,
    created: CreatedFlag,
    actor: Option<Actor<'_>>,
    metadata: Option<&serde_json::Value>,
) -> FlagWithMetadata {
    let key = created.result.flag.key.clone();
    publish_flag_change(
        state,
        env_id,
        &created.result.flag,
        created.revision,
        "create_flag",
    )
    .await;

    let wh_payload = super::webhooks::flag_event_payload(
        "flag.created",
        env_id,
        &key,
        Some(&created.data),
        actor.map(|a| a.email),
        metadata,
    );
    crate::notify::notify(state.clone(), env_id.to_string(), wh_payload);
    created.result
}

#[instrument(skip(state, jar), fields(flag_key = %path.key))]
async fn get_flag(
    State(state): State<AppState>,
    jar: AuthContext,
    Path(path): Path<EnvFlagPath>,
) -> Result<Json<FlagWithMetadata>, StatusCode> {
    check_env_access(&state.db, &jar, &path.env_id).await?;
    let row = sqlx::query(
        "SELECT data, tags, owner_email, archived_at FROM flags \
         WHERE key = $1 AND environment_id = $2::uuid",
    )
    .bind(&path.key)
    .bind(&path.env_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "DB error fetching flag");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;

    let flag = row_to_flag_with_metadata(&row).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let flag = for_caller(flag, crate::auth::sdk_key(&jar).is_some());

    info!(env_id = %path.env_id, "Flag retrieved");
    Ok(Json(flag))
}

#[instrument(skip(state, jar, client), fields(flag_key = %path.key))]
async fn delete_flag(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path(path): Path<EnvFlagPath>,
) -> Result<StatusCode, StatusCode> {
    flag_write_access(&state.db, &jar, &path.env_id).await?;

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let env = lock_environment_state(&mut tx, &path.env_id).await?;
    authz::require_locked(
        &mut tx,
        &jar,
        &path.env_id,
        &[authz::flag_write_permission(env.protected)],
    )
    .await?;
    if env.require_approval {
        return Err(StatusCode::CONFLICT);
    }

    // RETURNING captures before_data for the audit log atomically with the delete.
    let row = sqlx::query(
        "DELETE FROM flags WHERE key = $1 AND environment_id = $2::uuid RETURNING data, revision",
    )
    .bind(&path.key)
    .bind(&path.env_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "PostgreSQL delete failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    let before_data: Option<serde_json::Value> = row.try_get("data").ok();
    audit_flag(
        &mut tx,
        &audit::Actor::from_request(&jar),
        &client,
        FlagChange {
            environment_id: &path.env_id,
            flag_key: &path.key,
            action: FlagAction::Delete,
            before: before_data.as_ref(),
            after: None,
            metadata: None,
        },
    )
    .await?;

    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let claims = get_session_claims(&jar);
    let actor = claims.as_ref().map(SessionClaims::actor);

    // The deleted row's last revision: a later re-create always gets a higher
    // one, so SDKs ignore this delete if it arrives after that re-create.
    let revision: i64 = row
        .try_get("revision")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let msg = delete_message(&path.env_id, &path.key, revision);
    publish_update(&state, &msg, "delete_flag").await;

    let wh_payload = super::webhooks::flag_event_payload(
        "flag.deleted",
        &path.env_id,
        &path.key,
        before_data.as_ref(),
        actor.map(|a| a.email),
        None,
    );
    crate::notify::notify(state.clone(), path.env_id.clone(), wh_payload);

    info!(env_id = %path.env_id, "Flag deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// Merges `patch` onto the flag JSON currently stored for `key`/`env_id` and
/// validates the result deserializes to a valid [`Flag`] with an in-range
/// rollout — without writing anything. Shared by the direct-apply path and
/// the change-request approval path so both reject the same way, and by the
/// approval-required path so a request is only queued if it would actually
/// apply cleanly.
///
/// Also pulls `tags`/`owner_email` (and drops `key`) out of the patch, since
/// those are discrete columns, not part of `data` — see the module-level
/// comment on [`FlagWithMetadata`].
pub(super) async fn merge_and_validate(
    db: impl sqlx::PgExecutor<'_>,
    env_id: &str,
    key: &str,
    patch: serde_json::Value,
) -> Result<
    (
        serde_json::Value,
        serde_json::Value,
        Flag,
        Option<Vec<String>>,
        Option<Option<String>>,
    ),
    StatusCode,
> {
    if !patch.is_object() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let before_val: serde_json::Value =
        sqlx::query_scalar("SELECT data FROM flags WHERE key = $1 AND environment_id = $2::uuid")
            .bind(key)
            .bind(env_id)
            .fetch_optional(db)
            .await
            .map_err(|e| {
                error!(error = %e, "PostgreSQL read failed");
                StatusCode::INTERNAL_SERVER_ERROR
            })?
            .ok_or_else(|| {
                info!("Flag not found for PATCH");
                StatusCode::NOT_FOUND
            })?;
    let (flag_val, flag, new_tags, new_owner_email) = merge_patch(&before_val, patch)?;
    Ok((before_val, flag_val, flag, new_tags, new_owner_email))
}

/// What [`merge_patch`] produces: the merged data, the flag it parses to,
/// and the `tags` / `owner_email` the patch set (outer `None`: unchanged).
pub(crate) type MergedPatch = (
    serde_json::Value,
    Flag,
    Option<Vec<String>>,
    Option<Option<String>>,
);

/// The pure part of [`merge_and_validate`]: `patch` merged over the stored
/// `before` data and validated, with `tags`/`owner_email` pulled out. No
/// database access, so the write path runs it on the row it already holds
/// (M8: one round trip fewer under the flag's row lock).
pub(crate) fn merge_patch(
    before_val: &serde_json::Value,
    mut patch: serde_json::Value,
) -> Result<MergedPatch, StatusCode> {
    if !patch.is_object() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let (mut new_tags, mut new_owner_email) = (None, None);
    if let serde_json::Value::Object(ref mut m) = patch {
        m.remove("key");
        if let Some(v) = m.remove("tags") {
            new_tags = Some(
                serde_json::from_value::<Vec<String>>(v)
                    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?,
            );
        }
        if let Some(v) = m.remove("owner_email") {
            if !v.is_null() && !v.is_string() {
                return Err(StatusCode::UNPROCESSABLE_ENTITY);
            }
            new_owner_email = Some(v.as_str().map(str::to_string));
        }
    }

    let mut flag_val = before_val.clone();
    if let (serde_json::Value::Object(map), serde_json::Value::Object(patch_map)) =
        (&mut flag_val, patch)
    {
        for (k, v) in patch_map {
            map.insert(k, v);
        }
    }

    let flag: Flag = serde_json::from_value(flag_val.clone()).map_err(|e| {
        error!(error = %e, "Merged flag is not a valid Flag — patch rejected");
        StatusCode::UNPROCESSABLE_ENTITY
    })?;

    if flag.rollout_percentage.is_some_and(|p| p > 100) {
        warn!(
            rollout_percentage = ?flag.rollout_percentage,
            "Rejected patch_flag: rollout_percentage out of range"
        );
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if let Err(reason) = crate::limits::check_flag(&flag) {
        warn!(%reason, "Rejected patch_flag: configuration exceeds limits");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    Ok((flag_val, flag, new_tags, new_owner_email))
}

/// Flag mutation and its before/after values, held until the enclosing transaction commits.
pub(crate) struct AppliedPatch {
    pub result: FlagWithMetadata,
    pub before: serde_json::Value,
    pub data: serde_json::Value,
    /// The flag row's revision after this write (see `upsert_message`).
    pub revision: i64,
}

pub(crate) async fn apply_patch_in_tx(
    db_tx: &mut sqlx::PgTransaction<'_>,
    _env_locked: &EnvLock,
    env_id: &str,
    key: &str,
    patch: serde_json::Value,
) -> Result<AppliedPatch, StatusCode> {
    // Every patch path (direct, scheduled, change-request approval) already
    // holds the environment's shared lock (`_env_locked`, from
    // `lock_environment_state`), so it serializes with segment writes before
    // taking the flag's row lock (M8: not taken a second time).
    //
    // The row lock and the stored data in one statement (M8): writers of one
    // flag queue on this lock, so every round trip after it lengthens the
    // queue. The merge below is pure.
    let rec = sqlx::query(
        "SELECT data, tags, owner_email, archived_at FROM flags \
         WHERE key = $1 AND environment_id = $2::uuid FOR UPDATE",
    )
    .bind(key)
    .bind(env_id)
    .fetch_optional(&mut **db_tx)
    .await
    .map_err(|e| {
        error!(error = %e, "PostgreSQL read failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;

    let before_val: serde_json::Value = rec.try_get("data").map_err(|e| {
        error!(error = %e, "Stored flag data unreadable");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let (flag_val, flag, new_tags, new_owner_email) = merge_patch(&before_val, patch)?;

    // Only touch tags/owner_email if the patch provided them — otherwise keep
    // whatever is already stored (read above under the same row lock).
    let tags: Vec<String> = new_tags.unwrap_or(rec.try_get("tags").unwrap_or_default());
    let owner_email: Option<String> =
        new_owner_email.unwrap_or(rec.try_get("owner_email").unwrap_or(None));
    let archived_at: Option<time::OffsetDateTime> = rec.try_get("archived_at").unwrap_or(None);

    let revision: i64 = sqlx::query_scalar(
        "UPDATE flags SET data = $1, tags = $2, owner_email = $3 \
         WHERE key = $4 AND environment_id = $5::uuid RETURNING revision",
    )
    .bind(&flag_val)
    .bind(&tags)
    .bind(&owner_email)
    .bind(key)
    .bind(env_id)
    .fetch_one(&mut **db_tx)
    .await
    .map_err(|e| {
        error!(error = %e, "PostgreSQL update failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    Ok(AppliedPatch {
        result: FlagWithMetadata {
            flag,
            tags,
            owner_email,
            archived_at,
        },
        before: before_val,
        data: flag_val,
        revision,
    })
}

/// The audit records of an applied patch, written in its transaction.
/// `metadata`: the change request or scheduled change that applied it.
pub(crate) async fn audit_patch(
    conn: &mut sqlx::PgConnection,
    actor: &audit::Actor,
    client: &ClientInfo,
    env_id: &str,
    key: &str,
    applied: &AppliedPatch,
    metadata: Option<&serde_json::Value>,
) -> Result<(), StatusCode> {
    audit_flag(
        conn,
        actor,
        client,
        FlagChange {
            environment_id: env_id,
            flag_key: key,
            action: FlagAction::Update,
            before: Some(&applied.before),
            after: Some(&applied.data),
            metadata,
        },
    )
    .await
}

/// Emit side effects only after the flag and workflow status (and their
/// audit records) have committed: publish, webhook.
pub(crate) async fn emit_patch(
    state: &AppState,
    env_id: &str,
    key: &str,
    applied: AppliedPatch,
    actor: Option<Actor<'_>>,
    scheduled_change_id: Option<&str>,
) -> FlagWithMetadata {
    let metadata = scheduled_change_id.map(|id| json!({"scheduled_change_id": id}));

    publish_flag_change(
        state,
        env_id,
        &applied.result.flag,
        applied.revision,
        "patch_flag",
    )
    .await;

    let wh_payload = super::webhooks::flag_event_payload(
        if scheduled_change_id.is_some() {
            "flag.scheduled_change_applied"
        } else {
            "flag.updated"
        },
        env_id,
        key,
        Some(&applied.data),
        actor.map(|a| a.email),
        metadata.as_ref(),
    );
    crate::notify::notify(state.clone(), env_id.to_string(), wh_payload);

    applied.result
}

/// PATCH /api/environments/:env_id/flags/:key — partial update via JSON merge.
///
/// Only provided fields are changed; omitted fields retain their current values.
/// The `key` field is excluded from the patch to prevent key aliasing.
///
/// If the environment has `require_approval` set, the patch is not applied —
/// it's captured as a pending [`super::change_requests::ChangeRequestInfo`]
/// and `202 Accepted` is returned instead of `200 OK`. The patch is validated
/// (would it produce a valid flag?) before being queued, so approval doesn't
/// surface a validation error later on someone else's click.
///
/// A `propose` token's patch is always queued this way, approval required or
/// not: such a token never applies a change itself.
#[instrument(skip(state, jar, client, patch), fields(flag_key = %path.key))]
async fn patch_flag(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path(path): Path<EnvFlagPath>,
    Json(patch): Json<serde_json::Value>,
) -> Result<axum::response::Response, StatusCode> {
    use axum::response::IntoResponse;

    // Queuing a change request needs the same permission as applying the
    // change: an approver applies it, but the request is the caller's.
    flag_write_access(&state.db, &jar, &path.env_id).await?;

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let env = lock_environment_state(&mut tx, &path.env_id).await?;
    authz::require_locked(
        &mut tx,
        &jar,
        &path.env_id,
        &[authz::flag_write_permission(env.protected)],
    )
    .await?;
    let require_approval = env.require_approval;
    let claims = get_session_claims(&jar);
    let actor = claims.as_ref().map(SessionClaims::actor);
    if !require_approval && !crate::auth::is_propose_token(&jar) {
        let applied = apply_patch_in_tx(&mut tx, &env, &path.env_id, &path.key, patch).await?;
        audit_patch(
            &mut tx,
            &audit::Actor::from_request(&jar),
            &client,
            &path.env_id,
            &path.key,
            &applied,
            None,
        )
        .await?;
        tx.commit()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let updated = emit_patch(&state, &path.env_id, &path.key, applied, actor, None).await;
        return Ok(Json(updated).into_response());
    }
    let requested_by = actor.ok_or(StatusCode::UNAUTHORIZED)?;
    merge_and_validate(&mut *tx, &path.env_id, &path.key, patch.clone()).await?;
    let cr = super::change_requests::create_change_request(
        &mut *tx,
        &path.env_id,
        &path.key,
        &patch,
        requested_by,
        super::change_requests::Action::Update,
    )
    .await?;
    super::change_requests::audit_request(
        &mut tx,
        &audit::Actor::from_request(&jar),
        &client,
        audit::Action::ChangeRequestCreate,
        (cr.id, &path.env_id),
        json!({ "flag_key": cr.flag_key, "kind": cr.action, "requested_by": cr.requested_by }),
    )
    .await?;
    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // A queued request is waiting on a human, so it's the event most worth
    // surfacing in chat — nothing applies until someone reviews it.
    crate::notify::notify(
        state.clone(),
        path.env_id.clone(),
        crate::integrations::change_request_payload(
            "change_request.opened",
            &path.env_id,
            &path.key,
            cr.id,
            Some(requested_by.email),
            None,
        ),
    );

    info!(env_id = %path.env_id, flag_key = %path.key, "Flag patch queued for approval");
    Ok((StatusCode::ACCEPTED, Json(cr)).into_response())
}

/// POST /api/environments/:env_id/flags/:key/promote
///
/// Copies a flag's configuration from one environment to another (the target
/// environment is specified in the JSON body as `target_env_id`).
/// This is the "promote to production" flow.
#[instrument(skip(state, jar, client), fields(flag_key = %path.key))]
async fn promote_flag(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path(path): Path<EnvFlagPath>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<Flag>, StatusCode> {
    check_env_access(&state.db, &jar, &path.env_id).await?;
    let target_env_id = body
        .get("target_env_id")
        .and_then(|v| v.as_str())
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?
        .to_string();
    // The target may be in another project: its own permissions decide.
    flag_write_access(&state.db, &jar, &target_env_id).await?;

    let mut db_tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let env = lock_environment_state(&mut db_tx, &target_env_id).await?;
    authz::require_locked(
        &mut db_tx,
        &jar,
        &target_env_id,
        &[authz::flag_write_permission(env.protected)],
    )
    .await?;
    if env.require_approval {
        return Err(StatusCode::CONFLICT);
    }

    // Read source flag.
    let rec = sqlx::query("SELECT data FROM flags WHERE key = $1 AND environment_id = $2::uuid")
        .bind(&path.key)
        .bind(&path.env_id)
        .fetch_optional(&mut *db_tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to read source flag for promote");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)?;

    let flag_val: serde_json::Value = rec
        .try_get("data")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let flag: Flag =
        serde_json::from_value(flag_val.clone()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // Upsert into target environment.
    let revision: i64 = sqlx::query_scalar(
        "INSERT INTO flags (key, environment_id, data) VALUES ($1, $2::uuid, $3) \
         ON CONFLICT (key, environment_id) DO UPDATE SET data = EXCLUDED.data \
         RETURNING revision",
    )
    .bind(&path.key)
    .bind(&target_env_id)
    .bind(&flag_val)
    .fetch_one(&mut *db_tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to write promoted flag");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let promote_meta = serde_json::json!({"from_env_id": path.env_id, "to_env_id": target_env_id});
    audit_flag(
        &mut db_tx,
        &audit::Actor::from_request(&jar),
        &client,
        FlagChange {
            environment_id: &target_env_id,
            flag_key: &path.key,
            action: FlagAction::Promote,
            before: None,
            after: Some(&flag_val),
            metadata: Some(&promote_meta),
        },
    )
    .await?;

    db_tx.commit().await.map_err(|e| {
        error!(error = %e, "Transaction commit failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let claims = get_session_claims(&jar);
    let actor = claims.as_ref().map(SessionClaims::actor);

    publish_flag_change(&state, &target_env_id, &flag, revision, "promote_flag").await;

    let wh_payload = super::webhooks::flag_event_payload(
        "flag.promoted",
        &target_env_id,
        &path.key,
        Some(&flag_val),
        actor.map(|a| a.email),
        Some(&promote_meta),
    );
    crate::notify::notify(state.clone(), target_env_id.clone(), wh_payload);

    info!(
        from_env = %path.env_id,
        to_env = %target_env_id,
        "Flag promoted"
    );
    Ok(Json(flag))
}

/// POST /api/environments/:env_id/flags/:key/archive
/// POST /api/environments/:env_id/flags/:key/unarchive
///
/// Archiving is a pure dashboard/management concept — it hides a flag from
/// the default list view to help teams find flags that are safe to clean up.
/// It has **no effect on evaluation**: `is_enabled`/`rollout_percentage`
/// remain the only kill-switches, so an archived flag keeps behaving exactly
/// as before for any client still evaluating it. No SSE update or webhook is
/// fired, since nothing evaluation-relevant changed.
async fn set_archived(
    state: &AppState,
    jar: &AuthContext,
    client: &ClientInfo,
    path: &EnvFlagPath,
    archived: bool,
) -> Result<Json<FlagWithMetadata>, StatusCode> {
    flag_write_access(&state.db, jar, &path.env_id).await?;

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    // Re-checked under the environment lock (M8, review C-A3), as every other
    // flag write: a demotion or a protection change that commits first is
    // seen here.
    let env = lock_environment_state(&mut tx, &path.env_id).await?;
    authz::require_locked(
        &mut tx,
        jar,
        &path.env_id,
        &[authz::flag_write_permission(env.protected)],
    )
    .await?;
    let row = sqlx::query(
        "UPDATE flags SET archived_at = CASE WHEN $3 THEN NOW() ELSE NULL END \
         WHERE key = $1 AND environment_id = $2::uuid \
         RETURNING data, tags, owner_email, archived_at",
    )
    .bind(&path.key)
    .bind(&path.env_id)
    .bind(archived)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "PostgreSQL update failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;

    let flag_with_metadata =
        row_to_flag_with_metadata(&row).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;

    let metadata = json!({ "archived": archived });
    audit_flag(
        &mut tx,
        &audit::Actor::from_request(jar),
        client,
        FlagChange {
            environment_id: &path.env_id,
            flag_key: &path.key,
            action: if archived {
                FlagAction::Archive
            } else {
                FlagAction::Unarchive
            },
            before: None,
            after: None,
            metadata: Some(&metadata),
        },
    )
    .await?;
    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    info!(env_id = %path.env_id, archived, "Flag archive state changed");
    Ok(Json(flag_with_metadata))
}

#[instrument(skip(state, jar, client), fields(flag_key = %path.key))]
async fn archive_flag(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path(path): Path<EnvFlagPath>,
) -> Result<Json<FlagWithMetadata>, StatusCode> {
    set_archived(&state, &jar, &client, &path, true).await
}

#[instrument(skip(state, jar, client), fields(flag_key = %path.key))]
async fn unarchive_flag(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path(path): Path<EnvFlagPath>,
) -> Result<Json<FlagWithMetadata>, StatusCode> {
    set_archived(&state, &jar, &client, &path, false).await
}

// ---------------------------------------------------------------------------
// Redis helpers
// ---------------------------------------------------------------------------

/// Serializes an UPSERT change event. `revision` comes from the flag row, so
/// an SDK can drop an event that arrives after a newer one for the same flag.
pub(crate) fn upsert_message(env_id: &str, flag: &Flag, revision: i64) -> String {
    json!({"type": "UPSERT", "env_id": env_id, "flag": flag, "revision": revision}).to_string()
}

/// Serializes a DELETE change event carrying the deleted row's last revision
/// (the SSE bootstrap also sends one per recent tombstone).
pub(crate) fn delete_message(env_id: &str, key: &str, revision: i64) -> String {
    json!({"type": "DELETE", "env_id": env_id, "key": key, "revision": revision}).to_string()
}

use crate::sync::RESYNC_MESSAGE;

/// Publishes a committed flag change with its segment references expanded.
///
/// If the environment's segments cannot be read, nothing is published.
/// Expanding against an empty segment map (the old fallback) silently drops
/// every segment rule, yet the event carries the new revision: SDKs apply it,
/// and reconciliation sees that revision as relayed, so the stripped flag stays
/// live until its next change. Instead, this instance's clients of the
/// environment re-bootstrap from PostgreSQL now, and other instances find the
/// unrelayed revision through reconciliation — the same recovery as a writer
/// that died between commit and publish.
pub(crate) async fn publish_flag_change(
    state: &AppState,
    env_id: &str,
    flag: &Flag,
    revision: i64,
    op: &str,
) {
    match super::segments::load_env_segments(env_id, &state.db).await {
        Ok(segment_map) => {
            let expanded = super::segments::expand_flag_with_segments(flag.clone(), &segment_map);
            publish_update(state, &upsert_message(env_id, &expanded, revision), op).await;
        }
        Err(e) => {
            warn!(
                error = %e,
                operation = op,
                env_id,
                "Could not read segments to expand a committed flag change — \
                 resyncing this environment's clients instead of publishing it"
            );
            state
                .metrics
                .resync(crate::metrics::ResyncTrigger::segment_read_failed);
            crate::sync::relay(
                state,
                crate::sync::SyncEvent::resync_env(env_id.to_string()),
            );
        }
    }
}

/// Publish a flag change event to every instance through Redis.
///
/// The DB write has already committed, so a Redis failure never fails the
/// request. Instead the event is handed straight to this instance's SSE
/// clients, and a `RESYNC` broadcast is retried in the background until Redis
/// is back, so clients of the other instances re-bootstrap the state they
/// missed. Should this instance die first, the other instances' reconciliation
/// (`crate::sync`) still finds the unrelayed commit.
pub(crate) async fn publish_update(state: &AppState, msg: &str, op: &str) {
    let started = std::time::Instant::now();
    state.metrics.flag_updates.inc();
    let mut result = publish_once(state, msg).await;
    if result.is_err() {
        // The connection manager reconnects after a failure; one quick retry
        // covers a connection that simply went stale.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        result = publish_once(state, msg).await;
    }
    state
        .metrics
        .flag_publish_duration
        .observe(started.elapsed().as_secs_f64());
    let Err(e) = result else { return };
    state.metrics.flag_update_publish_failures.inc();
    warn!(
        error = %e,
        operation = op,
        "Redis publish failed — delivered locally, other instances will resync"
    );
    crate::sync::relay(state, crate::sync::SyncEvent::parse(msg.to_string()));
    schedule_resync(state);
}

/// One publish attempt, bounded so a Redis outage (during which the connection
/// manager keeps reconnecting) cannot stall the write request behind it.
async fn publish_once(state: &AppState, msg: &str) -> Result<(), String> {
    let mut conn = state.redis_conn.clone();
    match tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        conn.publish::<_, _, ()>(crate::sync::updates_channel(), msg),
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timed out".to_string()),
    }
}

/// Retries a `RESYNC` broadcast until Redis accepts it or the server shuts
/// down. At most one retry loop runs per instance; each attempt is bounded.
fn schedule_resync(state: &AppState) {
    use std::sync::atomic::Ordering;
    if state.resync_pending.swap(true, Ordering::AcqRel) {
        return;
    }
    state.metrics.resync_pending.set(1);
    let mut conn = state.redis_conn.clone();
    let pending = std::sync::Arc::clone(&state.resync_pending);
    let metrics = std::sync::Arc::clone(&state.metrics);
    let cancel = state.lifecycle.shutdown.clone();
    tokio::spawn(async move {
        let mut delay = std::time::Duration::from_secs(1);
        loop {
            if crate::sync::sleep_or_cancel(delay, &cancel).await {
                info!("Shutdown — abandoning pending resync broadcast");
                break;
            }
            let attempt = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                conn.publish::<_, _, ()>(crate::sync::updates_channel(), RESYNC_MESSAGE),
            )
            .await;
            match attempt {
                Ok(Ok(())) => {
                    info!("Redis reachable again — resync broadcast sent");
                    break;
                }
                Ok(Err(e)) => warn!(error = %e, "Resync broadcast failed — retrying"),
                Err(_) => warn!("Resync broadcast timed out — retrying"),
            }
            metrics.resync_broadcast_failures.inc();
            delay = delay
                .saturating_mul(2)
                .min(std::time::Duration::from_secs(30));
        }
        pending.store(false, Ordering::Release);
        metrics.resync_pending.set(0);
    });
}
