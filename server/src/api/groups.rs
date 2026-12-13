//! Groups and group grants (v0.3.0 M4).
//!
//! Workspace (workspace admin; `workspace.groups.manage`):
//! - `GET    /api/groups`                              every group, with counts
//! - `POST   /api/groups`                              create `{name, description}`
//! - `GET    /api/groups/{id}`                         members, project roles, mappings;
//!   optional `member_q`, `member_limit`, `member_offset` page the members
//!   (M7; `member_count` is the number matching)
//! - `PATCH  /api/groups/{id}`                         rename, describe
//! - `DELETE /api/groups/{id}`                         delete (members and grants go with it)
//! - `POST   /api/groups/{id}/members`                 add a person `{user_id}` (manual)
//! - `DELETE /api/groups/{id}/members/{user_id}`       remove the manual membership, or
//!   `?provider=<id>` an external one until the person's next sign-in
//! - `GET    /api/users/{id}/access`                   a person's effective access
//! - `DELETE /api/users/{id}/external-groups`          remove every external membership
//!
//! Project (`project.members.manage`, the same rules as direct members):
//! - `GET    /api/projects/{id}/groups`                group roles here (`project.read`)
//! - `PUT    /api/projects/{id}/groups/{group_id}`     give or change a group's role `{role | role_id}`
//! - `DELETE /api/projects/{id}/groups/{group_id}`     take it away
//! - `GET    /api/projects/{id}/group-candidates`      groups to pick from (dashboard session)
//! - `GET    /api/projects/{id}/access`                effective access of everyone here
//!   (`X-Checkgate-Truncated: true` when it stopped at its 10,000-grant cap)
//!
//! **Rules.**
//! - A group holds project roles only. It never makes anyone a workspace
//!   admin, and no identity provider claim does either.
//! - Effective permissions = direct role OR every group role
//!   ([`crate::authz::effective_grants_sql`]); read per request, never cached.
//! - Group grants follow the direct-membership rules (`api::projects`): the
//!   grant ceiling over the role given and the role taken away, a dashboard
//!   session with a recent sign-in for roles that administer the project,
//!   and the caller's permissions re-read under lock at commit. A project
//!   admin who is in the group cannot change that group's role (no
//!   self-change; workspace admins excepted).
//! - Changing who is in a group that holds an administering role, or
//!   deleting such a group, also needs a recent sign-in (not a token).
//! - Every change is audited in its own transaction, and every person whose
//!   access may have shrunk has their open streams re-checked on every
//!   instance at once (`RECHECK_ACCESS`).

use crate::api::account::signal_recheck_many;
use crate::api::projects::{
    ApiError, ResolvedRole, RoleChoice, bare, check_ceiling, fail, internal,
    require_recent_for_admin_roles, resolve_role, role_json,
};
use crate::audit_events::{self as audit, Action};
use crate::auth::{AuthContext, SessionClaims, get_session_claims};
use crate::authz::{self, Permission, PermissionSet};
use crate::client_ip::ClientIp;
use crate::sessions::ClientInfo;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use std::collections::BTreeMap;
use tracing::{info, warn};

/// Most groups a workspace may have.
pub(crate) const MAX_GROUPS: i64 = 500;
const NAME_MAX: usize = 64;
const DESCRIPTION_MAX: usize = 500;
/// Serializes group creation (the count limit) across instances.
const GROUP_COUNT_LOCK: i64 = 0x6367_6772_6f75; // "cggrou"
/// Most rows an effective-access listing returns.
const ACCESS_ROWS_MAX: i64 = 10_000;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct GroupSummary {
    pub id: i64,
    pub name: String,
    pub description: String,
    /// People added by an administrator.
    pub manual_members: i64,
    /// People in the group through an identity provider, not expired.
    pub external_members: i64,
    pub projects: i64,
    pub mappings: i64,
    pub updated_at: String,
}

#[derive(Serialize)]
pub struct GroupMember {
    pub user_id: i64,
    pub name: String,
    pub email: String,
    pub disabled: bool,
    /// `manual` or `provider`.
    pub source: &'static str,
    pub provider_id: Option<i64>,
    pub provider: Option<String>,
    /// External memberships only: when they lapse without a new sign-in.
    pub expires_at: Option<String>,
    pub expired: bool,
    pub added_at: String,
}

#[derive(Serialize)]
pub struct GroupGrant {
    pub group_id: i64,
    pub group_name: String,
    pub project_id: String,
    pub project_name: String,
    /// The built-in key (`viewer`, `editor`, `admin`), or `custom`.
    pub role: String,
    pub role_id: i64,
    pub role_name: String,
}

#[derive(Serialize)]
pub struct GroupMapping {
    pub id: i64,
    pub provider_id: i64,
    pub provider: String,
    pub provider_name: String,
    pub claim: String,
    pub value: String,
}

#[derive(Serialize)]
pub struct GroupDetail {
    #[serde(flatten)]
    pub group: GroupSummary,
    pub members: Vec<GroupMember>,
    /// Members matching `member_q` (all of them without it); `members`
    /// holds one page of them when `member_limit` is given (M7).
    pub member_count: i64,
    pub grants: Vec<GroupGrant>,
    /// Identity provider claim values that fill the group (the summary's
    /// `mappings` is their count).
    pub mapping_rules: Vec<GroupMapping>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddGroupMember {
    pub user_id: i64,
}

#[derive(Deserialize)]
pub struct MemberSource {
    /// Remove the external membership from this provider instead of the
    /// manual one.
    #[serde(default)]
    pub provider: Option<i64>,
}

#[derive(Serialize)]
pub struct AccessGroup {
    pub group_id: i64,
    pub group_name: String,
    pub role_id: i64,
    pub role_name: String,
}

#[derive(Serialize)]
pub struct ProjectAccess {
    /// A person's id, or a service account's (`service` set; M5).
    pub user_id: i64,
    /// A service account, not a person (M5): its permissions are capped.
    pub service: bool,
    pub name: String,
    pub email: String,
    pub disabled: bool,
    /// The direct membership's role, if any.
    pub direct: Option<AccessGroupRole>,
    /// Roles through groups.
    pub groups: Vec<AccessGroup>,
    /// What the person may do here: the union of all of the above.
    pub permissions: Vec<&'static str>,
}

#[derive(Serialize)]
pub struct AccessGroupRole {
    pub role_id: i64,
    pub role_name: String,
}

#[derive(Serialize)]
pub struct UserProjectAccess {
    pub project_id: String,
    pub project_name: String,
    pub direct: Option<AccessGroupRole>,
    pub groups: Vec<AccessGroup>,
    pub permissions: Vec<&'static str>,
}

#[derive(Serialize)]
pub struct UserGroupMembership {
    pub group_id: i64,
    pub group_name: String,
    pub source: &'static str,
    pub provider_id: Option<i64>,
    pub provider: Option<String>,
    pub expires_at: Option<String>,
    pub expired: bool,
}

#[derive(Serialize)]
pub struct UserAccess {
    pub user_id: i64,
    /// `admin`: every permission in every project, whatever is listed.
    pub workspace_role: &'static str,
    pub projects: Vec<UserProjectAccess>,
    pub groups: Vec<UserGroupMembership>,
    pub truncated: bool,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn rfc3339(t: time::OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn workspace_admin(ctx: &AuthContext) -> Result<SessionClaims, ApiError> {
    let claims = get_session_claims(ctx).ok_or_else(|| bare(StatusCode::FORBIDDEN))?;
    authz::require_workspace(&claims, Permission::WorkspaceGroupsManage).map_err(bare)?;
    Ok(claims)
}

fn check_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX || name.chars().any(char::is_control) {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Give the group a name of 1 to 64 characters.",
            "invalid_name",
        ));
    }
    Ok(name.to_string())
}

fn check_description(raw: &str) -> Result<String, ApiError> {
    let d = raw.trim();
    if d.chars().count() > DESCRIPTION_MAX || d.chars().any(|c| c.is_control() && c != '\n') {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The description can be at most 500 characters.",
            "invalid_description",
        ));
    }
    Ok(d.to_string())
}

fn name_taken(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|c| c == "23505")
}

fn taken() -> ApiError {
    fail(
        StatusCode::CONFLICT,
        "A group with this name already exists.",
        "name_taken",
    )
}

const SUMMARY_COLUMNS: &str = "g.id, g.name, g.description, g.updated_at, \
     (SELECT count(*) FROM group_members m WHERE m.group_id = g.id AND m.provider_id IS NULL) AS manual_members, \
     (SELECT count(DISTINCT m.user_id) FROM group_members m WHERE m.group_id = g.id \
        AND m.provider_id IS NOT NULL AND m.expires_at > NOW()) AS external_members, \
     (SELECT count(*) FROM group_project_roles r WHERE r.group_id = g.id) AS projects, \
     (SELECT count(*) FROM idp_group_mappings x WHERE x.group_id = g.id) AS mappings";

fn summary(row: &sqlx::postgres::PgRow) -> GroupSummary {
    GroupSummary {
        id: row.get("id"),
        name: row.get("name"),
        description: row.get("description"),
        manual_members: row.get("manual_members"),
        external_members: row.get("external_members"),
        projects: row.get("projects"),
        mappings: row.get("mappings"),
        updated_at: rfc3339(row.get("updated_at")),
    }
}

/// The roles a group holds anywhere, for the recent-sign-in rule on
/// membership changes and deletes. Stable while the caller holds the group
/// row ([`lock_group`]): every grant change takes it `FOR SHARE` first.
async fn group_roles(
    conn: &mut sqlx::PgConnection,
    group_id: i64,
) -> Result<Vec<ResolvedRole>, ApiError> {
    let rows = sqlx::query(
        "SELECT DISTINCT r.id, r.builtin_key, r.name, r.permissions \
         FROM group_project_roles gpr JOIN roles r ON r.id = gpr.role_id \
         WHERE gpr.group_id = $1",
    )
    .bind(group_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(internal("Failed to read group roles"))?;
    Ok(rows.iter().map(resolved_role).collect())
}

fn resolved_role(row: &sqlx::postgres::PgRow) -> ResolvedRole {
    let builtin_key: Option<String> = row.get("builtin_key");
    let stored: Vec<String> = row.get("permissions");
    ResolvedRole {
        id: row.get("id"),
        name: row.get("name"),
        permissions: authz::role_permissions(builtin_key.as_deref(), &stored),
        builtin_key,
    }
}

/// Locks the group row (`FOR NO KEY UPDATE`): membership changes, grant
/// changes (`FOR SHARE` in [`set_group_grant`]) and deletion of one group
/// serialize. Not `FOR UPDATE`: the foreign-key `KEY SHARE` lock a sign-in
/// takes when it adds an external membership must not wait on it (that
/// would invert the sign-in's account-then-group lock order). `404` when it
/// does not exist.
async fn lock_group(conn: &mut sqlx::PgConnection, id: i64) -> Result<String, ApiError> {
    sqlx::query_scalar("SELECT name FROM groups WHERE id = $1 FOR NO KEY UPDATE")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(internal("Failed to lock the group"))?
        .ok_or_else(|| bare(StatusCode::NOT_FOUND))
}

/// Everyone in the group now (any source, expired rows included: their
/// streams are re-checked, which is harmless).
async fn group_member_ids(
    conn: &mut sqlx::PgConnection,
    group_id: i64,
) -> Result<Vec<i64>, ApiError> {
    sqlx::query_scalar("SELECT DISTINCT user_id FROM group_members WHERE group_id = $1")
        .bind(group_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(internal("Failed to read group members"))
}

/// The workspace admin is still one at commit time (a concurrent demotion
/// waits for this transaction or is seen here).
async fn lock_admin(conn: &mut sqlx::PgConnection, claims: &SessionClaims) -> Result<(), ApiError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM users WHERE id = $1 AND disabled_at IS NULL FOR SHARE",
    )
    .bind(claims.user_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to re-check the administrator"))?;
    if role.as_deref().map(authz::WorkspaceRole::from_stored) == Some(authz::WorkspaceRole::Admin) {
        Ok(())
    } else {
        Err(bare(StatusCode::FORBIDDEN))
    }
}

async fn audit_group(
    tx: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    claims: &SessionClaims,
    client: &ClientInfo,
    (action, group_id, details): (Action, i64, serde_json::Value),
    project_id: Option<&str>,
) -> Result<(), ApiError> {
    audit::record_change(
        tx,
        ctx,
        claims,
        client,
        action,
        ("group", group_id.to_string()),
        details,
        audit::Place {
            project_id,
            environment_id: None,
        },
    )
    .await
    .map_err(internal("Failed to audit the group change"))
}

// ---------------------------------------------------------------------------
// Workspace: groups
// ---------------------------------------------------------------------------

async fn list_groups(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Vec<GroupSummary>>, ApiError> {
    workspace_admin(&ctx)?;
    let rows = sqlx::query(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM groups g ORDER BY lower(g.name)"
    ))
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list groups"))?;
    Ok(Json(rows.iter().map(summary).collect()))
}

/// Optional member paging for `GET /api/groups/{id}` (M7).
#[derive(Debug, Default, Deserialize)]
struct MemberPageQuery {
    member_q: Option<String>,
    member_limit: Option<u32>,
    member_offset: Option<u32>,
}

async fn get_group(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(id): Path<i64>,
    Query(params): Query<MemberPageQuery>,
) -> Result<Json<GroupDetail>, ApiError> {
    workspace_admin(&ctx)?;
    let page = super::listing::Page::parse(
        params.member_q.as_deref(),
        params.member_limit,
        params.member_offset,
    )
    .map_err(super::listing::bad_page)?;
    let row = sqlx::query(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM groups g WHERE g.id = $1"
    ))
    .bind(id)
    .fetch_optional(&state.db)
    .await
    .map_err(internal("Failed to read the group"))?
    .ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    let group = summary(&row);
    let members = sqlx::query(
        "SELECT u.id, u.name, u.email, u.disabled_at IS NOT NULL AS disabled, m.provider_id, \
                p.slug, m.expires_at, COALESCE(m.expires_at <= NOW(), false) AS expired, m.added_at \
         FROM group_members m JOIN users u ON u.id = m.user_id \
         LEFT JOIN identity_providers p ON p.id = m.provider_id \
         WHERE m.group_id = $1 AND ($2::text IS NULL OR u.name ILIKE $2 OR u.email ILIKE $2) \
         ORDER BY u.name, u.id, m.provider_id NULLS FIRST LIMIT $3 OFFSET $4",
    )
    .bind(id)
    .bind(page.pattern.as_deref())
    .bind(page.limit)
    .bind(page.offset)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list group members"))?
    .iter()
    .map(|r| {
        let provider_id: Option<i64> = r.get("provider_id");
        let expires: Option<time::OffsetDateTime> = r.get("expires_at");
        GroupMember {
            user_id: r.get("id"),
            name: r.get("name"),
            email: r.get("email"),
            disabled: r.get("disabled"),
            source: if provider_id.is_some() {
                "provider"
            } else {
                "manual"
            },
            provider_id,
            provider: r.get("slug"),
            expires_at: expires.map(rfc3339),
            expired: r.get("expired"),
            added_at: rfc3339(r.get("added_at")),
        }
    })
    .collect();
    let grants = grants_where(&state.db, "gpr.group_id = $1", GrantKey::Group(id)).await?;
    let mapping_rules = sqlx::query(
        "SELECT x.id, x.provider_id, p.slug, p.display_name, x.claim, x.value \
         FROM idp_group_mappings x JOIN identity_providers p ON p.id = x.provider_id \
         WHERE x.group_id = $1 ORDER BY p.slug, x.claim, x.value",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list group mappings"))?
    .iter()
    .map(|r| GroupMapping {
        id: r.get("id"),
        provider_id: r.get("provider_id"),
        provider: r.get("slug"),
        provider_name: r.get("display_name"),
        claim: r.get("claim"),
        value: r.get("value"),
    })
    .collect();
    let member_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM group_members m JOIN users u ON u.id = m.user_id \
         WHERE m.group_id = $1 AND ($2::text IS NULL OR u.name ILIKE $2 OR u.email ILIKE $2)",
    )
    .bind(id)
    .bind(page.pattern.as_deref())
    .fetch_one(&state.db)
    .await
    .map_err(internal("Failed to count group members"))?;
    Ok(Json(GroupDetail {
        group,
        members,
        member_count,
        grants,
        mapping_rules,
    }))
}

enum GrantKey<'a> {
    Group(i64),
    Project(&'a str),
}

async fn grants_where(
    db: &sqlx::PgPool,
    condition: &'static str,
    key: GrantKey<'_>,
) -> Result<Vec<GroupGrant>, ApiError> {
    let sql = format!(
        "SELECT gpr.group_id, g.name AS group_name, gpr.project_id::text AS project_id, \
                p.name AS project_name, r.id AS role_id, r.builtin_key, r.name AS role_name \
         FROM group_project_roles gpr \
         JOIN groups g ON g.id = gpr.group_id \
         JOIN projects p ON p.id = gpr.project_id \
         JOIN roles r ON r.id = gpr.role_id \
         WHERE {condition} ORDER BY lower(g.name), p.name"
    );
    let query = sqlx::query(&sql);
    let query = match key {
        GrantKey::Group(id) => query.bind(id),
        GrantKey::Project(id) => query.bind(id.to_string()),
    };
    let rows = query
        .fetch_all(db)
        .await
        .map_err(internal("Failed to list group grants"))?;
    Ok(rows
        .iter()
        .map(|r| {
            let builtin: Option<String> = r.get("builtin_key");
            GroupGrant {
                group_id: r.get("group_id"),
                group_name: r.get("group_name"),
                project_id: r.get("project_id"),
                project_name: r.get("project_name"),
                role: builtin.unwrap_or_else(|| "custom".into()),
                role_id: r.get("role_id"),
                role_name: r.get("role_name"),
            }
        })
        .collect())
}

async fn create_group(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(input): Json<GroupInput>,
) -> Result<(StatusCode, Json<GroupSummary>), ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let name = check_name(input.name.as_deref().unwrap_or_default())?;
    let description = check_description(input.description.as_deref().unwrap_or_default())?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(GROUP_COUNT_LOCK)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to lock group creation"))?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM groups")
        .fetch_one(&mut *tx)
        .await
        .map_err(internal("Failed to count groups"))?;
    if count >= MAX_GROUPS {
        return Err(fail(
            StatusCode::CONFLICT,
            "This workspace has the most groups it can have (500). Delete one first.",
            "group_limit",
        ));
    }
    let row = sqlx::query(
        "INSERT INTO groups (name, description) VALUES ($1, $2) RETURNING id, updated_at",
    )
    .bind(&name)
    .bind(&description)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        if name_taken(&e) {
            taken()
        } else {
            internal("Failed to create the group")(e)
        }
    })?;
    let id: i64 = row.get("id");
    audit_group(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (Action::GroupCreate, id, json!({ "name": name })),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the group"))?;
    info!(group_id = id, "Group created");
    Ok((
        StatusCode::CREATED,
        Json(GroupSummary {
            id,
            name,
            description,
            manual_members: 0,
            external_members: 0,
            projects: 0,
            mappings: 0,
            updated_at: rfc3339(row.get("updated_at")),
        }),
    ))
}

async fn update_group(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<GroupInput>,
) -> Result<StatusCode, ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let name = input.name.as_deref().map(check_name).transpose()?;
    let description = input
        .description
        .as_deref()
        .map(check_description)
        .transpose()?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    let before = lock_group(&mut tx, id).await?;
    sqlx::query(
        "UPDATE groups SET name = COALESCE($2, name), description = COALESCE($3, description), \
         updated_at = NOW() WHERE id = $1",
    )
    .bind(id)
    .bind(name.as_deref())
    .bind(description.as_deref())
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        if name_taken(&e) {
            taken()
        } else {
            internal("Failed to update the group")(e)
        }
    })?;
    audit_group(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::GroupUpdate,
            id,
            json!({ "before": { "name": before }, "after": { "name": name }, "description_changed": description.is_some() }),
        ),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the group"))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_group(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    let name = lock_group(&mut tx, id).await?;
    let roles = group_roles(&mut tx, id).await?;
    require_recent_for_admin_roles(&state, &ctx, &roles.iter().collect::<Vec<_>>()).await?;
    let members = group_member_ids(&mut tx, id).await?;
    let grants: i64 =
        sqlx::query_scalar("SELECT count(*) FROM group_project_roles WHERE group_id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(internal("Failed to count group grants"))?;
    sqlx::query("DELETE FROM groups WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to delete the group"))?;
    audit_group(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::GroupDelete,
            id,
            json!({ "name": name, "members_removed": members.len(), "grants_removed": grants }),
        ),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the group delete"))?;
    info!(group_id = id, members = members.len(), "Group deleted");
    signal_recheck_many(&state, &members).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_group_member(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<AddGroupMember>,
) -> Result<StatusCode, ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
        .bind(input.user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(internal("Failed to read the account"))?;
    if !exists {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "That account does not exist.",
            "unknown_user",
        ));
    }
    lock_group(&mut tx, id).await?;
    let roles = group_roles(&mut tx, id).await?;
    require_recent_for_admin_roles(&state, &ctx, &roles.iter().collect::<Vec<_>>()).await?;
    let added = sqlx::query(
        "INSERT INTO group_members (group_id, user_id, added_by) VALUES ($1, $2, $3) \
         ON CONFLICT (group_id, user_id) WHERE provider_id IS NULL DO NOTHING",
    )
    .bind(id)
    .bind(input.user_id)
    .bind(claims.user_id)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to add the group member"))?;
    if added.rows_affected() == 0 {
        // Already a manual member: nothing changed.
        return Ok(StatusCode::NO_CONTENT);
    }
    audit_group(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::GroupMemberAdd,
            id,
            json!({ "user_id": input.user_id, "source": "manual" }),
        ),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the group member"))?;
    info!(group_id = id, user_id = input.user_id, "Group member added");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_group_member(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((id, user_id)): Path<(i64, i64)>,
    Query(source): Query<MemberSource>,
) -> Result<StatusCode, ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    if source.provider.is_some() {
        // An external membership: a sign-in already under way must not
        // bring it back. The account row first, as sign-ins lock it.
        sqlx::query("UPDATE users SET group_sync_not_before = NOW() WHERE id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(internal("Failed to record the removal"))?;
    }
    lock_group(&mut tx, id).await?;
    let roles = group_roles(&mut tx, id).await?;
    require_recent_for_admin_roles(&state, &ctx, &roles.iter().collect::<Vec<_>>()).await?;
    let removed = sqlx::query(
        "DELETE FROM group_members WHERE group_id = $1 AND user_id = $2 \
           AND provider_id IS NOT DISTINCT FROM $3",
    )
    .bind(id)
    .bind(user_id)
    .bind(source.provider)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to remove the group member"))?;
    if removed.rows_affected() == 0 {
        return Err(bare(StatusCode::NOT_FOUND));
    }
    let source_label = match source.provider {
        None => "manual".to_string(),
        Some(provider) => {
            sqlx::query_scalar::<_, String>("SELECT slug FROM identity_providers WHERE id = $1")
                .bind(provider)
                .fetch_optional(&mut *tx)
                .await
                .map_err(internal("Failed to read the provider"))?
                .unwrap_or_else(|| provider.to_string())
        }
    };
    audit_group(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::GroupMemberRemove,
            id,
            json!({ "user_id": user_id, "source": source_label }),
        ),
        None,
    )
    .await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the group member removal"))?;
    info!(group_id = id, user_id, "Group member removed");
    signal_recheck_many(&state, &[user_id]).await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Project: group grants
// ---------------------------------------------------------------------------

async fn list_project_groups(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(project_id): Path<String>,
) -> Result<Json<Vec<GroupGrant>>, ApiError> {
    authz::project_access(&state.db, &ctx, &project_id, Permission::ProjectRead)
        .await
        .map_err(bare)?;
    Ok(Json(
        grants_where(
            &state.db,
            "gpr.project_id = $1::uuid",
            GrantKey::Project(&project_id),
        )
        .await?,
    ))
}

#[derive(Serialize)]
pub struct GroupCandidate {
    pub id: i64,
    pub name: String,
}

/// Groups a project admin may pick from. Names only; a dashboard session,
/// not a token (like the member picker).
async fn group_candidates(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(project_id): Path<String>,
) -> Result<Json<Vec<GroupCandidate>>, ApiError> {
    authz::project_access(&state.db, &ctx, &project_id, Permission::MembersManage)
        .await
        .map_err(bare)?;
    if crate::auth::session(&ctx).is_none() {
        return Err(bare(StatusCode::FORBIDDEN));
    }
    let rows = sqlx::query(
        "SELECT g.id, g.name FROM groups g WHERE NOT EXISTS ( \
             SELECT 1 FROM group_project_roles gpr \
              WHERE gpr.group_id = g.id AND gpr.project_id = $1::uuid) \
         ORDER BY lower(g.name) LIMIT 500",
    )
    .bind(&project_id)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list group candidates"))?;
    Ok(Json(
        rows.iter()
            .map(|r| GroupCandidate {
                id: r.get("id"),
                name: r.get("name"),
            })
            .collect(),
    ))
}

/// First step of a group grant change, inside its transaction: the
/// caller's permissions re-read under lock (`project.members.manage`
/// required), and no change to a group the caller is in (workspace admins
/// excepted).
async fn lock_grant_actor(
    tx: &mut sqlx::PgConnection,
    claims: &SessionClaims,
    project_id: &str,
    group_id: i64,
) -> Result<PermissionSet, ApiError> {
    let actor = authz::project_permissions_locked(tx, claims.user_id, project_id)
        .await
        .map_err(internal("Permission re-check failed"))?;
    if !actor.contains(Permission::MembersManage) {
        return Err(bare(StatusCode::FORBIDDEN));
    }
    if !authz::is_workspace_admin(claims) {
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM group_members WHERE group_id = $1 AND user_id = $2)",
        )
        .bind(group_id)
        .bind(claims.user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(internal("Failed to read group membership"))?;
        if member {
            warn!(user_id = claims.user_id, group_id, project_id = %project_id,
                "Rejected change of a group the caller is in");
            return Err(fail(
                StatusCode::FORBIDDEN,
                "You are in this group, so you cannot change its role. Ask another project admin or a workspace admin.",
                "self_change",
            ));
        }
    }
    Ok(actor)
}

/// The group's current role in the project (locked), if any.
async fn current_grant(
    conn: &mut sqlx::PgConnection,
    project_id: &str,
    group_id: i64,
) -> Result<Option<ResolvedRole>, ApiError> {
    let row = sqlx::query(
        "SELECT r.id, r.builtin_key, r.name, r.permissions FROM group_project_roles gpr \
         JOIN roles r ON r.id = gpr.role_id \
         WHERE gpr.project_id = $1::uuid AND gpr.group_id = $2 FOR UPDATE OF gpr",
    )
    .bind(project_id)
    .bind(group_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to read the group grant"))?;
    Ok(row.as_ref().map(resolved_role))
}

/// The canonical project id (`404` when there is none), read in the
/// transaction.
async fn project_exists(
    conn: &mut sqlx::PgConnection,
    project_id: &str,
) -> Result<String, ApiError> {
    sqlx::query_scalar("SELECT id::text FROM projects WHERE id = $1::uuid")
        .bind(project_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(internal("Failed to read the project"))?
        .ok_or_else(|| bare(StatusCode::NOT_FOUND))
}

async fn set_group_grant(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((project_id, group_id)): Path<(String, i64)>,
    Json(choice): Json<RoleChoice>,
) -> Result<StatusCode, ApiError> {
    let (claims, _) =
        authz::project_access(&state.db, &ctx, &project_id, Permission::MembersManage)
            .await
            .map_err(bare)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let actor = lock_grant_actor(&mut tx, &claims, &project_id, group_id).await?;
    let project_id = project_exists(&mut tx, &project_id).await?;
    // The group must exist, locked `FOR SHARE`: a concurrent membership
    // change ([`lock_group`]) sees either the old role or the new one, never
    // decides on a role that is being raised, and a delete waits. (An upsert
    // that only changes `role_id` takes no foreign-key lock on the group.)
    let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM groups WHERE id = $1 FOR SHARE")
        .bind(group_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(internal("Failed to read the group"))?;
    if exists.is_none() {
        return Err(bare(StatusCode::NOT_FOUND));
    }
    let role = resolve_role(&mut tx, &choice).await?;
    let before = current_grant(&mut tx, &project_id, group_id).await?;
    let mut checked = vec![&role];
    if let Some(before) = &before {
        checked.push(before);
    }
    check_ceiling(&claims, &project_id, actor, &checked)?;
    require_recent_for_admin_roles(&state, &ctx, &checked).await?;
    sqlx::query(
        "INSERT INTO group_project_roles (group_id, project_id, role_id, created_by) \
         VALUES ($1, $2::uuid, $3, $4) \
         ON CONFLICT (group_id, project_id) DO UPDATE SET role_id = EXCLUDED.role_id",
    )
    .bind(group_id)
    .bind(&project_id)
    .bind(role.id)
    .bind(claims.user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        if e.as_database_error()
            .and_then(|d| d.code())
            .is_some_and(|c| c == "23503")
        {
            // The group was deleted meanwhile.
            bare(StatusCode::NOT_FOUND)
        } else {
            internal("Failed to set the group role")(e)
        }
    })?;
    let details = match &before {
        Some(before) => json!({ "before": role_json(before), "after": role_json(&role) }),
        None => json!({ "after": role_json(&role) }),
    };
    audit_group(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (Action::GroupGrantSet, group_id, details),
        Some(&project_id),
    )
    .await?;
    let members = if before.is_some() {
        group_member_ids(&mut tx, group_id).await?
    } else {
        Vec::new()
    };
    tx.commit()
        .await
        .map_err(internal("Failed to commit the group role"))?;
    info!(project_id = %project_id, group_id, role_id = role.id, "Group role set");
    // A changed role may be smaller: re-check the members' streams.
    signal_recheck_many(&state, &members).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_group_grant(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((project_id, group_id)): Path<(String, i64)>,
) -> Result<StatusCode, ApiError> {
    let (claims, _) =
        authz::project_access(&state.db, &ctx, &project_id, Permission::MembersManage)
            .await
            .map_err(bare)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let actor = lock_grant_actor(&mut tx, &claims, &project_id, group_id).await?;
    let project_id = project_exists(&mut tx, &project_id).await?;
    let before = current_grant(&mut tx, &project_id, group_id)
        .await?
        .ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    check_ceiling(&claims, &project_id, actor, &[&before])?;
    require_recent_for_admin_roles(&state, &ctx, &[&before]).await?;
    sqlx::query("DELETE FROM group_project_roles WHERE group_id = $1 AND project_id = $2::uuid")
        .bind(group_id)
        .bind(&project_id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to remove the group role"))?;
    audit_group(
        &mut tx,
        &ctx,
        &claims,
        &client,
        (
            Action::GroupGrantRemove,
            group_id,
            json!({ "before": role_json(&before) }),
        ),
        Some(&project_id),
    )
    .await?;
    let members = group_member_ids(&mut tx, group_id).await?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the group role removal"))?;
    info!(project_id = %project_id, group_id, "Group role removed");
    signal_recheck_many(&state, &members).await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Effective access
// ---------------------------------------------------------------------------

/// One grant row of the effective-access listings.
struct GrantRow<K> {
    key: K,
    group: Option<(i64, String)>,
    role_id: i64,
    role_name: String,
    permissions: PermissionSet,
}

fn grant_row<K>(row: &sqlx::postgres::PgRow, key: K) -> GrantRow<K> {
    let builtin: Option<String> = row.get("builtin_key");
    let stored: Vec<String> = row.get("permissions");
    let group_id: Option<i64> = row.get("group_id");
    let group_name: Option<String> = row.get("group_name");
    GrantRow {
        key,
        group: group_id.zip(group_name),
        role_id: row.get("role_id"),
        role_name: row.get("role_name"),
        permissions: authz::role_permissions(builtin.as_deref(), &stored),
    }
}

/// Folds grant rows (sorted by key) into direct role, group roles and the
/// union of their permissions per key. A person in a group both manually
/// and through a provider appears once per group.
type Folded<K> = (K, Option<AccessGroupRole>, Vec<AccessGroup>, PermissionSet);

fn fold_access<K: Ord>(rows: Vec<GrantRow<K>>) -> Vec<Folded<K>> {
    let mut out: BTreeMap<K, (Option<AccessGroupRole>, Vec<AccessGroup>, PermissionSet)> =
        BTreeMap::new();
    for row in rows {
        let entry = out
            .entry(row.key)
            .or_insert_with(|| (None, Vec::new(), PermissionSet::EMPTY));
        entry.2 = entry.2.union(row.permissions);
        match row.group {
            None => {
                entry.0 = Some(AccessGroupRole {
                    role_id: row.role_id,
                    role_name: row.role_name,
                });
            }
            Some((group_id, group_name)) => {
                if !entry.1.iter().any(|g| g.group_id == group_id) {
                    entry.1.push(AccessGroup {
                        group_id,
                        group_name,
                        role_id: row.role_id,
                        role_name: row.role_name,
                    });
                }
            }
        }
    }
    out.into_iter()
        .map(|(k, (direct, groups, permissions))| (k, direct, groups, permissions))
        .collect()
}

fn project_permission_ids(permissions: PermissionSet) -> Vec<&'static str> {
    // Only project permissions are meaningful in a project.
    permissions
        .ids()
        .into_iter()
        .filter(|id| Permission::from_id(id).is_some_and(|p| p.scope() == authz::Scope::Project))
        .collect()
}

/// `GET /api/projects/{id}/access`: everyone with access here, and why.
/// Workspace admins are not listed (they hold everything everywhere).
async fn project_access_list(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(project_id): Path<String>,
) -> Result<(axum::http::HeaderMap, Json<Vec<ProjectAccess>>), ApiError> {
    authz::project_access(&state.db, &ctx, &project_id, Permission::MembersManage)
        .await
        .map_err(bare)?;
    let rows = sqlx::query(concat!(
        "SELECT g.user_id, COALESCE(u.name, sa.name) AS name, \
                COALESCE(u.email, 'svc-' || sa.id || '@service.checkgate.invalid') AS email, \
                COALESCE(u.disabled_at, sa.disabled_at) IS NOT NULL AS disabled, \
                sa.id IS NOT NULL AS service, \
                g.group_id, grp.name AS group_name, r.id AS role_id, r.name AS role_name, \
                r.builtin_key, r.permissions \
         FROM ",
        authz::effective_grants_sql!(),
        " g LEFT JOIN users u ON u.id = g.user_id \
         LEFT JOIN service_accounts sa ON sa.id = g.user_id AND u.id IS NULL \
         JOIN roles r ON r.id = g.role_id \
         LEFT JOIN groups grp ON grp.id = g.group_id \
         WHERE g.project_id = $1::uuid AND (u.id IS NOT NULL OR sa.id IS NOT NULL) \
         ORDER BY 2, g.user_id, g.group_id NULLS FIRST LIMIT $2"
    ))
    .bind(&project_id)
    .bind(ACCESS_ROWS_MAX)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list effective access"))?;
    let mut headers = axum::http::HeaderMap::new();
    if i64::try_from(rows.len()).is_ok_and(|n| n >= ACCESS_ROWS_MAX) {
        headers.insert(
            super::listing::TRUNCATED_HEADER,
            axum::http::HeaderValue::from_static("true"),
        );
    }
    let mut people: BTreeMap<i64, (String, String, bool, bool)> = BTreeMap::new();
    let grants = rows
        .iter()
        .map(|r| {
            let user_id: i64 = r.get("user_id");
            people.entry(user_id).or_insert_with(|| {
                (
                    r.get("name"),
                    r.get("email"),
                    r.get("disabled"),
                    r.get("service"),
                )
            });
            // Keyed by (name, id) so the listing stays in name order.
            let name: String = r.get("name");
            grant_row(r, (name, user_id))
        })
        .collect();
    Ok((
        headers,
        Json(
            fold_access(grants)
                .into_iter()
                .filter_map(|((_, user_id), direct, groups, permissions)| {
                    let (name, email, disabled, service) = people.remove(&user_id)?;
                    Some(ProjectAccess {
                        user_id,
                        service,
                        name,
                        email,
                        disabled,
                        direct,
                        groups,
                        permissions: project_permission_ids(authz::for_principal(
                            permissions,
                            service,
                        )),
                    })
                })
                .collect(),
        ),
    ))
}

/// `GET /api/users/{id}/access`: a person's projects (direct and through
/// groups) and group memberships.
async fn user_access(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(user_id): Path<i64>,
) -> Result<Json<UserAccess>, ApiError> {
    workspace_admin(&ctx)?;
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(&state.db)
        .await
        .map_err(internal("Failed to read the account"))?;
    let role = role.ok_or_else(|| bare(StatusCode::NOT_FOUND))?;
    let rows = sqlx::query(concat!(
        "SELECT g.project_id::text AS project_id, p.name AS project_name, g.group_id, \
                grp.name AS group_name, r.id AS role_id, r.name AS role_name, \
                r.builtin_key, r.permissions \
         FROM ",
        authz::effective_grants_sql!(),
        " g JOIN projects p ON p.id = g.project_id \
         JOIN roles r ON r.id = g.role_id \
         LEFT JOIN groups grp ON grp.id = g.group_id \
         WHERE g.user_id = $1 \
         ORDER BY p.name, g.project_id, g.group_id NULLS FIRST LIMIT $2"
    ))
    .bind(user_id)
    .bind(ACCESS_ROWS_MAX)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list effective access"))?;
    let truncated = i64::try_from(rows.len()).unwrap_or(i64::MAX) >= ACCESS_ROWS_MAX;
    let grants = rows
        .iter()
        .map(|r| {
            // (name, id): name order, one entry per project.
            let key: (String, String) = (r.get("project_name"), r.get("project_id"));
            grant_row(r, key)
        })
        .collect();
    let projects = fold_access(grants)
        .into_iter()
        .map(
            |((project_name, project_id), direct, groups, permissions)| UserProjectAccess {
                project_id,
                project_name,
                direct,
                groups,
                permissions: project_permission_ids(permissions),
            },
        )
        .collect();
    let groups = sqlx::query(
        "SELECT m.group_id, g.name, m.provider_id, p.slug, m.expires_at, \
                COALESCE(m.expires_at <= NOW(), false) AS expired \
         FROM group_members m JOIN groups g ON g.id = m.group_id \
         LEFT JOIN identity_providers p ON p.id = m.provider_id \
         WHERE m.user_id = $1 ORDER BY lower(g.name), m.provider_id NULLS FIRST",
    )
    .bind(user_id)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list group memberships"))?
    .iter()
    .map(|r| {
        let provider_id: Option<i64> = r.get("provider_id");
        let expires: Option<time::OffsetDateTime> = r.get("expires_at");
        UserGroupMembership {
            group_id: r.get("group_id"),
            group_name: r.get("name"),
            source: if provider_id.is_some() {
                "provider"
            } else {
                "manual"
            },
            provider_id,
            provider: r.get("slug"),
            expires_at: expires.map(rfc3339),
            expired: r.get("expired"),
        }
    })
    .collect();
    Ok(Json(UserAccess {
        user_id,
        workspace_role: if authz::WorkspaceRole::from_stored(&role) == authz::WorkspaceRole::Admin {
            "admin"
        } else {
            "member"
        },
        projects,
        groups,
        truncated,
    }))
}

/// `DELETE /api/users/{id}/external-groups[?provider=<id>]`: removes the
/// person's external memberships (every provider's, or one's). They come
/// back only through a sign-in whose ID token is newer than this removal.
async fn clear_external_groups(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
    Query(source): Query<MemberSource>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let claims = workspace_admin(&ctx)?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    lock_admin(&mut tx, &claims).await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(internal("Failed to read the account"))?;
    if !exists {
        return Err(bare(StatusCode::NOT_FOUND));
    }
    let removed = crate::identity::groups::drop_user_memberships(&mut tx, user_id, source.provider)
        .await
        .map_err(internal("Failed to remove external memberships"))?;
    audit::record_change(
        &mut tx,
        &ctx,
        &claims,
        &client,
        Action::ExternalGroupsClear,
        ("user", user_id.to_string()),
        json!({ "provider_id": source.provider, "memberships_removed": removed }),
        audit::Place::default(),
    )
    .await
    .map_err(internal("Failed to audit the removal"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the removal"))?;
    info!(user_id, removed, "External group memberships removed");
    signal_recheck_many(&state, &[user_id]).await;
    Ok(Json(json!({ "memberships_removed": removed })))
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// Reads: the handlers check the permission.
pub fn read_router() -> Router<AppState> {
    Router::new()
        .route("/groups", get(list_groups))
        .route("/groups/{id}", get(get_group))
        .route("/users/{id}/access", get(user_access))
        .route("/projects/{id}/groups", get(list_project_groups))
        .route("/projects/{id}/group-candidates", get(group_candidates))
        .route("/projects/{id}/access", get(project_access_list))
}

/// Workspace-admin writes (mounted behind `auth::require_admin`).
pub fn admin_write_router() -> Router<AppState> {
    Router::new()
        .route("/groups", post(create_group))
        .route(
            "/groups/{id}",
            axum::routing::patch(update_group).delete(delete_group),
        )
        .route("/groups/{id}/members", post(add_group_member))
        .route(
            "/groups/{id}/members/{user_id}",
            delete(remove_group_member),
        )
        .route("/users/{id}/external-groups", delete(clear_external_groups))
}

/// Project administration writes (mounted behind
/// `auth::require_project_admin_write`).
pub fn project_write_router() -> Router<AppState> {
    Router::new().route(
        "/projects/{id}/groups/{group_id}",
        put(set_group_grant).delete(remove_group_grant),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, reason = "test code")]
mod tests {
    use super::*;

    #[test]
    fn names_are_bounded_and_printable() {
        assert_eq!(
            check_name("  Release managers ").unwrap(),
            "Release managers"
        );
        assert!(check_name("").is_err());
        assert!(check_name("   ").is_err());
        assert!(check_name(&"x".repeat(65)).is_err());
        assert!(check_name(&"é".repeat(64)).is_ok());
        assert!(check_name("a\u{0}b").is_err());
        assert!(check_description(&"x".repeat(501)).is_err());
        assert!(check_description("line one\nline two").is_ok());
    }

    #[test]
    fn access_folds_direct_and_group_roles() {
        let viewer = authz::BuiltinRole::Viewer.permissions();
        let editor = authz::BuiltinRole::Editor.permissions();
        let row = |group: Option<(i64, &str)>, permissions, role_id| GrantRow {
            key: (String::from("Ana"), 7_i64),
            group: group.map(|(id, n)| (id, n.to_string())),
            role_id,
            role_name: format!("r{role_id}"),
            permissions,
        };
        let folded = fold_access(vec![
            row(None, viewer, 1),
            row(Some((3, "ops")), editor, 2),
            // The same group again (manual and external rows).
            row(Some((3, "ops")), editor, 2),
        ]);
        assert_eq!(folded.len(), 1);
        let (_, direct, groups, permissions) = &folded[0];
        assert_eq!(direct.as_ref().map(|d| d.role_id), Some(1));
        assert_eq!(groups.len(), 1);
        assert_eq!(*permissions, viewer.union(editor));
    }
}
