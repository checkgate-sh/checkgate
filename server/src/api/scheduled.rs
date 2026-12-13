use crate::audit_events::{self as audit, Action};
use crate::auth::{AuthContext, get_session_claims};
use crate::sessions::ClientInfo;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use tracing::{error, info};

use super::flags::check_env_access;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ScheduledChange {
    pub id: String,
    pub environment_id: String,
    pub flag_key: String,
    pub scheduled_at: String,
    pub patch: Value,
    pub executed_at: Option<String>,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: String,
}

#[derive(Deserialize)]
struct CreateBody {
    /// RFC-3339 / ISO-8601 timestamp at which the patch should be applied.
    scheduled_at: String,
    /// JSON merge-patch to apply to the flag at `scheduled_at`.
    patch: Value,
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

pub fn read_router() -> Router<AppState> {
    Router::new()
        .route(
            "/environments/{env_id}/scheduled-changes",
            get(list_scheduled),
        )
        .route(
            "/environments/{env_id}/flags/{key}/scheduled-changes",
            get(list_scheduled_for_flag),
        )
}

pub fn write_router() -> Router<AppState> {
    Router::new()
        .route(
            "/environments/{env_id}/flags/{key}/scheduled-changes",
            post(create_scheduled),
        )
        .route(
            "/environments/{env_id}/scheduled-changes/{id}",
            delete(delete_scheduled),
        )
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn list_scheduled(
    State(state): State<AppState>,
    jar: AuthContext,
    Path(env_id): Path<String>,
) -> Result<Json<Vec<ScheduledChange>>, StatusCode> {
    check_env_access(&state.db, &jar, &env_id).await?;

    let rows = sqlx::query(
        "SELECT id::text, environment_id::text, flag_key, \
         scheduled_at::text, patch, executed_at::text, created_at::text, attempts, last_error \
         FROM scheduled_changes WHERE environment_id = $1::uuid \
         ORDER BY scheduled_at ASC",
    )
    .bind(&env_id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list scheduled changes");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    Ok(Json(rows_to_changes(&rows)))
}

async fn list_scheduled_for_flag(
    State(state): State<AppState>,
    jar: AuthContext,
    Path((env_id, key)): Path<(String, String)>,
) -> Result<Json<Vec<ScheduledChange>>, StatusCode> {
    check_env_access(&state.db, &jar, &env_id).await?;

    let rows = sqlx::query(
        "SELECT id::text, environment_id::text, flag_key, \
         scheduled_at::text, patch, executed_at::text, created_at::text, attempts, last_error \
         FROM scheduled_changes \
         WHERE environment_id = $1::uuid AND flag_key = $2 \
         ORDER BY scheduled_at ASC",
    )
    .bind(&env_id)
    .bind(&key)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list scheduled changes for flag");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    Ok(Json(rows_to_changes(&rows)))
}

async fn create_scheduled(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path((env_id, key)): Path<(String, String)>,
    Json(body): Json<CreateBody>,
) -> Result<Json<ScheduledChange>, StatusCode> {
    super::flags::flag_write_access(&state.db, &jar, &env_id).await?;

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let env = super::flags::lock_environment_state(&mut tx, &env_id).await?;
    crate::authz::require_locked(
        &mut tx,
        &jar,
        &env_id,
        &[crate::authz::flag_write_permission(env.protected)],
    )
    .await?;
    if env.require_approval {
        return Err(StatusCode::CONFLICT);
    }
    super::flags::merge_and_validate(&mut *tx, &env_id, &key, body.patch.clone()).await?;
    let scheduled_at = time::OffsetDateTime::parse(
        &body.scheduled_at,
        &time::format_description::well_known::Rfc3339,
    )
    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    if scheduled_at.unix_timestamp()
        < time::OffsetDateTime::now_utc()
            .unix_timestamp()
            .saturating_sub(30)
    {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let row = sqlx::query(
        "INSERT INTO scheduled_changes (environment_id, flag_key, scheduled_at, patch, \
                                        created_by_user_id) \
         VALUES ($1::uuid, $2, $3, $4, $5) \
         RETURNING id::text, environment_id::text, flag_key, \
                   scheduled_at::text, patch, executed_at::text, created_at::text, attempts, last_error",
    )
    .bind(&env_id)
    .bind(&key)
    .bind(scheduled_at)
    .bind(&body.patch)
    .bind(get_session_claims(&jar).map(|c| c.user_id))
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to create scheduled change");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let change = row_to_change(&row);
    audit_schedule(
        &mut tx,
        (&jar, &client),
        Action::ScheduleCreate,
        (&env_id, &change.id),
        serde_json::json!({
            "flag_key": key,
            "scheduled_at": change.scheduled_at,
            "patch": body.patch,
        }),
    )
    .await?;
    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let actor_user_id = get_session_claims(&jar).map(|c| c.user_id);
    info!(
        env_id = %env_id,
        flag_key = %key,
        actor_user_id = ?actor_user_id,
        scheduled_at = %body.scheduled_at,
        "Scheduled change created"
    );

    Ok(Json(change))
}

async fn delete_scheduled(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path((env_id, id)): Path<(String, String)>,
) -> Result<StatusCode, StatusCode> {
    super::flags::flag_write_access(&state.db, &jar, &env_id).await?;
    if !crate::authz::is_uuid(&id) {
        return Err(StatusCode::NOT_FOUND);
    }

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    // Re-checked under the environment lock (M8, review C-A3), as creating a
    // scheduled change is.
    let env = super::flags::lock_environment_state(&mut tx, &env_id).await?;
    crate::authz::require_locked(
        &mut tx,
        &jar,
        &env_id,
        &[crate::authz::flag_write_permission(env.protected)],
    )
    .await?;
    // Either not found or already executed: 404.
    let row = sqlx::query(
        "DELETE FROM scheduled_changes \
         WHERE id = $1::uuid AND environment_id = $2::uuid AND executed_at IS NULL \
         RETURNING flag_key, scheduled_at::text, patch, created_by_user_id",
    )
    .bind(&id)
    .bind(&env_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to delete scheduled change");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    audit_schedule(
        &mut tx,
        (&jar, &client),
        Action::ScheduleDelete,
        (&env_id, &id),
        serde_json::json!({
            "flag_key": row.get::<String, _>("flag_key"),
            "scheduled_at": row.get::<String, _>("scheduled_at"),
            "patch": row.get::<Value, _>("patch"),
            "scheduled_by_user_id": row.get::<Option<i64>, _>("created_by_user_id"),
        }),
    )
    .await?;
    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    info!(env_id = %env_id, scheduled_change_id = %id, "Scheduled change deleted");
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The scheduled change's audit event (M6), in its transaction.
async fn audit_schedule(
    tx: &mut sqlx::PgTransaction<'_>,
    (jar, client): (&AuthContext, &ClientInfo),
    action: Action,
    (env_id, id): (&str, &str),
    details: Value,
) -> Result<(), StatusCode> {
    audit::record_env_change(
        tx,
        jar,
        client,
        action,
        ("scheduled_change", id.to_string()),
        details,
        env_id,
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to write the scheduled change audit event");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

fn rows_to_changes(rows: &[sqlx::postgres::PgRow]) -> Vec<ScheduledChange> {
    rows.iter().map(row_to_change).collect()
}

fn row_to_change(r: &sqlx::postgres::PgRow) -> ScheduledChange {
    ScheduledChange {
        id: r.get("id"),
        environment_id: r.get("environment_id"),
        flag_key: r.get("flag_key"),
        scheduled_at: r.get("scheduled_at"),
        patch: r.get("patch"),
        executed_at: r.get("executed_at"),
        attempts: r.get("attempts"),
        last_error: r.get("last_error"),
        created_at: r.get("created_at"),
    }
}
