//! The enterprise audit log API (v0.3.0 M6): search, event details, export
//! and retention over `audit_events`.
//!
//! - `GET /api/audit/events`        search, newest first, cursor-paged
//! - `GET /api/audit/events/{id}`   one event, with its details
//! - `GET /api/audit/export`        CSV or JSON Lines, oldest first, streamed
//! - `GET /api/audit/settings`      retention period, limits, action catalog
//! - `PUT /api/audit/settings`      retention period (administrator, recent sign-in);
//!   a shorter period is a request another administrator approves (M7,
//!   [`admin_grants`])
//!
//! The per-environment flag history (`GET /api/environments/{id}/audit`,
//! [`super::audit`]) is unchanged.
//!
//! **Who sees what** ([`resolve_scope`], the only place that decides):
//!
//! - Without `project_id`: the whole workspace, including events that belong
//!   to no project (sign-ins, accounts, identity providers). Workspace
//!   administrators only.
//! - With `project_id`: that project's events. Workspace administrators, or
//!   anyone holding `audit.read` in the project through the permission
//!   engine (a role, a group, a service-account role within its ceiling).
//!   For a non-administrator the client address, user agent and credential
//!   id of other people's events are withheld (review D-17).
//! - Search, details and export use the same rule; an event outside the
//!   caller's scope is `404`, never `403`, so its existence is not disclosed.
//!
//! **Bounds.** Pages of at most [`MAX_LIMIT`] events, keyset cursors on
//! `(occurred_at, id)` (index `audit_events_time_id`), `statement_timeout`
//! on every query. The list omits `details` (up to 16 KiB each); the detail
//! route returns them. Exports cover at most [`EXPORT_MAX_DAYS`] days and
//! [`EXPORT_MAX_ROWS`] events, read in batches of [`EXPORT_BATCH`] on
//! short queries (no long transaction), at most [`EXPORT_CONCURRENCY`] at a
//! time per instance and one per caller; each export is itself audited, and
//! so is a refused search, read or export. CSV cells that a spreadsheet
//! would read as a formula are prefixed with `'`.
//!
//! **A running export** re-checks its caller (credential, account, role,
//! grants) before a batch, at most every `SSE_SESSION_RECHECK_SECS` and at
//! once when any instance signals a change for them, and ends its body
//! abnormally once that access has ended or cannot be checked.

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder, Row, postgres::PgRow};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::Semaphore;
use tracing::{error, info, warn};

use crate::audit_events::{self as audit, Action, Category, Outcome};
use crate::audit_retention::{self, MAX_DAYS, MIN_WORKSPACE_DAYS, Source};
use crate::auth::{AuthContext, SessionClaims, get_session_claims};
use crate::authz::{self, Permission};
use crate::identity::admin_grants;
use crate::sessions::ClientInfo;
use crate::state::AppState;

type ApiError = (StatusCode, Json<Value>);

fn fail(status: StatusCode, msg: &str, code: &str) -> ApiError {
    (status, Json(json!({ "error": msg, "code": code })))
}

fn internal(what: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| {
        error!(error = %e, "{what}");
        if is_timeout(&e) {
            fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "The audit log query took too long. Narrow the date range or add a filter.",
                "query_timeout",
            )
        } else {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal error",
                "internal",
            )
        }
    }
}

/// `57014`: canceled by `statement_timeout`.
fn is_timeout(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|c| c == "57014")
}

/// Default and largest page.
const DEFAULT_LIMIT: i64 = 50;
pub(crate) const MAX_LIMIT: i64 = 200;
/// Longest span of one export.
pub(crate) const EXPORT_MAX_DAYS: i64 = 31;
/// Most events in one export (checked before the first byte is sent).
pub(crate) const EXPORT_MAX_ROWS: i64 = 1_000_000;
/// Events read per export query.
const EXPORT_BATCH: i64 = 500;
/// Exports streaming at once on one instance.
const EXPORT_CONCURRENCY: usize = 2;
/// Per-statement bound of search and detail queries, and of each export
/// batch; the size check of an export gets [`COUNT_TIMEOUT`] (it visits up
/// to 1,000,001 index entries, 2–17 s measured at 1,000,000 events on a
/// loaded host; it runs only while holding one of the two export slots).
const QUERY_TIMEOUT: &str = "5s";
const COUNT_TIMEOUT: &str = "30s";
/// Longest free-text filter value.
const FILTER_TEXT_MAX: usize = 320;

static EXPORTS: Semaphore = Semaphore::const_new(EXPORT_CONCURRENCY);
/// Searches and detail reads at once on one instance (review M1): the audit
/// API never takes more than this many pooled connections, whatever the
/// request rate, so flag writes and streams keep theirs.
const SEARCH_CONCURRENCY: usize = 8;
static SEARCHES: Semaphore = Semaphore::const_new(SEARCH_CONCURRENCY);
/// How long a request waits for a search slot before `429`.
const SEARCH_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// An export ends at least this long before now (database clock), and never
/// after the start of a transaction still open ([`HORIZON_SQL`], reviews M3
/// and M8-2).
const EXPORT_SETTLE: time::Duration = time::Duration::seconds(60);
/// A client that reads nothing for this long loses its export (review M2).
const EXPORT_STALL: std::time::Duration = std::time::Duration::from_secs(60);
/// Longest an export may stream.
const EXPORT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// A search slot, or `429` after [`SEARCH_WAIT`].
async fn search_slot() -> Result<tokio::sync::SemaphorePermit<'static>, ApiError> {
    let busy = || {
        fail(
            StatusCode::TOO_MANY_REQUESTS,
            "The audit log is busy. Try again in a few seconds.",
            "audit_busy",
        )
    };
    match tokio::time::timeout(SEARCH_WAIT, SEARCHES.acquire()).await {
        Ok(Ok(permit)) => Ok(permit),
        _ => Err(busy()),
    }
}

pub fn read_router() -> Router<AppState> {
    Router::new()
        .route("/audit/events", get(search))
        .route("/audit/events/{id}", get(detail))
        .route("/audit/export", get(export))
        .route("/audit/settings", get(get_settings))
}

/// Workspace-administrator routes (the `require_admin` layer, main.rs).
pub fn admin_write_router() -> Router<AppState> {
    Router::new().route("/audit/settings", put(put_settings))
}

// ---------------------------------------------------------------------------
// Scope
// ---------------------------------------------------------------------------

/// What the caller may read, decided once per request.
#[derive(Debug, Clone)]
struct Scope {
    /// `None`: the whole workspace (administrators only). `Some`: one project.
    project: Option<String>,
    /// Workspace administrators see every field.
    admin: bool,
    /// The caller's account or service-account id: their own events keep
    /// their client details in a project view.
    caller: i64,
}

impl Scope {
    /// Whether the client fields of an event by `actor_id` are shown.
    fn shows_client(&self, actor_id: Option<i64>) -> bool {
        self.admin || actor_id == Some(self.caller)
    }
}

/// Why [`scope_for`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// No identity (never reached: SDK keys are kept off these routes).
    SignIn,
    /// Workspace-wide events, asked for by someone who is not a workspace
    /// administrator.
    ProjectRequired,
    /// Not a project id.
    NotFound,
    /// No `audit.read` in the project (no access looks the same).
    Forbidden,
    /// The permission lookup failed.
    Unavailable,
}

impl Refusal {
    fn code(self) -> &'static str {
        match self {
            Refusal::SignIn | Refusal::Forbidden => "forbidden",
            Refusal::ProjectRequired => "project_required",
            Refusal::NotFound => "not_found",
            Refusal::Unavailable => "internal",
        }
    }

    /// Whether the refusal is a decision about the caller's access, recorded
    /// as a `denied` event (a malformed id or a failed lookup is not).
    fn is_denial(self) -> bool {
        matches!(self, Refusal::ProjectRequired | Refusal::Forbidden)
    }

    fn error(self) -> ApiError {
        match self {
            Refusal::SignIn => fail(
                StatusCode::FORBIDDEN,
                "Sign in to read the audit log.",
                self.code(),
            ),
            Refusal::ProjectRequired => fail(
                StatusCode::FORBIDDEN,
                "Only workspace administrators can read workspace-wide events. Choose a project to see its events.",
                self.code(),
            ),
            Refusal::NotFound => fail(StatusCode::NOT_FOUND, "Project not found.", self.code()),
            Refusal::Forbidden => fail(
                StatusCode::FORBIDDEN,
                "You don't have permission to read this project's audit log.",
                self.code(),
            ),
            Refusal::Unavailable => fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal error",
                self.code(),
            ),
        }
    }
}

/// The one audit authorization rule (module docs), for `claims` as given:
/// the request's claims when it starts, the caller's current ones when a
/// running export re-checks it ([`recheck`]).
async fn scope_for(
    db: &sqlx::PgPool,
    claims: &SessionClaims,
    project_id: Option<&str>,
) -> Result<Scope, Refusal> {
    let admin = authz::is_workspace_admin(claims);
    let caller = claims.user_id;
    match project_id {
        None if admin => Ok(Scope {
            project: None,
            admin,
            caller,
        }),
        None => Err(Refusal::ProjectRequired),
        Some(p) => {
            if !authz::is_uuid(p) {
                return Err(Refusal::NotFound);
            }
            if !admin {
                // The permission engine: role, groups, service-account
                // ceiling. No access and no permission look alike.
                let permissions = authz::project_permissions(db, claims, p)
                    .await
                    .map_err(|_| Refusal::Unavailable)?;
                if !permissions.contains(Permission::AuditRead) {
                    return Err(Refusal::Forbidden);
                }
            }
            Ok(Scope {
                project: Some(p.to_string()),
                admin,
                caller,
            })
        }
    }
}

/// [`scope_for`] the request's caller. A refusal that is a decision about
/// the caller's access (not a malformed id) is recorded as a `denied`
/// `action` event on its own connection (review M8-5); the answer does not
/// wait for, or depend on, that write.
async fn resolve_scope(
    state: &AppState,
    ctx: &AuthContext,
    client: &ClientInfo,
    project_id: Option<&str>,
    action: Action,
) -> Result<(SessionClaims, Scope), ApiError> {
    let claims = get_session_claims(ctx).ok_or_else(|| Refusal::SignIn.error())?;
    match scope_for(&state.db, &claims, project_id).await {
        Ok(scope) => Ok((claims, scope)),
        Err(refusal) => {
            if refusal.is_denial() {
                warn!(
                    user_id = claims.user_id,
                    project_id = project_id.unwrap_or(""),
                    reason = refusal.code(),
                    "Audit log read refused"
                );
                audit::record_attempt(
                    &state.db,
                    audit::Event {
                        action,
                        outcome: Outcome::Denied,
                        actor: &audit::Actor::from_ctx(ctx, &claims),
                        client,
                        target_type: None,
                        target_id: None,
                        details: Some(json!({
                            "reason": refusal.code(),
                            "project_id": project_id,
                        })),
                    },
                )
                .await;
            }
            Err(refusal.error())
        }
    }
}

// ---------------------------------------------------------------------------
// Filters
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub(crate) struct RawFilters {
    project_id: Option<String>,
    environment_id: Option<String>,
    category: Option<String>,
    action: Option<String>,
    outcome: Option<String>,
    actor_id: Option<i64>,
    actor_type: Option<String>,
    target_type: Option<String>,
    target_id: Option<String>,
    /// Free text: part of the action, the target id or the actor's name as
    /// recorded.
    q: Option<String>,
    from: Option<String>,
    to: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
    format: Option<String>,
}

/// Validated filters.
#[derive(Debug, Clone, Default)]
struct Filters {
    environment_id: Option<String>,
    /// Exact action names (one action, or a category's).
    actions: Option<Vec<String>>,
    action: Option<String>,
    outcome: Option<&'static str>,
    actor_id: Option<i64>,
    actor_type: Option<&'static str>,
    target_type: Option<String>,
    target_id: Option<String>,
    /// `ILIKE` pattern of `q`, its wildcards escaped.
    text: Option<String>,
    from: Option<OffsetDateTime>,
    to: Option<OffsetDateTime>,
}

/// Longest free-text search.
const SEARCH_MAX: usize = 100;

/// `%text%` with `\`, `%` and `_` escaped, for `ILIKE … ESCAPE '\'`.
fn like_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len().saturating_add(2));
    out.push('%');
    for ch in text.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

const ACTOR_TYPES: [&str; 5] = ["user", "service", "sdk_key", "system", "anonymous"];

fn bad(msg: &str, code: &str) -> ApiError {
    fail(StatusCode::UNPROCESSABLE_ENTITY, msg, code)
}

fn parse_time(raw: Option<&str>, name: &str) -> Result<Option<OffsetDateTime>, ApiError> {
    raw.map(|v| {
        OffsetDateTime::parse(v.trim(), &Rfc3339).map_err(|_| {
            bad(
                &format!("{name} must be an RFC 3339 date and time, such as 2026-12-01T00:00:00Z."),
                "invalid_date",
            )
        })
    })
    .transpose()
}

fn text_filter(raw: Option<&str>, name: &str) -> Result<Option<String>, ApiError> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if v.len() > FILTER_TEXT_MAX => {
            Err(bad(&format!("{name} is too long."), "invalid_filter"))
        }
        other => Ok(other.map(str::to_string)),
    }
}

impl Filters {
    fn parse(raw: &RawFilters) -> Result<Self, ApiError> {
        let environment_id = match raw.environment_id.as_deref() {
            Some(e) if !authz::is_uuid(e) => {
                return Err(bad("environment_id is not a valid id.", "invalid_filter"));
            }
            other => other.map(str::to_string),
        };
        let actions = match raw.category.as_deref().filter(|c| !c.is_empty()) {
            Some(c) => Some(
                Category::parse(c)
                    .ok_or_else(|| bad("Unknown category.", "invalid_filter"))?
                    .actions()
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
            ),
            None => None,
        };
        let action = text_filter(raw.action.as_deref(), "action")?;
        let outcome = match raw.outcome.as_deref().filter(|o| !o.is_empty()) {
            Some(o) => Some(
                Outcome::parse(o)
                    .ok_or_else(|| {
                        bad(
                            "outcome must be success, failure or denied.",
                            "invalid_filter",
                        )
                    })?
                    .as_str(),
            ),
            None => None,
        };
        let actor_type = match raw.actor_type.as_deref().filter(|t| !t.is_empty()) {
            Some(t) => Some(
                ACTOR_TYPES
                    .into_iter()
                    .find(|k| *k == t)
                    .ok_or_else(|| bad("Unknown actor type.", "invalid_filter"))?,
            ),
            None => None,
        };
        let from = parse_time(raw.from.as_deref(), "from")?;
        let to = parse_time(raw.to.as_deref(), "to")?;
        if let (Some(f), Some(t)) = (from, to)
            && f > t
        {
            return Err(bad("from must be before to.", "invalid_date"));
        }
        Ok(Self {
            environment_id,
            actions,
            action,
            outcome,
            actor_id: raw.actor_id,
            actor_type,
            target_type: text_filter(raw.target_type.as_deref(), "target_type")?,
            target_id: text_filter(raw.target_id.as_deref(), "target_id")?,
            text: match raw.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
                Some(q) if q.chars().count() > SEARCH_MAX => {
                    return Err(bad("The search text is too long.", "invalid_filter"));
                }
                other => other.map(like_pattern),
            },
            from,
            to,
        })
    }

    /// `WHERE …` for `audit_events e`, scope first. Every condition is a
    /// bound parameter.
    fn push_where<'a>(&'a self, qb: &mut QueryBuilder<'a, Postgres>, scope: &'a Scope) {
        qb.push(" WHERE true");
        if let Some(p) = &scope.project {
            qb.push(" AND e.project_id = ").push_bind(p).push("::uuid");
        }
        if let Some(env) = &self.environment_id {
            qb.push(" AND e.environment_id = ")
                .push_bind(env)
                .push("::uuid");
        }
        if let Some(actions) = &self.actions {
            qb.push(" AND e.action = ANY(").push_bind(actions).push(")");
        }
        if let Some(a) = &self.action {
            qb.push(" AND e.action = ").push_bind(a);
        }
        if let Some(o) = self.outcome {
            qb.push(" AND e.outcome = ").push_bind(o);
            // Lets the planner use `audit_events_unsuccessful_time` (migration
            // 040) even with a generic plan, where `$n` is unknown.
            if o != Outcome::Success.as_str() {
                qb.push(" AND e.outcome <> 'success'");
            }
        }
        if let Some(id) = self.actor_id {
            qb.push(" AND e.actor_id = ").push_bind(id);
        }
        if let Some(t) = self.actor_type {
            qb.push(" AND e.actor_type = ").push_bind(t);
        }
        if let Some(t) = &self.target_type {
            qb.push(" AND e.target_type = ").push_bind(t);
        }
        if let Some(t) = &self.target_id {
            qb.push(" AND e.target_id = ").push_bind(t);
        }
        // Not indexed: it filters the rows the time order visits, bounded by
        // the page, the date range and the statement timeout.
        if let Some(p) = &self.text {
            qb.push(" AND (e.action ILIKE ")
                .push_bind(p)
                .push(" ESCAPE '\\' OR e.target_id ILIKE ")
                .push_bind(p)
                .push(" ESCAPE '\\' OR e.actor_display ILIKE ")
                .push_bind(p)
                .push(" ESCAPE '\\')");
        }
        if let Some(f) = self.from {
            qb.push(" AND e.occurred_at >= ").push_bind(f);
        }
        if let Some(t) = self.to {
            qb.push(" AND e.occurred_at < ").push_bind(t);
        }
    }
}

// ---------------------------------------------------------------------------
// Cursor
// ---------------------------------------------------------------------------

/// A position `(occurred_at, id)`: opaque to clients. It only says where to
/// continue; the scope and filters are applied again on every page.
fn encode_cursor(at: OffsetDateTime, id: i64) -> String {
    let micros = at.unix_timestamp_nanos() / 1000;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{micros}:{id}"))
}

fn decode_cursor(raw: &str) -> Result<(OffsetDateTime, i64), ApiError> {
    let invalid = || bad("The page cursor is not valid.", "invalid_cursor");
    if raw.len() > 64 {
        return Err(invalid());
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| invalid())?;
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    let (micros, id) = text.split_once(':').ok_or_else(invalid)?;
    let micros: i128 = micros.parse().map_err(|_| invalid())?;
    let id: i64 = id.parse().map_err(|_| invalid())?;
    let nanos = micros.checked_mul(1000).ok_or_else(invalid)?;
    let at = OffsetDateTime::from_unix_timestamp_nanos(nanos).map_err(|_| invalid())?;
    Ok((at, id))
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/// Columns every view reads (`e` = `audit_events`).
const COLUMNS: &str = "e.id, e.occurred_at, e.actor_type, e.actor_id, e.actor_display, \
    e.auth_method, e.credential_id, host(e.client_ip) AS client_ip, e.user_agent, e.action, \
    e.outcome, e.target_type, e.target_id, e.project_id::text AS project_id, \
    e.environment_id::text AS environment_id";

/// Current names joined to a page (`x` = the page): the actor's present
/// address or name (a renamed account shows both), whether the actor or
/// the project is gone.
const ENRICH: &str = "SELECT x.*, \
        CASE x.actor_type WHEN 'user' THEN u.email WHEN 'service' THEN sa.name END AS actor_current, \
        (x.actor_id IS NOT NULL AND x.actor_type IN ('user', 'service') \
            AND u.id IS NULL AND sa.id IS NULL) AS actor_deleted, \
        p.name AS project_name, env.name AS environment_name \
    FROM page x \
    LEFT JOIN users u ON x.actor_type = 'user' AND u.id = x.actor_id \
    LEFT JOIN service_accounts sa ON x.actor_type = 'service' AND sa.id = x.actor_id \
    LEFT JOIN projects p ON p.id = x.project_id::uuid \
    LEFT JOIN environments env ON env.id = x.environment_id::uuid \
    ORDER BY x.occurred_at DESC, x.id DESC";

fn rfc3339(at: OffsetDateTime) -> String {
    at.format(&Rfc3339).unwrap_or_default()
}

fn category_of(action: &str) -> &'static str {
    Action::parse(action).map_or("other", |a| a.category().as_str())
}

/// One event as the API shows it to `scope`.
fn event_json(row: &PgRow, scope: &Scope, with_details: bool) -> Value {
    let at: OffsetDateTime = row.get("occurred_at");
    let actor_id: Option<i64> = row.get("actor_id");
    let action: String = row.get("action");
    let project_id: Option<String> = row.get("project_id");
    let environment_id: Option<String> = row.get("environment_id");
    let shows_client = scope.shows_client(actor_id);
    let details: Option<Value> = if with_details {
        row.get("details")
    } else {
        None
    };
    let mut out = json!({
        "id": row.get::<i64, _>("id"),
        "occurred_at": rfc3339(at),
        "category": category_of(&action),
        "action": action,
        "outcome": row.get::<String, _>("outcome"),
        "actor": {
            "type": row.get::<String, _>("actor_type"),
            "id": actor_id,
            "display": row.get::<Option<String>, _>("actor_display"),
            "current": row.get::<Option<String>, _>("actor_current"),
            "deleted": row.get::<bool, _>("actor_deleted"),
            "auth_method": row.get::<Option<String>, _>("auth_method"),
            "credential_id": if shows_client { row.get::<Option<i64>, _>("credential_id") } else { None },
        },
        "client": if shows_client {
            json!({
                "ip": row.get::<Option<String>, _>("client_ip"),
                "user_agent": row.get::<Option<String>, _>("user_agent"),
            })
        } else {
            Value::Null
        },
        "target": {
            "type": row.get::<Option<String>, _>("target_type"),
            "id": row.get::<Option<String>, _>("target_id"),
        },
        "project": project_id.map(|id| json!({ "id": id, "name": row.get::<Option<String>, _>("project_name") })),
        "environment": environment_id.map(|id| json!({ "id": id, "name": row.get::<Option<String>, _>("environment_name") })),
        "has_details": row.get::<bool, _>("has_details"),
    });
    if with_details && let Value::Object(m) = &mut out {
        m.insert("details".into(), details.unwrap_or(Value::Null));
    }
    out
}

async fn timed_tx(
    db: &sqlx::PgPool,
    timeout: &str,
) -> Result<sqlx::Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = db.begin().await?;
    sqlx::query(&format!("SET LOCAL statement_timeout = '{timeout}'"))
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

// ---------------------------------------------------------------------------
// Search and details
// ---------------------------------------------------------------------------

async fn search(
    State(state): State<AppState>,
    ctx: AuthContext,
    client: ClientInfo,
    Query(raw): Query<RawFilters>,
) -> Result<Json<Value>, ApiError> {
    let (_, scope) = resolve_scope(
        &state,
        &ctx,
        &client,
        raw.project_id.as_deref(),
        Action::AuditSearch,
    )
    .await?;
    let filters = Filters::parse(&raw)?;
    let _slot = search_slot().await?;
    let limit = raw.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let cursor = raw.cursor.as_deref().map(decode_cursor).transpose()?;

    let mut qb: QueryBuilder<'_, Postgres> = QueryBuilder::new("WITH page AS (SELECT ");
    qb.push(COLUMNS)
        .push(", e.details IS NOT NULL AS has_details FROM audit_events e");
    filters.push_where(&mut qb, &scope);
    if let Some((at, id)) = cursor {
        qb.push(" AND (e.occurred_at, e.id) < (")
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    qb.push(" ORDER BY e.occurred_at DESC, e.id DESC LIMIT ")
        .push_bind(limit.saturating_add(1))
        .push(") ")
        .push(ENRICH);

    let mut tx = timed_tx(&state.db, QUERY_TIMEOUT)
        .await
        .map_err(internal("Failed to begin the audit search"))?;
    let mut rows = qb
        .build()
        .fetch_all(&mut *tx)
        .await
        .map_err(internal("Audit search failed"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to end the audit search"))?;

    let more = i64::try_from(rows.len()).unwrap_or(i64::MAX) > limit;
    rows.truncate(usize::try_from(limit).unwrap_or(0));
    let next_cursor = if more {
        rows.last()
            .map(|r| encode_cursor(r.get("occurred_at"), r.get("id")))
    } else {
        None
    };
    let events: Vec<Value> = rows.iter().map(|r| event_json(r, &scope, false)).collect();
    Ok(Json(json!({
        "events": events,
        "next_cursor": next_cursor,
        "scope": if scope.project.is_some() { "project" } else { "workspace" },
    })))
}

#[derive(Debug, Deserialize)]
struct DetailQuery {
    project_id: Option<String>,
}

async fn detail(
    State(state): State<AppState>,
    ctx: AuthContext,
    client: ClientInfo,
    Path(id): Path<i64>,
    Query(q): Query<DetailQuery>,
) -> Result<Json<Value>, ApiError> {
    let (_, scope) = resolve_scope(
        &state,
        &ctx,
        &client,
        q.project_id.as_deref(),
        Action::AuditSearch,
    )
    .await?;
    let _slot = search_slot().await?;
    let mut qb: QueryBuilder<'_, Postgres> = QueryBuilder::new("WITH page AS (SELECT ");
    qb.push(COLUMNS).push(
        ", e.details IS NOT NULL AS has_details, e.details FROM audit_events e WHERE e.id = ",
    );
    qb.push_bind(id);
    if let Some(p) = &scope.project {
        qb.push(" AND e.project_id = ").push_bind(p).push("::uuid");
    }
    qb.push(") ").push(ENRICH);
    let mut tx = timed_tx(&state.db, QUERY_TIMEOUT)
        .await
        .map_err(internal("Failed to begin the audit read"))?;
    let row = qb
        .build()
        .fetch_optional(&mut *tx)
        .await
        .map_err(internal("Audit event read failed"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to end the audit read"))?;
    let row = row.ok_or_else(|| fail(StatusCode::NOT_FOUND, "Event not found.", "not_found"))?;
    Ok(Json(event_json(&row, &scope, true)))
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Csv,
    JsonLines,
}

impl Format {
    fn parse(raw: Option<&str>) -> Result<Self, ApiError> {
        match raw.unwrap_or("csv") {
            "csv" => Ok(Format::Csv),
            "ndjson" | "jsonl" | "json" => Ok(Format::JsonLines),
            _ => Err(bad("format must be csv or ndjson.", "invalid_format")),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::JsonLines => "ndjson",
        }
    }
}

const CSV_HEADER: [&str; 17] = [
    "id",
    "occurred_at",
    "category",
    "action",
    "outcome",
    "actor_type",
    "actor_id",
    "actor_display",
    "auth_method",
    "credential_id",
    "client_ip",
    "user_agent",
    "target_type",
    "target_id",
    "project_id",
    "environment_id",
    "details",
];

/// Characters a spreadsheet may read as the start of a formula: `=`, `+`,
/// `-`, `@`, tab, carriage return, line feed, and the fullwidth `＝ ＋ － ＠`
/// (some spreadsheets fold them to their ASCII forms).
const FORMULA_START: [char; 11] = [
    '=', '+', '-', '@', '\t', '\r', '\n', '\u{FF1D}', '\u{FF0B}', '\u{FF0D}', '\u{FF20}',
];

/// Whether a spreadsheet could evaluate `value`: its first character, after
/// any leading whitespace (spaces, no-break spaces, ideographic spaces;
/// some importers trim them), starts a formula.
fn is_formula(value: &str) -> bool {
    value
        .chars()
        .find(|c| !(c.is_whitespace() && !FORMULA_START.contains(c)))
        .is_some_and(|c| FORMULA_START.contains(&c))
}

/// One CSV field, always quoted (RFC 4180). A value a spreadsheet would
/// evaluate ([`is_formula`]) is prefixed with `'` so it stays text
/// (CWE-1236).
fn csv_field(out: &mut String, value: &str) {
    out.push('"');
    if is_formula(value) {
        out.push('\'');
    }
    for ch in value.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
}

fn csv_row(out: &mut String, fields: &[&str]) {
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        csv_field(out, f);
    }
    out.push_str("\r\n");
}

/// One exported event: the stored columns (no current names: an export is
/// the record as written), client fields withheld as in the API.
fn export_row(out: &mut String, row: &PgRow, scope: &Scope, format: Format) {
    let actor_id: Option<i64> = row.get("actor_id");
    let shows = scope.shows_client(actor_id);
    let at: OffsetDateTime = row.get("occurred_at");
    let action: String = row.get("action");
    let opt = |name: &str| row.get::<Option<String>, _>(name);
    let client_ip = if shows { opt("client_ip") } else { None };
    let user_agent = if shows { opt("user_agent") } else { None };
    let credential_id = if shows {
        row.get::<Option<i64>, _>("credential_id")
    } else {
        None
    };
    let details: Option<Value> = row.get("details");
    match format {
        Format::JsonLines => {
            let line = json!({
                "id": row.get::<i64, _>("id"),
                "occurred_at": rfc3339(at),
                "category": category_of(&action),
                "action": action,
                "outcome": row.get::<String, _>("outcome"),
                "actor_type": row.get::<String, _>("actor_type"),
                "actor_id": actor_id,
                "actor_display": opt("actor_display"),
                "auth_method": opt("auth_method"),
                "credential_id": credential_id,
                "client_ip": client_ip,
                "user_agent": user_agent,
                "target_type": opt("target_type"),
                "target_id": opt("target_id"),
                "project_id": opt("project_id"),
                "environment_id": opt("environment_id"),
                "details": details,
            });
            out.push_str(&line.to_string());
            out.push('\n');
        }
        Format::Csv => {
            let id = row.get::<i64, _>("id").to_string();
            let actor = actor_id.map(|a| a.to_string()).unwrap_or_default();
            let credential = credential_id.map(|c| c.to_string()).unwrap_or_default();
            let details = details.map(|d| d.to_string()).unwrap_or_default();
            let at = rfc3339(at);
            let outcome: String = row.get("outcome");
            let actor_type: String = row.get("actor_type");
            let text = |name: &str| opt(name).unwrap_or_default();
            let (display, method, target_type, target_id, project, environment) = (
                text("actor_display"),
                text("auth_method"),
                text("target_type"),
                text("target_id"),
                text("project_id"),
                text("environment_id"),
            );
            let fields = [
                id.as_str(),
                at.as_str(),
                category_of(&action),
                action.as_str(),
                outcome.as_str(),
                actor_type.as_str(),
                actor.as_str(),
                display.as_str(),
                method.as_str(),
                credential.as_str(),
                client_ip.as_deref().unwrap_or(""),
                user_agent.as_deref().unwrap_or(""),
                target_type.as_str(),
                target_id.as_str(),
                project.as_str(),
                environment.as_str(),
                details.as_str(),
            ];
            csv_row(out, &fields);
        }
    }
}

/// One export batch: oldest first, after `cursor`.
async fn export_batch(
    db: &sqlx::PgPool,
    filters: &Filters,
    scope: &Scope,
    cursor: Option<(OffsetDateTime, i64)>,
) -> Result<Vec<PgRow>, sqlx::Error> {
    let mut qb: QueryBuilder<'_, Postgres> = QueryBuilder::new("SELECT ");
    qb.push(COLUMNS).push(", e.details FROM audit_events e");
    filters.push_where(&mut qb, scope);
    if let Some((at, id)) = cursor {
        qb.push(" AND (e.occurred_at, e.id) > (")
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    qb.push(" ORDER BY e.occurred_at, e.id LIMIT ")
        .push_bind(EXPORT_BATCH);
    let mut tx = timed_tx(db, QUERY_TIMEOUT).await?;
    let rows = qb.build().fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows)
}

async fn export(
    State(state): State<AppState>,
    ctx: AuthContext,
    client: ClientInfo,
    Query(raw): Query<RawFilters>,
) -> Result<Response, ApiError> {
    // Subscribe before the access check: a revocation committed after the
    // check publishes its signal after this point, so the export sees it.
    let signals = state.flag_tx.subscribe();
    let (claims, scope) = resolve_scope(
        &state,
        &ctx,
        &client,
        raw.project_id.as_deref(),
        Action::AuditExport,
    )
    .await?;
    let credential = crate::auth::credential_of(&ctx).ok_or_else(|| Refusal::SignIn.error())?;
    let format = Format::parse(raw.format.as_deref())?;
    let mut filters = Filters::parse(&raw)?;
    let from = filters
        .from
        .ok_or_else(|| bad("An export needs a start date (from).", "range_required"))?;
    let horizon = export_horizon(&state.db)
        .await
        .map_err(internal("Failed to read the export horizon"))?;
    let to = filters.to.map_or(horizon, |t| t.min(horizon));
    if from >= to {
        return Err(bad(
            "An export ends at least a minute ago, and before any change still being written: choose an earlier start (from).",
            "invalid_date",
        ));
    }
    filters.to = Some(to);
    let span = to.unix_timestamp().saturating_sub(from.unix_timestamp());
    if span > EXPORT_MAX_DAYS.saturating_mul(86_400) {
        return Err(bad(
            &format!(
                "An export covers at most {EXPORT_MAX_DAYS} days. Export the period in parts."
            ),
            "range_too_long",
        ));
    }

    // One export per caller, then a slot, both before the size check (the
    // expensive part, review M1).
    let exporter = ExporterGuard::try_new(scope.caller).ok_or_else(|| {
        fail(
            StatusCode::TOO_MANY_REQUESTS,
            "You already have an export running. Wait for it to finish, then try again.",
            "export_busy",
        )
    })?;
    let permit = EXPORTS.try_acquire().map_err(|_| {
        fail(
            StatusCode::TOO_MANY_REQUESTS,
            "Other exports are running. Try again in a minute.",
            "export_busy",
        )
    })?;

    // Size, before a byte is sent: at most EXPORT_MAX_ROWS + 1 index
    // entries are visited.
    let mut qb: QueryBuilder<'_, Postgres> =
        QueryBuilder::new("SELECT count(*) FROM (SELECT 1 FROM audit_events e");
    filters.push_where(&mut qb, &scope);
    qb.push(" LIMIT ")
        .push_bind(EXPORT_MAX_ROWS.saturating_add(1))
        .push(") s");
    let mut tx = timed_tx(&state.db, COUNT_TIMEOUT)
        .await
        .map_err(internal("Failed to begin the export"))?;
    let rows: i64 = qb
        .build_query_scalar()
        .fetch_one(&mut *tx)
        .await
        .map_err(internal("Failed to size the export"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to size the export"))?;
    if rows > EXPORT_MAX_ROWS {
        return Err(bad(
            &format!(
                "This export would contain more than {EXPORT_MAX_ROWS} events. Narrow the date range or add a filter."
            ),
            "export_too_large",
        ));
    }

    // The export is itself an audit event, committed before streaming.
    let actor = audit::Actor::from_ctx(&ctx, &claims);
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(internal("Failed to record the export"))?;
    audit::record_at(
        &mut conn,
        audit::Event {
            action: Action::AuditExport,
            outcome: Outcome::Success,
            actor: &actor,
            client: &client,
            target_type: None,
            target_id: None,
            details: Some(json!({
                "format": format.as_str(),
                "rows": rows,
                "from": rfc3339(from),
                "to": rfc3339(to),
                "filters": {
                    "category": raw.category,
                    "action": raw.action,
                    "outcome": raw.outcome,
                    "actor_id": raw.actor_id,
                    "actor_type": raw.actor_type,
                    "environment_id": raw.environment_id,
                    "target_type": raw.target_type,
                    "target_id": raw.target_id,
                    "q": raw.q,
                },
            })),
        },
        scope
            .project
            .as_deref()
            .map_or_else(audit::Place::default, audit::Place::project),
    )
    .await
    .map_err(internal("Failed to record the export"))?;
    drop(conn);
    info!(
        user_id = claims.user_id,
        rows,
        format = format.as_str(),
        "Audit export started"
    );

    // A producer task reads batches and hands them over a channel of two
    // chunks (bounded memory). It owns the slot: a client that stops reading
    // for EXPORT_STALL, or an export past EXPORT_DEADLINE, ends it and frees
    // the slot (review M2).
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(2);
    tokio::spawn(produce_export(
        ExportJob {
            db: state.db.clone(),
            filters,
            scope,
            format,
            expected: rows,
            credential,
            recheck: state.sse_limits.session_recheck(),
            signals,
            actor,
            client,
        },
        Slot {
            _exporter: exporter,
            _permit: permit,
        },
        tx,
    ));
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);

    let (content_type, ext) = match format {
        Format::Csv => ("text/csv; charset=utf-8", "csv"),
        Format::JsonLines => ("application/x-ndjson", "ndjson"),
    };
    let day = |t: OffsetDateTime| t.date().to_string();
    let disposition = format!(
        "attachment; filename=\"checkgate-audit-{}-{}.{ext}\"",
        day(from),
        day(to)
    );
    let mut response = Body::from_stream(stream).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    // Where this export ends: the next one starts here.
    if let Ok(v) = HeaderValue::from_str(&rfc3339(to)) {
        headers.insert(header::HeaderName::from_static("x-checkgate-export-to"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// The latest end an export may have now, on the database's clock (review
/// M8-2): [`EXPORT_SETTLE`] before now, and never after the start of a
/// transaction still open in this database. An event is stamped with its
/// transaction's start time (`occurred_at DEFAULT NOW()`) and becomes
/// visible at commit, so every event before this horizon has committed (or
/// never will): an export ending here is final, and the next one (`from` =
/// this `to`) misses nothing, however long a transaction stays open.
///
/// Assumes every server connects with one database role (or a role that may
/// read `pg_stat_activity.xact_start` of the others, such as a member of
/// `pg_read_all_stats`): another role's transactions show no start time and
/// cannot hold the horizon back. Prepared (two-phase) transactions are not
/// counted; Checkgate uses none.
///
/// Only Checkgate's own transactions count (M8 review M3): those whose
/// `application_name` is this connection's (`checkgate` unless the
/// operator's `DATABASE_URL` names one), so an idle `psql` or reporting
/// session cannot hold exports back. And no transaction holds the end back
/// more than [`HORIZON_MAX_HOLD`]: an event of a Checkgate transaction open
/// longer than that may be missed by the next window (logged as a warning
/// when it happens).
// GREATEST ignores NULLs in PostgreSQL: with no transaction open (`oldest`
// NULL) the cap alone must not become the horizon, hence the CASE.
const HORIZON_SQL: &str = "SELECT CASE WHEN o.oldest IS NULL THEN NOW() - make_interval(secs => $1) \
            ELSE LEAST(NOW() - make_interval(secs => $1), \
                       GREATEST(o.oldest, NOW() - make_interval(secs => $2))) END, \
            o.oldest IS NOT NULL AND o.oldest < NOW() - make_interval(secs => $2) \
       FROM (SELECT min(a.xact_start) AS oldest FROM pg_stat_activity a \
              WHERE a.datname = current_database() AND a.backend_type = 'client backend' \
                AND a.application_name = current_setting('application_name') \
                AND a.pid <> pg_backend_pid() AND a.xact_start IS NOT NULL) o";

/// Longest an open transaction holds back the end of an export (M8 review
/// M3): bounded, so a stuck transaction cannot stall every export.
const HORIZON_MAX_HOLD: std::time::Duration = std::time::Duration::from_secs(15 * 60);

async fn export_horizon(db: &sqlx::PgPool) -> Result<OffsetDateTime, sqlx::Error> {
    let (horizon, capped): (OffsetDateTime, bool) = sqlx::query_as(HORIZON_SQL)
        .bind(EXPORT_SETTLE.as_seconds_f64())
        .bind(HORIZON_MAX_HOLD.as_secs_f64())
        .fetch_one(db)
        .await?;
    if capped {
        warn!(
            max_hold_secs = HORIZON_MAX_HOLD.as_secs(),
            "Audit export: a Checkgate database transaction has been open longer than the export \
             window waits for; events it writes may be missed by incremental exports"
        );
    }
    Ok(horizon)
}

/// Callers with an export running on this instance (review M8-4).
static EXPORTERS: std::sync::Mutex<std::collections::BTreeSet<i64>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// A caller's one running export on this instance; released on drop.
struct ExporterGuard(i64);

impl ExporterGuard {
    fn try_new(caller: i64) -> Option<Self> {
        // Only inserts and removes run under the lock, neither panics: a
        // poisoned set is still accurate. The lock is released before a
        // guard exists: dropping one takes it again.
        let inserted = EXPORTERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(caller);
        inserted.then(|| Self(caller))
    }
}

impl Drop for ExporterGuard {
    fn drop(&mut self) {
        EXPORTERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// What a running export holds until it ends: its caller's turn and one of
/// the [`EXPORT_CONCURRENCY`] slots.
struct Slot {
    _exporter: ExporterGuard,
    _permit: tokio::sync::SemaphorePermit<'static>,
}

struct ExportJob {
    db: sqlx::PgPool,
    filters: Filters,
    scope: Scope,
    format: Format,
    /// Rows counted before the first byte.
    expected: i64,
    /// The credential the export was started with, re-checked while it runs.
    credential: crate::auth::Credential,
    /// Longest time between two checks (`SSE_SESSION_RECHECK_SECS`).
    recheck: std::time::Duration,
    /// Revocations published by any instance (Redis), subscribed before the
    /// first check.
    signals: tokio::sync::broadcast::Receiver<std::sync::Arc<crate::sync::SyncEvent>>,
    /// Who started it, for the event recording an early end.
    actor: audit::Actor,
    client: ClientInfo,
}

impl ExportJob {
    /// Records why the export ended early (an `audit.export` event of its
    /// own; the start was recorded before the first byte).
    async fn record_end(&self, outcome: Outcome, reason: &str, sent: i64) {
        audit::record_attempt_at(
            &self.db,
            audit::Event {
                action: Action::AuditExport,
                outcome,
                actor: &self.actor,
                client: &self.client,
                target_type: None,
                target_id: None,
                details: Some(json!({ "reason": reason, "rows_sent": sent })),
            },
            self.scope
                .project
                .as_deref()
                .map_or_else(audit::Place::default, audit::Place::project),
        )
        .await;
    }
}

/// Most queued signals read before a check: past it, check anyway.
const SIGNALS_MAX: usize = 4096;

/// Whether a signal since the last call concerns `caller`: their access to
/// a project ended, or one of their credentials or group memberships
/// changed. A lost signal (lagged receiver) counts as one.
fn signalled(
    signals: &mut tokio::sync::broadcast::Receiver<std::sync::Arc<crate::sync::SyncEvent>>,
    caller: i64,
) -> bool {
    use crate::sync::EventKind;
    use tokio::sync::broadcast::error::TryRecvError;
    let mut hit = false;
    for _ in 0..SIGNALS_MAX {
        match signals.try_recv() {
            Ok(event) => {
                hit |= match event.kind {
                    EventKind::RecheckAccess => event.recheck_user_ids.contains(&caller),
                    EventKind::RevokeMember => event
                        .revocation
                        .as_ref()
                        .is_some_and(|r| r.user_id == caller),
                    EventKind::Upsert
                    | EventKind::Delete
                    | EventKind::Resync
                    | EventKind::Other => false,
                };
            }
            Err(TryRecvError::Lagged(_)) => hit = true,
            Err(TryRecvError::Empty | TryRecvError::Closed) => return hit,
        }
    }
    true
}

/// The outcome of re-checking a running export's caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Allowed,
    /// The credential ended, the account is gone or disabled, or the scope
    /// would now be refused or narrowed (an administrator demoted).
    Ended,
    /// The check could not complete: the export ends too (fail closed; a
    /// new export is a cheap retry).
    Unknown,
}

/// Longest a re-check may take.
const RECHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Re-runs the request's authorization for the caller as they are now: the
/// credential and account ([`crate::auth::current_claims`]), then
/// [`scope_for`] with the current role, the same rule the request passed.
async fn recheck(job: &ExportJob) -> Access {
    let check = async {
        let claims = match crate::auth::current_claims(&job.db, &job.credential).await {
            Ok(Some(claims)) => claims,
            Ok(None) => return Access::Ended,
            Err(e) => {
                warn!(error = %e, "Audit export access check failed");
                return Access::Unknown;
            }
        };
        match scope_for(&job.db, &claims, job.scope.project.as_deref()).await {
            // A demoted administrator would now see less: end it. A
            // promotion changes nothing (the export keeps its narrower view).
            Ok(now) if now.admin || !job.scope.admin => Access::Allowed,
            Ok(_) => Access::Ended,
            Err(Refusal::Unavailable) => Access::Unknown,
            Err(
                Refusal::SignIn | Refusal::ProjectRequired | Refusal::NotFound | Refusal::Forbidden,
            ) => Access::Ended,
        }
    };
    tokio::time::timeout(RECHECK_TIMEOUT, check)
        .await
        .unwrap_or(Access::Unknown)
}

/// Streams an export into `tx`, batch by batch, holding `slot` until done.
/// Before a batch, at most every `job.recheck` and at once on a signal for
/// the caller, the caller's access is checked again; when it has ended the
/// body ends abnormally (review M8-1).
async fn produce_export(
    mut job: ExportJob,
    slot: Slot,
    tx: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
) {
    // Dropped before `tx`: the slot is free by the time the client sees the
    // end of the body.
    let _slot = slot;
    let started = std::time::Instant::now();
    // The first check runs before the first batch (M8 review L3): a
    // revocation between authentication and the subscription is caught.
    let mut checked: Option<std::time::Instant> = None;
    let send = |chunk: Result<Bytes, std::io::Error>| {
        let tx = tx.clone();
        async move { tx.send_timeout(chunk, EXPORT_STALL).await.is_ok() }
    };
    let abort = |why: &'static str| std::io::Error::other(why);
    let mut buf = String::new();
    if job.format == Format::Csv {
        csv_row(&mut buf, &CSV_HEADER);
        if !send(Ok(Bytes::from(std::mem::take(&mut buf)))).await {
            warn!("Audit export abandoned by the client");
            return;
        }
    }
    let mut cursor = None;
    let mut sent: i64 = 0;
    loop {
        if started.elapsed() > EXPORT_DEADLINE {
            warn!(sent, "Audit export stopped at its deadline");
            job.record_end(Outcome::Failure, "deadline", sent).await;
            let _sent = send(Err(abort("audit export deadline reached"))).await;
            return;
        }
        if signalled(&mut job.signals, job.scope.caller)
            || checked.is_none_or(|c| c.elapsed() >= job.recheck)
        {
            match recheck(&job).await {
                Access::Allowed => checked = Some(std::time::Instant::now()),
                Access::Ended => {
                    warn!(
                        user_id = job.scope.caller,
                        sent, "Audit export stopped: the caller's access ended"
                    );
                    job.record_end(Outcome::Denied, "access_ended", sent).await;
                    let _sent = send(Err(abort("audit export access ended"))).await;
                    return;
                }
                Access::Unknown => {
                    warn!(
                        user_id = job.scope.caller,
                        sent, "Audit export stopped: its access could not be checked"
                    );
                    job.record_end(Outcome::Failure, "access_check_failed", sent)
                        .await;
                    let _sent = send(Err(abort("audit export access check failed"))).await;
                    return;
                }
            }
        }
        let batch = match export_batch(&job.db, &job.filters, &job.scope, cursor).await {
            Ok(batch) => batch,
            Err(e) => {
                // The status is already sent: end the body abnormally so the
                // client sees an incomplete download, not a short one.
                error!(error = %e, sent, "Audit export failed mid-stream");
                job.record_end(Outcome::Failure, "query_failed", sent).await;
                let _sent = send(Err(abort("audit export failed"))).await;
                return;
            }
        };
        for row in &batch {
            export_row(&mut buf, row, &job.scope, job.format);
        }
        let n = i64::try_from(batch.len()).unwrap_or(i64::MAX);
        let next = sent.saturating_add(n);
        cursor = batch.last().map(|r| (r.get("occurred_at"), r.get("id")));
        drop(batch);
        if next > EXPORT_MAX_ROWS {
            // More than were counted arrived meanwhile: fail rather than end
            // short without saying so.
            warn!(
                sent = next,
                expected = job.expected,
                "Audit export grew past its limit"
            );
            job.record_end(Outcome::Failure, "row_limit", sent).await;
            let _sent = send(Err(abort("audit export exceeded its row limit"))).await;
            return;
        }
        if !buf.is_empty() && !send(Ok(Bytes::from(std::mem::take(&mut buf)))).await {
            warn!(sent, "Audit export abandoned or stalled by the client");
            return;
        }
        sent = next;
        if n < EXPORT_BATCH {
            info!(
                sent,
                elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "Audit export finished"
            );
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

async fn settings_json(state: &AppState, claims: &SessionClaims) -> Result<Value, ApiError> {
    let config = audit_retention::installed();
    let (days, source) = audit_retention::effective_days(&state.db, config)
        .await
        .map_err(internal("Failed to read the audit retention setting"))?;
    let last = audit_retention::last_run(&state.db)
        .await
        .map_err(internal("Failed to read the audit retention setting"))?;
    let admin = authz::is_workspace_admin(claims);
    let managed = audit_retention::is_operator_managed(&state.db)
        .await
        .map_err(internal("Failed to read the audit retention setting"))?;
    // Administrators see a shorter period waiting for approval (M7).
    let pending = if admin {
        admin_grants::pending_retention(&state.db)
            .await
            .map_err(internal("Failed to read the pending retention request"))?
    } else {
        None
    };
    let categories: Vec<Value> = Category::ALL
        .iter()
        .map(|c| json!({ "id": c.as_str(), "actions": c.actions() }))
        .collect();
    Ok(json!({
        "retention_days": days,
        "source": source.as_str(),
        "editable": admin && source != Source::Operator && !managed,
        "reduction_needs_approval": true,
        "pending_reduction": pending,
        "min_days": MIN_WORKSPACE_DAYS,
        "max_days": MAX_DAYS,
        "last_purge_at": last.map(rfc3339),
        "workspace_access": admin,
        "page_limit": MAX_LIMIT,
        "export_max_days": EXPORT_MAX_DAYS,
        "export_max_rows": EXPORT_MAX_ROWS,
        "categories": categories,
    }))
}

async fn get_settings(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Value>, ApiError> {
    let claims = get_session_claims(&ctx).ok_or_else(|| {
        fail(
            StatusCode::FORBIDDEN,
            "Sign in to read the audit log.",
            "forbidden",
        )
    })?;
    Ok(Json(settings_json(&state, &claims).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsInput {
    /// Days, or `null` to keep events forever.
    retention_days: Option<u32>,
}

async fn put_settings(
    State(state): State<AppState>,
    ctx: AuthContext,
    client: ClientInfo,
    Json(input): Json<SettingsInput>,
) -> Result<Response, ApiError> {
    let (claims, _) = crate::identity::policy::require_recent_admin_for(
        &state,
        &ctx,
        "the audit retention period",
    )
    .await?;
    // This instance pinned, or another running one (review M8, F7).
    if audit_retention::is_operator_managed(&state.db)
        .await
        .map_err(internal("Failed to read the retention setting"))?
    {
        return Err(fail(
            StatusCode::CONFLICT,
            "The server operator sets the retention period (CHECKGATE_AUDIT_RETENTION_DAYS); it cannot be changed here.",
            "operator_managed",
        ));
    }
    if let Some(days) = input.retention_days
        && !(MIN_WORKSPACE_DAYS..=MAX_DAYS).contains(&days)
    {
        return Err(bad(
            &format!("Keep events for {MIN_WORKSPACE_DAYS} to {MAX_DAYS} days, or forever."),
            "invalid_retention",
        ));
    }
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    // Serializes concurrent changes and approvals on every instance: the
    // second waits and sees the first's value as its "before".
    audit_retention::lock_setting(&mut tx)
        .await
        .map_err(internal("Failed to lock the retention setting"))?;
    let before = audit_retention::workspace_days(&mut *tx)
        .await
        .map_err(internal("Failed to read the retention setting"))?;
    let actor = audit::Actor::from_ctx(&ctx, &claims);
    let record = |action: Action, details: Value| audit::Event {
        action,
        outcome: Outcome::Success,
        actor: &actor,
        client: &client,
        target_type: Some("workspace"),
        target_id: None,
        details: Some(details),
    };
    let superseded = |id: i64| {
        json!({ "request_id": id, "kind": "audit_retention",
                "outcome": "cancelled", "reason": "superseded" })
    };

    // A shorter period waits for a second administrator (M7): it is filed
    // as a request, and the approval writes it.
    if let Some(days) = input.retention_days
        && audit_retention::is_reduction(before, input.retention_days)
    {
        let filed = admin_grants::file_retention(&mut tx, &claims, days).await?;
        for old in &filed.expired {
            audit::record(
                &mut tx,
                record(
                    Action::AdminGrantReject,
                    json!({ "request_id": old, "kind": "audit_retention",
                            "outcome": "cancelled", "reason": "expired" }),
                ),
            )
            .await
            .map_err(internal("Failed to audit the retention request"))?;
        }
        if let Some(old) = filed.superseded {
            audit::record(&mut tx, record(Action::AdminGrantReject, superseded(old)))
                .await
                .map_err(internal("Failed to audit the retention request"))?;
        }
        if filed.created {
            audit::record(
                &mut tx,
                record(
                    Action::AdminGrantRequest,
                    json!({ "request_id": filed.id, "kind": "audit_retention",
                            "retention_days": days, "before": before }),
                ),
            )
            .await
            .map_err(internal("Failed to audit the retention request"))?;
        }
        tx.commit()
            .await
            .map_err(internal("Failed to commit the retention request"))?;
        if filed.created {
            info!(
                user_id = claims.user_id,
                request_id = filed.id,
                days,
                "Shorter audit retention requested; waiting for a second administrator"
            );
        }
        let mut body = settings_json(&state, &claims).await?;
        if let Some(map) = body.as_object_mut() {
            map.insert(
                "retention_request".into(),
                json!({
                    "id": filed.id, "kind": "audit_retention", "status": "pending",
                    "retention_days": days,
                    "message": "Another workspace administrator must approve a shorter retention period.",
                }),
            );
        }
        return Ok((StatusCode::ACCEPTED, Json(body)).into_response());
    }

    // A longer period, or forever: at once, as in M6.
    if before != input.retention_days {
        audit_retention::write_workspace_days(&mut tx, input.retention_days)
            .await
            .map_err(internal("Failed to save the retention setting"))?;
        // A pending request for a shorter period was based on the old value.
        if let Some(old) = admin_grants::cancel_pending_retention(&mut tx, claims.user_id)
            .await
            .map_err(internal("Failed to cancel the pending retention request"))?
        {
            audit::record(&mut tx, record(Action::AdminGrantReject, superseded(old)))
                .await
                .map_err(internal("Failed to audit the retention change"))?;
        }
        audit::record(
            &mut tx,
            record(
                Action::AuditRetentionUpdate,
                json!({ "before": before, "after": input.retention_days }),
            ),
        )
        .await
        .map_err(internal("Failed to audit the retention change"))?;
    }
    tx.commit()
        .await
        .map_err(internal("Failed to commit the retention change"))?;
    if before != input.retention_days {
        warn!(
            user_id = claims.user_id,
            before = ?before,
            after = ?input.retention_days,
            "Audit retention period changed"
        );
    }
    Ok(Json(settings_json(&state, &claims).await?).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quotes_and_defuses_formulas() {
        let mut out = String::new();
        csv_row(
            &mut out,
            &[
                "plain",
                "=HYPERLINK(\"x\")",
                "+1",
                "-2",
                "@SUM(A1)",
                "\tx",
                "a\"b",
                "1,2\nz",
            ],
        );
        assert_eq!(
            out,
            "\"plain\",\"'=HYPERLINK(\"\"x\"\")\",\"'+1\",\"'-2\",\"'@SUM(A1)\",\"'\tx\",\"a\"\"b\",\"1,2\nz\"\r\n"
        );
    }

    #[test]
    fn csv_defuses_formulas_behind_whitespace_and_fullwidth_signs() {
        for value in [
            "\nx",
            " =1+1",
            "\u{A0}\u{A0}+1",
            "\u{3000}@SUM(A1)",
            " \t-1",
            "\u{FF1D}1+1",
            "\u{FF0B}1",
            "\u{FF0D}1",
            "\u{FF20}SUM(A1)",
            " \u{FF1D}cmd|' /C calc'!A0",
        ] {
            let mut out = String::new();
            csv_field(&mut out, value);
            assert_eq!(out, format!("\"'{value}\""), "{value:?}");
        }
        for value in [
            "",
            "   ",
            "x=1",
            "a-b",
            "\u{3000}plain",
            "2026-12-01",
            "\u{FF1E}",
        ] {
            let mut out = String::new();
            csv_field(&mut out, value);
            assert_eq!(out, format!("\"{value}\""), "{value:?}");
        }
    }

    #[test]
    fn one_export_per_caller() {
        let first = ExporterGuard::try_new(-7).expect("a first export");
        assert!(ExporterGuard::try_new(-7).is_none(), "a second is refused");
        assert!(ExporterGuard::try_new(-7).is_none(), "and stays refused");
        let other = ExporterGuard::try_new(-8).expect("another caller");
        drop(first);
        let again = ExporterGuard::try_new(-7).expect("free once the first ends");
        drop((again, other));
        assert!(EXPORTERS.lock().unwrap().is_empty());
    }

    #[test]
    fn cursors_round_trip_and_reject_garbage() {
        let at = OffsetDateTime::from_unix_timestamp_nanos(1_765_000_000_123_456_000).unwrap();
        let c = encode_cursor(at, 42);
        assert_eq!(decode_cursor(&c).unwrap(), (at, 42));
        for bad in ["", "!!!", "bm9wZQ", &"A".repeat(100)] {
            assert!(decode_cursor(bad).is_err(), "{bad}");
        }
        let huge =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{}:1", i128::MAX));
        assert!(decode_cursor(&huge).is_err());
    }

    #[test]
    fn filters_validate() {
        let ok = RawFilters {
            category: Some("credentials".into()),
            outcome: Some("denied".into()),
            actor_type: Some("service".into()),
            from: Some("2026-12-01T00:00:00Z".into()),
            to: Some("2026-12-02T00:00:00Z".into()),
            ..RawFilters::default()
        };
        let f = Filters::parse(&ok).unwrap();
        assert!(
            f.actions
                .unwrap()
                .contains(&"admin.service_account.token.create".to_string())
        );
        for bad in [
            RawFilters {
                category: Some("nope".into()),
                ..RawFilters::default()
            },
            RawFilters {
                outcome: Some("ok".into()),
                ..RawFilters::default()
            },
            RawFilters {
                actor_type: Some("root".into()),
                ..RawFilters::default()
            },
            RawFilters {
                environment_id: Some("x' OR 1=1".into()),
                ..RawFilters::default()
            },
            RawFilters {
                from: Some("yesterday".into()),
                ..RawFilters::default()
            },
            RawFilters {
                from: Some("2026-12-02T00:00:00Z".into()),
                to: Some("2026-12-01T00:00:00Z".into()),
                ..RawFilters::default()
            },
            RawFilters {
                action: Some("a".repeat(400)),
                ..RawFilters::default()
            },
        ] {
            assert!(Filters::parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn search_text_escapes_wildcards() {
        assert_eq!(like_pattern("checkout"), "%checkout%");
        assert_eq!(like_pattern("50%_off\\x"), "%50\\%\\_off\\\\x%");
        let long = RawFilters {
            q: Some("x".repeat(101)),
            ..RawFilters::default()
        };
        assert!(Filters::parse(&long).is_err());
    }

    #[test]
    fn project_viewers_see_only_their_own_client_details() {
        let viewer = Scope {
            project: Some("p".into()),
            admin: false,
            caller: 7,
        };
        assert!(viewer.shows_client(Some(7)));
        assert!(!viewer.shows_client(Some(8)));
        assert!(!viewer.shows_client(None));
        let admin = Scope {
            admin: true,
            ..viewer
        };
        assert!(admin.shows_client(Some(8)) && admin.shows_client(None));
    }
}
