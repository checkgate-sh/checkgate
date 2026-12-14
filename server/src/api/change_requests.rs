//! Approval workflow for flag mutations. When an environment has
//! `require_approval` set, `PATCH /environments/{env_id}/flags/{key}` no
//! longer applies immediately — it's captured here as a pending change
//! request that a *different* editor/admin must approve before it takes
//! effect. Creating a flag that would serve anything (`POST …/flags` with an
//! enabled flag or a custom off value) is captured the same way, as a
//! `create` request. See `super::flags::patch_flag` and
//! `super::flags::create_flag` for the queueing side.

use crate::audit_events as audit;
use crate::auth::{Actor, AuthContext, get_session_claims};
use crate::authz::{self, EnvAccess, Permission};
use crate::sessions::ClientInfo;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use tracing::{error, info, warn};

fn format_rfc3339(dt: time::OffsetDateTime) -> String {
    dt.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| dt.to_string())
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// What approving a change request does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    /// Merge `patch` onto the existing flag (a queued PATCH).
    Update,
    /// Insert the new flag `patch` holds in full (a queued POST).
    Create,
}

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Action::Update => "update",
            Action::Create => "create",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ChangeRequestInfo {
    pub id: i64,
    pub environment_id: String,
    pub flag_key: String,
    /// `update` (a PATCH: `patch` is merged onto the flag) or `create` (a new
    /// flag: `patch` is the whole creation body).
    pub action: String,
    pub patch: serde_json::Value,
    pub requested_by: String,
    pub status: String,
    pub reviewed_by: Option<String>,
    pub reason: Option<String>,
    pub created_at: String,
    pub reviewed_at: Option<String>,
}

fn row_to_info(row: &sqlx::postgres::PgRow) -> ChangeRequestInfo {
    ChangeRequestInfo {
        id: row.get("id"),
        environment_id: row.get("environment_id"),
        flag_key: row.get("flag_key"),
        action: row.get("action"),
        patch: row.get("patch"),
        requested_by: row.get("requested_by"),
        status: row.get("status"),
        reviewed_by: row.get("reviewed_by"),
        reason: row.get("reason"),
        created_at: format_rfc3339(row.get("created_at")),
        reviewed_at: row
            .get::<Option<time::OffsetDateTime>, _>("reviewed_at")
            .map(format_rfc3339),
    }
}

#[derive(Deserialize)]
pub struct ListQuery {
    status: Option<String>,
}

#[derive(Deserialize)]
pub struct RejectRequest {
    #[serde(default)]
    reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Inserts a new pending change request. Called by `super::flags::patch_flag`
/// and `super::flags::create_flag` once they have validated that it would
/// apply cleanly. A second pending `create` of the same key is `409` (unique
/// index `idx_change_requests_one_pending_create`).
///
/// The requester is stored by user id (`requested_by_user_id`, which decides
/// ownership and self-approval) and by email (`requested_by`, the snapshot
/// the API shows). `requester_id_verified` records that the id is the account
/// this request was authenticated as, not one inferred from an address
/// (migration 032).
pub(crate) async fn create_change_request(
    db: impl sqlx::PgExecutor<'_>,
    env_id: &str,
    flag_key: &str,
    patch: &serde_json::Value,
    requested_by: Actor<'_>,
    action: Action,
) -> Result<ChangeRequestInfo, StatusCode> {
    let row = sqlx::query(
        "INSERT INTO change_requests \
             (environment_id, flag_key, patch, requested_by, requested_by_user_id, \
              requester_id_verified, action) \
         VALUES ($1::uuid, $2, $3, $4, $5, true, $6) \
         RETURNING id, environment_id::text, flag_key, action, patch, requested_by, status, \
                   reviewed_by, reason, created_at, reviewed_at",
    )
    .bind(env_id)
    .bind(flag_key)
    .bind(patch)
    .bind(requested_by.email)
    .bind(requested_by.user_id)
    .bind(action.as_str())
    .fetch_one(db)
    .await
    .map_err(|e| {
        if e.as_database_error()
            .is_some_and(|d| d.is_unique_violation())
        {
            warn!(
                flag_key,
                "Rejected change request: this key already has a pending creation"
            );
            return StatusCode::CONFLICT;
        }
        error!(error = %e, "Failed to create change request");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    Ok(row_to_info(&row))
}

/// Records a change-request event (M6) on `conn`, the transaction that made
/// the change.
pub(crate) async fn audit_request(
    conn: &mut sqlx::PgConnection,
    actor: &audit::Actor,
    client: &ClientInfo,
    action: audit::Action,
    (id, env_id): (i64, &str),
    details: serde_json::Value,
) -> Result<(), StatusCode> {
    audit::record_at(
        conn,
        audit::Event {
            action,
            outcome: audit::Outcome::Success,
            actor,
            client,
            target_type: Some("change_request"),
            target_id: Some(id.to_string()),
            details: Some(details),
        },
        audit::Place::environment(env_id),
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to write the change request audit event");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

/// Whether the requester of a change request can no longer have it applied
/// (M8, review F3): a person who is disabled or deleted, or a service account
/// that is disabled or deleted (M6). Their pending requests are withdrawn
/// when they are stopped; this refuses an approval that races that, or one
/// that follows a rollback and re-upgrade. The person's row is locked, so a
/// concurrent disable is either seen here or waits for this approval (the
/// disable skips request rows an approval holds). Ids come from one
/// sequence, so a person's id is never a service account's.
async fn requester_is_stopped(
    tx: &mut sqlx::PgTransaction<'_>,
    requester: Option<i64>,
) -> Result<bool, StatusCode> {
    let Some(id) = requester else {
        return Ok(false);
    };
    let failed = |e: sqlx::Error| {
        if e.as_database_error()
            .and_then(|d| d.code())
            .is_some_and(|c| c == "40P01")
        {
            warn!("Approval: deadlock re-checking the requester; answered 409");
            return StatusCode::CONFLICT;
        }
        error!(error = %e, "Failed to read the requester's state");
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let person: Option<bool> =
        sqlx::query_scalar("SELECT disabled_at IS NOT NULL FROM users WHERE id = $1 FOR SHARE")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(failed)?;
    if let Some(disabled) = person {
        return Ok(disabled);
    }
    let service: Option<bool> = sqlx::query_scalar(
        "SELECT disabled_at IS NOT NULL FROM service_accounts WHERE id = $1 FOR SHARE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(failed)?;
    // Neither exists: the requester was deleted.
    Ok(service.unwrap_or(true))
}

/// Whose pending work [`withdraw_pending`] withdraws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Author {
    /// A service account (M6-7).
    ServiceAccount,
    /// A person (M8): disabled or deleted by an administrator.
    Person,
}

impl Author {
    /// The `details` key naming the author, and the reason prefix.
    const fn labels(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::ServiceAccount => (
                "requested_by_service_account",
                "service_account",
                "the service account",
            ),
            Self::Person => ("requested_by_user", "user", "the account"),
        }
    }
}

/// Incident response: what a disabled or deleted account left waiting is
/// withdrawn in the caller's transaction, so nobody approves a change it
/// filed before it was stopped, and no schedule it set runs if it is
/// reactivated. Its pending change requests become `rejected` (reviewer: the
/// administrator who stopped it, with a reason); its pending scheduled
/// changes are deleted; each is audited. Returns the counts.
///
/// Rows another transaction holds (an approval or a scheduler run in
/// progress) are skipped, never waited for: that transaction re-checks the
/// author under a lock on the account, which the caller holds, so it sees
/// the account stopped once this commits and refuses or cancels on its own.
/// Waiting here instead would deadlock with it (review C-A2).
pub(crate) async fn withdraw_pending(
    conn: &mut sqlx::PgConnection,
    (ctx, claims, client): (&AuthContext, &crate::auth::SessionClaims, &ClientInfo),
    (author, account_id): (Author, i64),
    reason: &str,
) -> Result<(usize, usize), sqlx::Error> {
    let (author_key, reason_prefix, who) = author.labels();
    let requests = sqlx::query(
        "UPDATE change_requests SET status = 'rejected', reviewed_by = $2, \
                reviewed_by_user_id = $3, reviewed_at = NOW(), reason = $4 \
         WHERE id IN (SELECT id FROM change_requests \
                       WHERE requested_by_user_id = $1 AND requester_id_verified \
                         AND status = 'pending' \
                       FOR UPDATE SKIP LOCKED) \
         RETURNING id, environment_id::text AS environment_id, flag_key, action",
    )
    .bind(account_id)
    .bind(&claims.email)
    .bind(claims.user_id)
    .bind(format!("Withdrawn: {who} was {reason}."))
    .fetch_all(&mut *conn)
    .await?;
    let schedules = sqlx::query(
        "DELETE FROM scheduled_changes \
         WHERE id IN (SELECT id FROM scheduled_changes \
                       WHERE created_by_user_id = $1 AND executed_at IS NULL \
                       FOR UPDATE SKIP LOCKED) \
         RETURNING id::text AS id, environment_id::text AS environment_id, flag_key, \
                   scheduled_at::text AS scheduled_at",
    )
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await?;
    let actor = audit::Actor::from_ctx(ctx, claims);
    let why = format!("{reason_prefix}_{reason}");
    for r in &requests {
        let env: String = r.get("environment_id");
        let mut details = json!({
            "flag_key": r.get::<String, _>("flag_key"),
            "kind": r.get::<String, _>("action"),
            "reason": why,
        });
        if let Some(map) = details.as_object_mut() {
            map.insert(author_key.into(), json!(account_id));
        }
        audit::record_at(
            conn,
            audit::Event {
                action: audit::Action::ChangeRequestReject,
                outcome: audit::Outcome::Success,
                actor: &actor,
                client,
                target_type: Some("change_request"),
                target_id: Some(r.get::<i64, _>("id").to_string()),
                details: Some(details),
            },
            audit::Place::environment(&env),
        )
        .await?;
    }
    for r in &schedules {
        let env: String = r.get("environment_id");
        audit::record_at(
            conn,
            audit::Event {
                action: audit::Action::ScheduleDelete,
                outcome: audit::Outcome::Success,
                actor: &actor,
                client,
                target_type: Some("scheduled_change"),
                target_id: Some(r.get::<String, _>("id")),
                details: Some(json!({
                    "flag_key": r.get::<String, _>("flag_key"),
                    "scheduled_at": r.get::<String, _>("scheduled_at"),
                    "scheduled_by_user_id": account_id,
                    "reason": why,
                })),
            },
            audit::Place::environment(&env),
        )
        .await?;
    }
    Ok((requests.len(), schedules.len()))
}

/// Locks and returns a pending change request, verifying it belongs to `env_id`.
async fn lock_pending(
    tx: &mut sqlx::PgTransaction<'_>,
    env_id: &str,
    id: i64,
) -> Result<sqlx::postgres::PgRow, StatusCode> {
    sqlx::query(
        "SELECT id, environment_id::text, flag_key, action, patch, requested_by, \
                CASE WHEN requester_id_verified THEN requested_by_user_id END \
                    AS requested_by_user_id, \
                status, reviewed_by, reason, created_at, reviewed_at \
         FROM change_requests WHERE id = $1 AND environment_id = $2::uuid FOR UPDATE",
    )
    .bind(id)
    .bind(env_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| {
        error!(error = %e, "DB error locking change request");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)
}

/// Whether `reviewer` may approve a request made by the account
/// `requested_by_user_id` (snapshot address `requested_by`).
///
/// The user id decides: nobody approves their own request, and a request
/// whose requester is not known for certain (`None`: written before 0.3.0 or
/// by an older binary, whose id was at best inferred from an address; see
/// migrations 031 and 032) cannot be approved at all, because its requester
/// cannot be told apart from the reviewer. It can still be rejected, or
/// cancelled by an admin, and proposed again.
///
/// The address can only add a refusal, never grant: a reviewer whose current
/// address equals the request's snapshot is refused even under another id.
/// Before 0.3.0 a role change meant deleting and re-creating the account, so
/// a new id with the same address may be the same person.
fn may_review(requested_by_user_id: Option<i64>, requested_by: &str, reviewer: Actor<'_>) -> bool {
    requested_by_user_id.is_some_and(|id| id != reviewer.user_id) && requested_by != reviewer.email
}

/// Who may approve or reject: holders of [`Permission::ChangeApprove`],
/// and in a protected environment also [`Permission::FlagWriteProtected`]
/// (approving applies the change). A `propose` token never reaches these
/// routes (`require_project_write`). A service account never reviews (M5):
/// refused here, whatever its role (its permissions never include
/// `change.approve` either, `authz::SERVICE_CEILING`).
async fn review_access(
    db: &sqlx::PgPool,
    jar: &AuthContext,
    env_id: &str,
) -> Result<EnvAccess, StatusCode> {
    crate::auth::refuse_service(jar)?;
    let access = authz::env_access(db, jar, env_id, Permission::ChangeApprove).await?;
    require_review(&access, access.protected)?;
    Ok(access)
}

/// [`require_review`] with the reviewer's permissions read inside `tx`
/// (locking the account, membership and role rows).
async fn require_review_locked(
    tx: &mut sqlx::PgTransaction<'_>,
    user_id: i64,
    env_id: &str,
    protected: bool,
) -> Result<(), StatusCode> {
    let permissions = authz::env_permissions_locked(tx, user_id, env_id)
        .await
        .map_err(|e| {
            error!(error = %e, "Permission re-check failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    require_review(
        &EnvAccess {
            permissions,
            protected,
        },
        protected,
    )
}

fn require_review(access: &EnvAccess, protected: bool) -> Result<(), StatusCode> {
    access.require(Permission::ChangeApprove)?;
    if protected {
        access.require(Permission::FlagWriteProtected)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// GET /api/environments/:env_id/change-requests?status=pending
pub async fn list_change_requests(
    State(state): State<AppState>,
    jar: AuthContext,
    Path(env_id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<ChangeRequestInfo>>, StatusCode> {
    super::flags::check_env_access(&state.db, &jar, &env_id).await?;

    let rows = sqlx::query(
        "SELECT id, environment_id::text, flag_key, action, patch, requested_by, status, \
                reviewed_by, reason, created_at, reviewed_at \
         FROM change_requests \
         WHERE environment_id = $1::uuid AND ($2::text IS NULL OR status = $2) \
         ORDER BY created_at DESC",
    )
    .bind(&env_id)
    .bind(&q.status)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list change requests");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    Ok(Json(rows.iter().map(row_to_info).collect()))
}

/// POST /api/environments/:env_id/change-requests/:id/approve
///
/// Applies the stored patch (or, for a `create` request, inserts the flag)
/// and marks the request approved. Blocked if the caller is the original
/// requester — someone else must review it, the same way a PR author can't
/// approve their own PR. Approving a creation whose key exists by now is
/// `409` and leaves the request pending (reject or cancel it).
///
/// A refused approval (for example by the requester, or of a stopped
/// requester's change) is itself audited (M8, outcome `denied`).
pub async fn approve_change_request_route(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path((env_id, id)): Path<(String, i64)>,
) -> Result<Json<super::flags::FlagWithMetadata>, StatusCode> {
    let result = approve_change_request(
        State(state.clone()),
        jar.clone(),
        client.clone(),
        Path((env_id.clone(), id)),
    )
    .await;
    // Recorded at workspace level (M8 review L2): the caller may have no
    // access to the environment in the path, and a refusal must not let
    // anyone write into another project's audit log.
    audit::audit_if_refused_status(
        &state.db,
        audit::Action::ChangeRequestApprove,
        (&jar, &client),
        ("change_request", id.to_string()),
        audit::Place::default(),
        &result,
    )
    .await;
    result
}

/// The approval behind [`approve_change_request_route`].
pub(crate) async fn approve_change_request(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path((env_id, id)): Path<(String, i64)>,
) -> Result<Json<super::flags::FlagWithMetadata>, StatusCode> {
    let access = review_access(&state.db, &jar, &env_id).await?;
    let claims = get_session_claims(&jar).ok_or(StatusCode::UNAUTHORIZED)?;
    let reviewer = claims.actor();

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    // Protection is checked again under the environment lock (taken before
    // the request's, the order every approval uses).
    let env = super::flags::lock_environment_state(&mut tx, &env_id).await?;
    require_review(&access, env.protected)?;
    // And the reviewer's permissions, read again under lock: a concurrent
    // demotion waits for this approval or is seen here.
    require_review_locked(&mut tx, claims.user_id, &env_id, env.protected).await?;
    let row = lock_pending(&mut tx, &env_id, id).await?;
    let status: String = row.get("status");
    if status != "pending" {
        let _ = tx.rollback().await;
        return Err(StatusCode::CONFLICT);
    }

    let requested_by: String = row.get("requested_by");
    let requested_by_user_id: Option<i64> = row.get("requested_by_user_id");
    if !may_review(requested_by_user_id, &requested_by, reviewer) {
        warn!(
            change_request_id = id,
            requester_known = requested_by_user_id.is_some(),
            "Rejected approval: the reviewer is, or may be, the requester"
        );
        let _ = tx.rollback().await;
        return Err(StatusCode::FORBIDDEN);
    }
    if requester_is_stopped(&mut tx, requested_by_user_id).await? {
        warn!(
            change_request_id = id,
            "Rejected approval: the requester is disabled or deleted; request withdrawn"
        );
        // Closed here, not left pending (M8 review M1): the disable that
        // stopped the requester skips rows an approval holds, so it may have
        // skipped this one, and nothing else would withdraw it.
        sqlx::query(
            "UPDATE change_requests SET status = 'rejected', reviewed_by = 'system', \
                    reviewed_at = NOW(), reason = 'Withdrawn: the requester is disabled or deleted.' \
             WHERE id = $1 AND status = 'pending'",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to withdraw a stopped requester's change request");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        audit_request(
            &mut tx,
            &audit::Actor::system("approval"),
            &ClientInfo {
                ip: None,
                user_agent: None,
            },
            audit::Action::ChangeRequestReject,
            (id, &env_id),
            json!({ "reason": "requester_stopped", "requested_by_user_id": requested_by_user_id }),
        )
        .await?;
        tx.commit().await.map_err(|e| {
            error!(error = %e, "Failed to commit the withdrawal");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        return Err(StatusCode::CONFLICT);
    }

    let flag_key: String = row.get("flag_key");
    let action: String = row.get("action");
    let patch: serde_json::Value = row.get("patch");
    let applied = match action.as_str() {
        "create" => Applied::Create(
            super::flags::create_from_request_in_tx(&mut tx, &env_id, &flag_key, patch).await?,
        ),
        "update" => Applied::Update(
            super::flags::apply_patch_in_tx(&mut tx, &env, &env_id, &flag_key, patch).await?,
        ),
        other => {
            error!(
                change_request_id = id,
                action = other,
                "Unknown change request action"
            );
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    sqlx::query(
        "UPDATE change_requests SET status = 'approved', reviewed_by = $1, reviewed_by_user_id = $2, \
             reviewed_at = NOW() \
         WHERE id = $3",
    )
    .bind(reviewer.email)
    .bind(reviewer.user_id)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to mark change request approved");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    // Both audit records in this transaction: the approval, and the flag
    // change it applied (actor = the reviewer, who made it take effect).
    let reviewer_actor = audit::Actor::from_request(&jar);
    let context = json!({ "change_request_id": id, "requested_by": requested_by });
    match &applied {
        Applied::Update(a) => {
            super::flags::audit_patch(
                &mut tx,
                &reviewer_actor,
                &client,
                &env_id,
                &flag_key,
                a,
                Some(&context),
            )
            .await?;
        }
        Applied::Create(c) => {
            super::flags::audit_flag(
                &mut tx,
                &reviewer_actor,
                &client,
                audit::FlagChange {
                    environment_id: &env_id,
                    flag_key: &flag_key,
                    action: audit::FlagAction::Create,
                    before: None,
                    after: Some(&c.data),
                    metadata: Some(&context),
                },
            )
            .await?;
        }
    }
    audit_request(
        &mut tx,
        &reviewer_actor,
        &client,
        audit::Action::ChangeRequestApprove,
        (id, &env_id),
        json!({ "flag_key": flag_key, "kind": action, "requested_by": requested_by }),
    )
    .await?;

    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit change-request approval");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let applied = match applied {
        Applied::Update(applied) => {
            super::flags::emit_patch(&state, &env_id, &flag_key, applied, Some(reviewer), None)
                .await
        }
        Applied::Create(created) => {
            // The audit entry names the reviewer as actor (they made it take
            // effect) and keeps who asked for it.
            let metadata = serde_json::json!({
                "change_request_id": id,
                "requested_by": requested_by,
            });
            super::flags::emit_create(&state, &env_id, created, Some(reviewer), Some(&metadata))
                .await
        }
    };

    // Note the flag event above (`flag.updated` or `flag.created`) was already
    // emitted; this second event records *who reviewed it*.
    crate::notify::notify(
        state.clone(),
        env_id.clone(),
        crate::integrations::change_request_payload(
            "change_request.approved",
            &env_id,
            &flag_key,
            id,
            Some(reviewer.email),
            None,
        ),
    );

    info!(change_request_id = id, env_id = %env_id, flag_key = %flag_key, "Change request approved and applied");
    Ok(Json(applied))
}

/// The write an approval made, held until its transaction commits.
enum Applied {
    Update(super::flags::AppliedPatch),
    Create(super::flags::CreatedFlag),
}

/// POST /api/environments/:env_id/change-requests/:id/reject
pub async fn reject_change_request(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path((env_id, id)): Path<(String, i64)>,
    Json(req): Json<RejectRequest>,
) -> Result<StatusCode, StatusCode> {
    review_access(&state.db, &jar, &env_id).await?;
    let claims = get_session_claims(&jar).ok_or(StatusCode::UNAUTHORIZED)?;
    let reviewer = claims.actor();
    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let env = super::flags::lock_environment_state(&mut tx, &env_id).await?;
    require_review_locked(&mut tx, claims.user_id, &env_id, env.protected).await?;

    // RETURNING the flag key so the rejection notification can name the flag —
    // "change request rejected" alone isn't actionable in a chat channel.
    let row = sqlx::query(
        "UPDATE change_requests SET status = 'rejected', reviewed_by = $1, reviewed_by_user_id = $2, \
             reviewed_at = NOW(), reason = $3 \
         WHERE id = $4 AND environment_id = $5::uuid AND status = 'pending' \
         RETURNING flag_key, action, requested_by",
    )
    .bind(reviewer.email)
    .bind(reviewer.user_id)
    .bind(&req.reason)
    .bind(id)
    .bind(&env_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to reject change request");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let Some(row) = row else {
        return Err(StatusCode::NOT_FOUND);
    };
    let flag_key: String = row.get("flag_key");
    audit_request(
        &mut tx,
        &audit::Actor::from_request(&jar),
        &client,
        audit::Action::ChangeRequestReject,
        (id, &env_id),
        json!({
            "flag_key": flag_key,
            "kind": row.get::<String, _>("action"),
            "requested_by": row.get::<String, _>("requested_by"),
            "reason": req.reason,
        }),
    )
    .await?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit rejection");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    crate::notify::notify(
        state.clone(),
        env_id.clone(),
        crate::integrations::change_request_payload(
            "change_request.rejected",
            &env_id,
            &flag_key,
            id,
            Some(reviewer.email),
            req.reason.as_deref(),
        ),
    );

    info!(change_request_id = id, env_id = %env_id, "Change request rejected");
    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/environments/:env_id/change-requests/:id — withdraw your own
/// pending request. Admins may cancel anyone's (incident-response override,
/// mirroring how workspace admins bypass project membership elsewhere) — but
/// not through a `propose` token, which only ever withdraws its owner's own.
///
/// "Your own" is decided by user id, and only a verified one
/// (`requester_id_verified`, migration 032). A request whose requester is not
/// known for certain belongs to nobody: only an admin can cancel it (or anyone
/// with review rights reject it).
pub async fn cancel_change_request(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path((env_id, id)): Path<(String, i64)>,
) -> Result<StatusCode, StatusCode> {
    // Withdrawing is for people who can change flags here (as before 0.3.0,
    // when the route needed an editor): any flag write permission, so a
    // request filed before the environment became protected can still be
    // withdrawn.
    let access = authz::env_access(&state.db, &jar, &env_id, Permission::ProjectRead).await?;
    if !access.has(Permission::FlagWrite) && !access.has(Permission::FlagWriteProtected) {
        return Err(StatusCode::FORBIDDEN);
    }
    let claims = get_session_claims(&jar);
    let is_admin = claims
        .as_ref()
        .is_some_and(crate::authz::is_workspace_admin)
        && !crate::auth::is_propose_token(&jar);
    let Some(caller_id) = claims.map(|c| c.user_id) else {
        return Err(StatusCode::FORBIDDEN);
    };
    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    // Admins can cancel any pending request; others only their own.
    let row = sqlx::query(
        "DELETE FROM change_requests \
         WHERE id = $1 AND environment_id = $2::uuid AND status = 'pending' \
           AND ($3 OR (requester_id_verified AND requested_by_user_id = $4)) \
         RETURNING flag_key, action, requested_by",
    )
    .bind(id)
    .bind(&env_id)
    .bind(is_admin)
    .bind(caller_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to cancel change request");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    audit_request(
        &mut tx,
        &audit::Actor::from_request(&jar),
        &client,
        audit::Action::ChangeRequestCancel,
        (id, &env_id),
        json!({
            "flag_key": row.get::<String, _>("flag_key"),
            "kind": row.get::<String, _>("action"),
            "requested_by": row.get::<String, _>("requested_by"),
        }),
    )
    .await?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit the cancellation");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    info!(change_request_id = id, env_id = %env_id, "Change request cancelled");
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// Read-only — any authenticated user with environment access.
pub fn read_router() -> Router<AppState> {
    Router::new().route(
        "/environments/{env_id}/change-requests",
        get(list_change_requests),
    )
}

/// Editor/admin-gated — same tier as flag writes, since approving/rejecting/
/// cancelling a change request is itself a flag-adjacent write action.
pub fn write_router() -> Router<AppState> {
    Router::new()
        .route(
            "/environments/{env_id}/change-requests/{id}/approve",
            post(approve_change_request_route),
        )
        .route(
            "/environments/{env_id}/change-requests/{id}/reject",
            post(reject_change_request),
        )
        .route(
            "/environments/{env_id}/change-requests/{id}",
            delete(cancel_change_request),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor(user_id: i64, email: &str) -> Actor<'_> {
        Actor { user_id, email }
    }

    #[test]
    fn approval_is_decided_by_id_and_fails_closed() {
        // Someone else: allowed.
        assert!(may_review(Some(1), "a@x.test", actor(2, "b@x.test")));
        // The requester, under any address: refused.
        assert!(!may_review(Some(1), "a@x.test", actor(1, "a@x.test")));
        assert!(!may_review(Some(1), "a@x.test", actor(1, "renamed@x.test")));
        // A different account holding the snapshot address: refused (may be
        // the same person, re-created).
        assert!(!may_review(Some(1), "a@x.test", actor(2, "a@x.test")));
        // Requester unknown: nobody may approve.
        assert!(!may_review(None, "a@x.test", actor(2, "b@x.test")));
        assert!(!may_review(None, "a@x.test", actor(1, "a@x.test")));
    }
}
