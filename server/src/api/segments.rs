use crate::audit_events::{self as audit, Action};
use crate::auth::AuthContext;
use crate::sessions::ClientInfo;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use checkgate_core::evaluator::{Flag, TargetingRule};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::HashMap;
use tracing::{error, info, warn};

use super::flags::check_env_access;
use crate::authz::{self, EnvAccess, Permission};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    pub id: String,
    pub environment_id: String,
    pub name: String,
    pub key: String,
    pub description: Option<String>,
    pub rules: Vec<TargetingRule>,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
struct CreateSegmentBody {
    name: String,
    key: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    rules: Vec<TargetingRule>,
}

#[derive(Debug, Deserialize)]
struct PatchSegmentBody {
    name: Option<String>,
    /// `None`: left out, keep the stored value. `Some(None)`: `null`, clear it.
    #[serde(default, deserialize_with = "present_or_null")]
    description: Option<Option<String>>,
    rules: Option<Vec<TargetingRule>>,
}

/// Deserializes a field that was present in the body (possibly as `null`), so
/// a PATCH can tell "clear this" (`null`) apart from "leave it" (omitted, via
/// `#[serde(default)]`).
fn present_or_null<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

// ---------------------------------------------------------------------------
// Segment key validation — same constraints as flag keys
// ---------------------------------------------------------------------------

fn is_valid_segment_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 100
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

// ---------------------------------------------------------------------------
// Segment expansion helpers — used by flags.rs and main.rs
// ---------------------------------------------------------------------------

/// Load all segments for an environment into a HashMap keyed by segment key.
pub(crate) async fn load_env_segments(
    env_id: &str,
    db: impl sqlx::PgExecutor<'_>,
) -> Result<HashMap<String, Vec<TargetingRule>>, sqlx::Error> {
    let rows =
        sqlx::query("SELECT key, rules FROM segments WHERE environment_id = $1::uuid ORDER BY key")
            .bind(env_id)
            .fetch_all(db)
            .await?;

    let mut map = HashMap::new();
    for row in rows {
        let key: String = row.get("key");
        // Decoded straight into the rules, without a `Value` tree in between.
        if let Ok(sqlx::types::Json(rules)) =
            row.try_get::<sqlx::types::Json<Vec<TargetingRule>>, _>("rules")
        {
            map.insert(key, rules);
        }
    }
    Ok(map)
}

/// Where one rule of an expanded flag came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RuleOrigin {
    /// Index of the rule in the flag as stored (as the dashboard shows it).
    pub source_index: usize,
    /// The segment the stored rule references, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment_key: Option<String>,
    /// Index of the rule within that segment's rules.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment_rule_index: Option<usize>,
}

/// Expand any `segment_key` references in a flag's rules to their concrete rules.
/// Uses the preloaded `segment_map` — no DB calls. Unexpanded segment keys that are
/// not found in the map are silently dropped (safe: flag falls through to default).
pub(crate) fn expand_flag_with_segments(
    flag: Flag,
    segment_map: &HashMap<String, Vec<TargetingRule>>,
) -> Flag {
    expand_flag(flag, segment_map, &mut |_| {})
}

/// [`expand_flag_with_segments`], also returning the origin of every rule of
/// the expanded flag (same order), so an evaluation's matched rule can be
/// traced to the stored rule and segment. Same expansion code.
pub(crate) fn expand_flag_with_origins(
    flag: Flag,
    segment_map: &HashMap<String, Vec<TargetingRule>>,
) -> (Flag, Vec<RuleOrigin>) {
    let mut origins = Vec::new();
    let flag = expand_flag(flag, segment_map, &mut |origin| origins.push(origin));
    (flag, origins)
}

/// The expansion, reporting each produced rule's origin to `record` (a no-op
/// closure on the SDK snapshot path, which compiles away).
fn expand_flag(
    flag: Flag,
    segment_map: &HashMap<String, Vec<TargetingRule>>,
    record: &mut impl FnMut(RuleOrigin),
) -> Flag {
    if !flag.rules.iter().any(|r| r.segment_key.is_some()) {
        for source_index in 0..flag.rules.len() {
            record(RuleOrigin {
                source_index,
                segment_key: None,
                segment_rule_index: None,
            });
        }
        return flag;
    }

    let mut expanded_rules = Vec::new();
    for (source_index, rule) in flag.rules.into_iter().enumerate() {
        if let Some(ref seg_key) = rule.segment_key {
            if let Some(seg_rules) = segment_map.get(seg_key) {
                // Propagate the segment rule's variant to segment rules that don't
                // specify their own variant.
                for (segment_rule_index, sr) in seg_rules.iter().enumerate() {
                    record(RuleOrigin {
                        source_index,
                        segment_key: Some(seg_key.clone()),
                        segment_rule_index: Some(segment_rule_index),
                    });
                    expanded_rules.push(if sr.variant.is_none() && rule.variant.is_some() {
                        TargetingRule {
                            variant: rule.variant.clone(),
                            ..sr.clone()
                        }
                    } else {
                        sr.clone()
                    });
                }
            }
            // segment_key not found → drop the rule
        } else {
            record(RuleOrigin {
                source_index,
                segment_key: None,
                segment_rule_index: None,
            });
            expanded_rules.push(rule);
        }
    }

    Flag {
        rules: expanded_rules,
        ..flag
    }
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

pub fn read_router() -> Router<AppState> {
    Router::new()
        .route("/environments/{env_id}/segments", get(list_segments))
        .route("/environments/{env_id}/segments/{key}", get(get_segment))
}

pub fn write_router() -> Router<AppState> {
    Router::new()
        .route("/environments/{env_id}/segments", post(create_segment))
        .route(
            "/environments/{env_id}/segments/{key}",
            axum::routing::patch(patch_segment).delete(delete_segment),
        )
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn list_segments(
    State(state): State<AppState>,
    jar: AuthContext,
    Path(env_id): Path<String>,
) -> Result<Json<Vec<Segment>>, StatusCode> {
    check_env_access(&state.db, &jar, &env_id).await?;

    let rows = sqlx::query(
        "SELECT id::text, environment_id::text, name, key, description, rules, created_at::text \
         FROM segments WHERE environment_id = $1::uuid ORDER BY name ASC",
    )
    .bind(&env_id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to list segments");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let segments = rows
        .iter()
        .filter_map(|r| {
            let rules_val: Value = r.try_get("rules").ok()?;
            let rules = serde_json::from_value(rules_val).ok()?;
            Some(Segment {
                id: r.get("id"),
                environment_id: r.get("environment_id"),
                name: r.get("name"),
                key: r.get("key"),
                description: r.get("description"),
                rules,
                created_at: r.get("created_at"),
            })
        })
        .collect();

    Ok(Json(segments))
}

async fn get_segment(
    State(state): State<AppState>,
    jar: AuthContext,
    Path((env_id, key)): Path<(String, String)>,
) -> Result<Json<Segment>, StatusCode> {
    check_env_access(&state.db, &jar, &env_id).await?;

    let row = sqlx::query(
        "SELECT id::text, environment_id::text, name, key, description, rules, created_at::text \
         FROM segments WHERE environment_id = $1::uuid AND key = $2",
    )
    .bind(&env_id)
    .bind(&key)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "DB error fetching segment");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;

    let rules_val: Value = row
        .try_get("rules")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rules = serde_json::from_value(rules_val).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(Segment {
        id: row.get("id"),
        environment_id: row.get("environment_id"),
        name: row.get("name"),
        key: row.get("key"),
        description: row.get("description"),
        rules,
        created_at: row.get("created_at"),
    }))
}

/// Segment writes need [`Permission::SegmentWrite`], and in a protected
/// environment also [`Permission::FlagWriteProtected`]: a segment change
/// re-targets the flags that use it, so it is a flag change there. Checked
/// again under the environment lock.
async fn segment_write_access(
    db: &sqlx::PgPool,
    jar: &AuthContext,
    env_id: &str,
) -> Result<EnvAccess, StatusCode> {
    let access = authz::env_access(db, jar, env_id, Permission::SegmentWrite).await?;
    access.require_protected_write(access.protected)?;
    Ok(access)
}

/// [`segment_write_access`] again inside the write's transaction, after the
/// environment lock ([`authz::require_locked`]).
async fn recheck_segment_write(
    tx: &mut sqlx::PgTransaction<'_>,
    jar: &AuthContext,
    env_id: &str,
    protected: bool,
) -> Result<(), StatusCode> {
    if protected {
        authz::require_locked(
            tx,
            jar,
            env_id,
            &[Permission::SegmentWrite, Permission::FlagWriteProtected],
        )
        .await
    } else {
        authz::require_locked(tx, jar, env_id, &[Permission::SegmentWrite]).await
    }
}

async fn create_segment(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path(env_id): Path<String>,
    Json(body): Json<CreateSegmentBody>,
) -> Result<Json<Segment>, StatusCode> {
    segment_write_access(&state.db, &jar, &env_id).await?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let env = super::flags::lock_environment_for_segment_write(&mut tx, &env_id).await?;
    recheck_segment_write(&mut tx, &jar, &env_id, env.protected).await?;
    if env.require_approval {
        return Err(StatusCode::CONFLICT);
    }

    if !is_valid_segment_key(&body.key) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if let Err(reason) = crate::limits::check_segment_rules(&body.rules) {
        warn!(%reason, "Rejected create_segment: configuration exceeds limits");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let rules_val = serde_json::to_value(&body.rules).map_err(|e| {
        error!(error = %e, "Failed to serialize segment rules");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let row = sqlx::query(
        "INSERT INTO segments (environment_id, name, key, description, rules) \
         VALUES ($1::uuid, $2, $3, $4, $5) \
         RETURNING id::text, environment_id::text, name, key, description, rules, created_at::text",
    )
    .bind(&env_id)
    .bind(&body.name)
    .bind(&body.key)
    .bind(&body.description)
    .bind(&rules_val)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to insert segment");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let rebroadcast = rerevision_referencing_flags(&mut tx, &env_id, &body.key).await?;
    audit_segment(
        &mut tx,
        (&jar, &client),
        Action::SegmentCreate,
        (&env_id, &body.key),
        serde_json::json!({
            "after": { "name": body.name, "description": body.description, "rules": rules_val },
            "flags_rerevisioned": rebroadcast.len(),
        }),
    )
    .await?;

    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    publish_rebroadcast(&state, rebroadcast).await;

    let rules_val: Value = row
        .try_get("rules")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rules = serde_json::from_value(rules_val).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let seg = Segment {
        id: row.get("id"),
        environment_id: row.get("environment_id"),
        name: row.get("name"),
        key: row.get("key"),
        description: row.get("description"),
        rules,
        created_at: row.get("created_at"),
    };

    info!(env_id = %env_id, key = %seg.key, "Segment created");
    Ok(Json(seg))
}

async fn patch_segment(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path((env_id, key)): Path<(String, String)>,
    Json(body): Json<PatchSegmentBody>,
) -> Result<Json<Segment>, StatusCode> {
    segment_write_access(&state.db, &jar, &env_id).await?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let env = super::flags::lock_environment_for_segment_write(&mut tx, &env_id).await?;
    recheck_segment_write(&mut tx, &jar, &env_id, env.protected).await?;
    if env.require_approval {
        return Err(StatusCode::CONFLICT);
    }

    if let Some(rules) = &body.rules
        && let Err(reason) = crate::limits::check_segment_rules(rules)
    {
        warn!(%reason, "Rejected patch_segment: configuration exceeds limits");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let rules_val = body
        .rules
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| {
            error!(error = %e, "Failed to serialize rules");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    let before: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('name', name, 'description', description, 'rules', rules) \
         FROM segments WHERE environment_id = $1::uuid AND key = $2 FOR UPDATE",
    )
    .bind(&env_id)
    .bind(&key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to read segment");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let row = sqlx::query(
        "UPDATE segments SET \
         name        = COALESCE($1, name), \
         description = CASE WHEN $6 THEN $2 ELSE description END, \
         rules       = COALESCE($3, rules) \
         WHERE environment_id = $4::uuid AND key = $5 \
         RETURNING id::text, environment_id::text, name, key, description, rules, created_at::text",
    )
    .bind(&body.name)
    .bind(body.description.clone().flatten())
    .bind(&rules_val)
    .bind(&env_id)
    .bind(&key)
    .bind(body.description.is_some())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to update segment");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    let rebroadcast = rerevision_referencing_flags(&mut tx, &env_id, &key).await?;
    let rules_after: Value = row
        .try_get("rules")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    audit_segment(
        &mut tx,
        (&jar, &client),
        Action::SegmentUpdate,
        (&env_id, &key),
        serde_json::json!({
            "before": before,
            "after": {
                "name": row.get::<String, _>("name"),
                "description": row.get::<Option<String>, _>("description"),
                "rules": rules_after,
            },
            "flags_rerevisioned": rebroadcast.len(),
        }),
    )
    .await?;

    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let rules_val: Value = row
        .try_get("rules")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rules: Vec<TargetingRule> =
        serde_json::from_value(rules_val).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let seg = Segment {
        id: row.get("id"),
        environment_id: row.get("environment_id"),
        name: row.get("name"),
        key: row.get("key"),
        description: row.get("description"),
        rules,
        created_at: row.get("created_at"),
    };

    info!(env_id = %env_id, key = %key, "Segment updated — re-broadcasting referencing flags");
    publish_rebroadcast(&state, rebroadcast).await;

    Ok(Json(seg))
}

async fn delete_segment(
    State(state): State<AppState>,
    jar: AuthContext,
    client: ClientInfo,
    Path((env_id, key)): Path<(String, String)>,
) -> Result<StatusCode, StatusCode> {
    segment_write_access(&state.db, &jar, &env_id).await?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let env = super::flags::lock_environment_for_segment_write(&mut tx, &env_id).await?;
    recheck_segment_write(&mut tx, &jar, &env_id, env.protected).await?;
    if env.require_approval {
        return Err(StatusCode::CONFLICT);
    }

    let before: Value = sqlx::query_scalar(
        "DELETE FROM segments WHERE environment_id = $1::uuid AND key = $2 \
         RETURNING jsonb_build_object('name', name, 'description', description, 'rules', rules)",
    )
    .bind(&env_id)
    .bind(&key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to delete segment");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or(StatusCode::NOT_FOUND)?;
    let rebroadcast = rerevision_referencing_flags(&mut tx, &env_id, &key).await?;
    audit_segment(
        &mut tx,
        (&jar, &client),
        Action::SegmentDelete,
        (&env_id, &key),
        serde_json::json!({ "before": before, "flags_rerevisioned": rebroadcast.len() }),
    )
    .await?;

    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    publish_rebroadcast(&state, rebroadcast).await;

    info!(env_id = %env_id, key = %key, "Segment deleted");
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The segment change's audit event (M6), in its transaction.
async fn audit_segment(
    tx: &mut sqlx::PgTransaction<'_>,
    (jar, client): (&AuthContext, &ClientInfo),
    action: Action,
    (env_id, key): (&str, &str),
    details: Value,
) -> Result<(), StatusCode> {
    audit::record_env_change(
        tx,
        jar,
        client,
        action,
        ("segment", key.to_string()),
        details,
        env_id,
    )
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to write the segment audit event");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

/// A flag re-expanded after a segment change, with its new revision.
struct Rebroadcast {
    env_id: String,
    flag: Flag,
    revision: i64,
}

/// Gives every flag in `env_id` that references `seg_key` a new revision and
/// re-expands it against the segments as written in `tx`. Must run inside the
/// segment write's transaction: the expanded payload changes even though the
/// flag row doesn't, so without a new revision SDKs could not tell an old
/// expansion from the new one, and the row locks order concurrent edits.
async fn rerevision_referencing_flags(
    tx: &mut sqlx::PgTransaction<'_>,
    env_id: &str,
    seg_key: &str,
) -> Result<Vec<Rebroadcast>, StatusCode> {
    let segment_ref = json!([{"segment_key": seg_key}]);
    // The flags_bump_revision trigger assigns the new revision.
    let rows = sqlx::query(
        "UPDATE flags SET revision = revision \
         WHERE environment_id = $1::uuid AND data->'rules' @> $2::jsonb \
         RETURNING data, revision",
    )
    .bind(env_id)
    .bind(&segment_ref)
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to re-revision flags referencing segment");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let segment_map = load_env_segments(env_id, &mut **tx).await.map_err(|e| {
        error!(error = %e, "Failed to load segment map for rebroadcast");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Ok(data) = row.try_get::<Value, _>("data") else {
            continue;
        };
        let Ok(flag) = serde_json::from_value::<Flag>(data) else {
            continue;
        };
        out.push(Rebroadcast {
            env_id: env_id.to_string(),
            flag: expand_flag_with_segments(flag, &segment_map),
            revision: row.get("revision"),
        });
    }
    Ok(out)
}

/// Publishes flags re-expanded by `rerevision_referencing_flags`, once the
/// segment change has committed.
async fn publish_rebroadcast(state: &AppState, flags: Vec<Rebroadcast>) {
    for item in flags {
        let msg = super::flags::upsert_message(&item.env_id, &item.flag, item.revision);
        super::flags::publish_update(state, &msg, "segment_rebroadcast").await;
    }
}
