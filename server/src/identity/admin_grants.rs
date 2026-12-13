//! Two-person administrator grants (v0.3.0 M5, decision M5-3 for the M4-12
//! residual).
//!
//! Making an account a workspace administrator (creating one, or promoting
//! one), giving an administrator emergency access, and reactivating a
//! disabled administrator need two administrators: one asks (maker), another
//! approves (checker), and the approval applies the change.
//!
//! - `GET  /api/admin-grant-requests`               pending and recent requests (workspace admin)
//! - `POST /api/admin-grant-requests/{id}/approve`  approve and apply (another administrator, recent sign-in)
//! - `POST /api/admin-grant-requests/{id}/reject`   reject, or cancel one's own
//!
//! Requests are made by the existing routes: `POST /api/users` with
//! `role: "admin"` (the account is created as a member), `PATCH
//! /api/users/{id}` to `admin`, `PUT /api/users/{id}/emergency-access`
//! enabling it, and `POST /api/users/{id}/enable` for an administrator. They
//! answer `202` with the request.
//!
//! **Rules.**
//! - The approver is an enabled workspace administrator, neither the
//!   requester nor the account itself, from a dashboard session with a recent
//!   sign-in, and has been privileged without interruption since at least
//!   [`APPROVER_TENURE_HOURS`] before the request (`users.privileged_since`,
//!   kept by a database trigger on every write, so audit retention cannot
//!   affect it). A puppet administrator created for the purpose cannot approve.
//! - The database refuses every such write that a transaction did not mark
//!   approved (trigger `users_admin_grant_guard`, migration 038): no other
//!   path (a future handler, a provider sign-in, a group) can bypass this.
//! - **Bootstrap.** A workspace with a single enabled administrator has no
//!   one to approve. The operator may set `CHECKGATE_ADMIN_BOOTSTRAP=allow`:
//!   while exactly one administrator is enabled, that administrator may then
//!   make such a change directly, from a dashboard session with a recent
//!   sign-in. Each use is audited and the server warns at startup; remove the
//!   variable once a second administrator exists. First-run setup is
//!   unchanged.
//! - Requests expire after [`REQUEST_LIFETIME_DAYS`] days. The conditions are
//!   checked again at approval (the account may have changed meanwhile).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::Serialize;
use serde_json::json;
use sqlx::Row;
use time::OffsetDateTime;
use tracing::{error, info, warn};

use crate::api::account::{signal_recheck, user_actor};
use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::{AuthContext, SessionClaims};
use crate::client_ip::ClientIp;
use crate::sessions::ClientInfo;
use crate::state::AppState;

type ApiError = (StatusCode, Json<serde_json::Value>);

/// How long a request waits for a decision.
pub(crate) const REQUEST_LIFETIME_DAYS: i64 = 7;
/// An approver must have been privileged, unchanged, since this long before
/// the request (shared with the M4 administrator recovery).
pub(crate) const APPROVER_TENURE_HOURS: i64 = 24;

fn fail(status: StatusCode, msg: &str, code: &str) -> ApiError {
    (status, Json(json!({ "error": msg, "code": code })))
}

fn internal(what: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| {
        if e.as_database_error()
            .and_then(|d| d.code())
            .is_some_and(|c| c == "40P01")
        {
            warn!("{what}: deadlock with a concurrent change; answered 409");
            return fail(
                StatusCode::CONFLICT,
                "Another change happened at the same time. Try again.",
                "concurrent_change",
            );
        }
        error!(error = %e, "{what}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Internal error." })),
        )
    }
}

fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// What a request grants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GrantKind {
    /// Workspace administrator (creating one is a member plus this).
    Promote,
    /// Emergency access for an administrator.
    EmergencyAccess,
    /// Reactivating a disabled administrator or emergency administrator.
    Reactivate,
}

impl GrantKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            GrantKind::Promote => "promote",
            GrantKind::EmergencyAccess => "emergency_access",
            GrantKind::Reactivate => "reactivate",
        }
    }

    fn from_stored(s: &str) -> Option<Self> {
        match s {
            "promote" => Some(GrantKind::Promote),
            "emergency_access" => Some(GrantKind::EmergencyAccess),
            "reactivate" => Some(GrantKind::Reactivate),
            _ => None,
        }
    }

    /// The account change it makes, as audited before M5.
    fn action(self) -> Action {
        match self {
            GrantKind::Promote => Action::UserRoleUpdate,
            GrantKind::EmergencyAccess => Action::EmergencyAccess,
            GrantKind::Reactivate => Action::UserEnable,
        }
    }
}

/// The outcome of asking for a grant.
#[derive(Debug)]
pub(crate) enum Filed {
    /// Waiting for another administrator: the request's id.
    Requested(i64),
    /// Applied at once through the operator's bootstrap path. Carries what
    /// [`apply`] reported.
    Bootstrapped(Applied),
}

impl Filed {
    /// The JSON of a pending request, for `202` answers.
    pub(crate) fn request_json(&self, kind: GrantKind) -> serde_json::Value {
        match self {
            Filed::Requested(id) => json!({
                "id": id, "kind": kind.as_str(), "status": "pending",
                "message": "Another workspace administrator must approve this.",
            }),
            Filed::Bootstrapped(_) => serde_json::Value::Null,
        }
    }
}

/// What [`apply`] changed.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Applied {
    pub identities_unlinked: u64,
}

/// Checks that the (locked) account still needs and may get the grant.
async fn check_target(
    conn: &mut sqlx::PgConnection,
    target: i64,
    kind: GrantKind,
) -> Result<(), ApiError> {
    let row = sqlx::query(
        "SELECT role, disabled_at IS NOT NULL AS disabled, emergency_access, \
                password_hash IS NOT NULL AND password_hash NOT LIKE 'cg-disabled:%' AS has_password \
         FROM users WHERE id = $1",
    )
    .bind(target)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to read the account"))?
    .ok_or_else(|| fail(StatusCode::NOT_FOUND, "No such account.", "not_found"))?;
    let admin = row.get::<String, _>("role") == "admin";
    let disabled: bool = row.get("disabled");
    let emergency: bool = row.get("emergency_access");
    let has_password: bool = row.get("has_password");
    let refusal = match kind {
        GrantKind::Promote if admin => Some("This account is already a workspace administrator."),
        GrantKind::Promote if disabled => Some("This account is disabled. Reactivate it first."),
        GrantKind::EmergencyAccess if emergency => {
            Some("This administrator already has emergency access.")
        }
        GrantKind::EmergencyAccess if !admin || disabled || !has_password => {
            Some("Emergency access is for enabled workspace administrators with a password.")
        }
        GrantKind::Reactivate if !disabled => Some("This account is not disabled."),
        GrantKind::Reactivate if !(admin || emergency) => {
            Some("Only administrators need approval to be reactivated.")
        }
        _ => None,
    };
    match refusal {
        Some(msg) => Err(fail(StatusCode::CONFLICT, msg, "grant_not_applicable")),
        None => Ok(()),
    }
}

/// Makes the change, in the caller's transaction, with the account row
/// locked. The approval marker covers only these statements.
pub(crate) async fn apply(
    conn: &mut sqlx::PgConnection,
    target: i64,
    kind: GrantKind,
) -> Result<Applied, sqlx::Error> {
    sqlx::query("SELECT set_config('checkgate.admin_grant', 'approved', true)")
        .execute(&mut *conn)
        .await?;
    match kind {
        GrantKind::Promote => {
            sqlx::query("UPDATE users SET role = 'admin' WHERE id = $1")
                .bind(target)
                .execute(&mut *conn)
                .await?;
        }
        GrantKind::EmergencyAccess => {
            // Emergency administrators are exempt from the single sign-on
            // freshness rule: end the tokens it refuses now, so the grant
            // never revives them (review M2).
            crate::auth::expire_refused_tokens(conn, Some(target)).await?;
            sqlx::query("UPDATE users SET emergency_access = true WHERE id = $1")
                .bind(target)
                .execute(&mut *conn)
                .await?;
        }
        GrantKind::Reactivate => {
            // An ID token issued while the account was disabled never
            // restores external group memberships (M4).
            sqlx::query(
                "UPDATE users SET disabled_at = NULL, group_sync_not_before = NOW() WHERE id = $1",
            )
            .bind(target)
            .execute(&mut *conn)
            .await?;
        }
    }
    sqlx::query("SELECT set_config('checkgate.admin_grant', '', true)")
        .execute(&mut *conn)
        .await?;
    // M4: becoming privileged unlinks identities that one administrator's
    // invite linked (they could belong to that administrator).
    let identities_unlinked = match kind {
        GrantKind::Promote | GrantKind::EmergencyAccess => {
            super::account::unlink_invite_identities(conn, target).await?
        }
        GrantKind::Reactivate => 0,
    };
    Ok(Applied {
        identities_unlinked,
    })
}

/// Whether `approver` has been privileged, without interruption, since at
/// least [`APPROVER_TENURE_HOURS`] before `requested_at`. Reads
/// `users.privileged_since` (maintained by a trigger), never the audit log.
pub(crate) async fn tenured(
    conn: &mut sqlx::PgConnection,
    approver: i64,
    requested_at: OffsetDateTime,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar::<_, Option<bool>>(
        "SELECT privileged_since <= $2 - $3 * interval '1 hour' FROM users WHERE id = $1",
    )
    .bind(approver)
    .bind(requested_at)
    .bind(APPROVER_TENURE_HOURS)
    .fetch_optional(&mut *conn)
    .await?
    .flatten()
    .unwrap_or(false))
}

/// Asks for `kind` on `target` on behalf of `requester`, inside the caller's
/// transaction (the caller has verified it is an enabled administrator and
/// locked the target row). With another possible approver, records a
/// request; with none, applies it through the bootstrap path when the
/// operator allowed it and the caller is a recent dashboard session
/// (`recent_session`), and otherwise refuses (`409 approver_required`).
pub(crate) async fn file(
    conn: &mut sqlx::PgConnection,
    state: &AppState,
    requester: &SessionClaims,
    target: i64,
    kind: GrantKind,
    recent_session: bool,
) -> Result<Filed, ApiError> {
    check_target(conn, target, kind).await?;
    let approvers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users \
          WHERE role = 'admin' AND disabled_at IS NULL AND id <> $1 AND id <> $2",
    )
    .bind(requester.user_id)
    .bind(target)
    .fetch_one(&mut *conn)
    .await
    .map_err(internal("Failed to count administrators"))?;
    if approvers == 0 {
        // The bootstrap path is for a workspace with exactly one enabled
        // administrator (the requester): never for a change to another
        // enabled administrator (review M1).
        let enabled_admins: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL",
        )
        .fetch_one(&mut *conn)
        .await
        .map_err(internal("Failed to count administrators"))?;
        if !state.identity.cfg.admin_bootstrap || enabled_admins != 1 {
            warn!(
                target_user = target,
                kind = kind.as_str(),
                "Administrator grant refused: no second administrator"
            );
            return Err(fail(
                StatusCode::CONFLICT,
                "Another workspace administrator must approve this, and there is none. The operator can allow a single administrator to add one by starting the server with CHECKGATE_ADMIN_BOOTSTRAP=allow.",
                "approver_required",
            ));
        }
        if !recent_session {
            return Err(fail(
                StatusCode::FORBIDDEN,
                "Confirm it is you in the dashboard (a recent sign-in) to add the second administrator.",
                "reauthentication_required",
            ));
        }
        let applied = apply(conn, target, kind)
            .await
            .map_err(internal("Failed to apply the administrator grant"))?;
        warn!(
            by = requester.user_id,
            target_user = target,
            kind = kind.as_str(),
            "Administrator grant applied through CHECKGATE_ADMIN_BOOTSTRAP"
        );
        return Ok(Filed::Bootstrapped(applied));
    }
    // A request that is still pending for the same change is reused; an
    // expired one is closed first.
    sqlx::query(
        "UPDATE admin_grant_requests SET outcome = 'cancelled', decided_at = NOW() \
         WHERE user_id = $1 AND kind = $2 AND outcome IS NULL AND expires_at <= NOW()",
    )
    .bind(target)
    .bind(kind.as_str())
    .execute(&mut *conn)
    .await
    .map_err(internal("Failed to close an expired request"))?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO admin_grant_requests (user_id, kind, requested_by, expires_at) \
         VALUES ($1, $2, $3, NOW() + $4 * interval '1 day') \
         ON CONFLICT (user_id, kind) WHERE outcome IS NULL \
         DO UPDATE SET requested_by = admin_grant_requests.requested_by \
         RETURNING id",
    )
    .bind(target)
    .bind(kind.as_str())
    .bind(requester.user_id)
    .bind(REQUEST_LIFETIME_DAYS)
    .fetch_one(&mut *conn)
    .await
    .map_err(internal("Failed to record the request"))?;
    Ok(Filed::Requested(id))
}

/// Audits what [`file()`] did, in the caller's transaction.
pub(crate) async fn audit_filed(
    conn: &mut sqlx::PgConnection,
    actor: &audit::Actor,
    client: &ClientInfo,
    target: i64,
    kind: GrantKind,
    filed: &Filed,
) -> Result<(), ApiError> {
    let (action, details) = match filed {
        Filed::Requested(id) => (
            Action::AdminGrantRequest,
            json!({ "request_id": id, "kind": kind.as_str() }),
        ),
        Filed::Bootstrapped(applied) => (
            Action::AdminGrantBootstrap,
            json!({ "kind": kind.as_str(),
                    "identities_unlinked": applied.identities_unlinked }),
        ),
    };
    audit::record(
        conn,
        audit::Event {
            action,
            outcome: Outcome::Success,
            actor,
            client,
            target_type: Some("user"),
            target_id: Some(target.to_string()),
            details: Some(details),
        },
    )
    .await
    .map_err(internal("Failed to audit the administrator grant"))
}

// ── HTTP ────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct GrantRequestView {
    id: i64,
    user_id: i64,
    user_name: Option<String>,
    user_email: Option<String>,
    kind: String,
    requested_by: Option<i64>,
    requested_by_name: Option<String>,
    created_at: String,
    expires_at: String,
    /// `pending`, `approved`, `rejected`, `cancelled` or `expired`.
    status: String,
    decided_by_name: Option<String>,
    decided_at: Option<String>,
}

/// `GET /api/admin-grant-requests`: pending requests and those decided in
/// the last 30 days (at most 100). Workspace admins.
pub async fn list(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<Vec<GrantRequestView>>, ApiError> {
    crate::auth::get_session_claims(&ctx)
        .filter(crate::authz::is_workspace_admin)
        .ok_or_else(|| {
            fail(
                StatusCode::FORBIDDEN,
                "Only workspace administrators can do this.",
                "not_admin",
            )
        })?;
    let rows = sqlx::query(
        "SELECT r.id, r.user_id, u.name AS user_name, u.email AS user_email, r.kind, \
                r.requested_by, q.name AS requested_by_name, r.created_at, r.expires_at, \
                CASE WHEN r.outcome IS NOT NULL THEN r.outcome \
                     WHEN r.expires_at <= NOW() THEN 'expired' ELSE 'pending' END AS status, \
                d.name AS decided_by_name, r.decided_at \
         FROM admin_grant_requests r \
         LEFT JOIN users u ON u.id = r.user_id \
         LEFT JOIN users q ON q.id = r.requested_by \
         LEFT JOIN users d ON d.id = r.decided_by \
         WHERE r.outcome IS NULL OR r.decided_at > NOW() - interval '30 days' \
         ORDER BY (r.outcome IS NULL AND r.expires_at > NOW()) DESC, r.created_at DESC \
         LIMIT 100",
    )
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list administrator grant requests"))?;
    Ok(Json(
        rows.iter()
            .map(|r| GrantRequestView {
                id: r.get("id"),
                user_id: r.get("user_id"),
                user_name: r.get("user_name"),
                user_email: r.get("user_email"),
                kind: r.get("kind"),
                requested_by: r.get("requested_by"),
                requested_by_name: r.get("requested_by_name"),
                created_at: rfc3339(r.get("created_at")),
                expires_at: rfc3339(r.get("expires_at")),
                status: r.get("status"),
                decided_by_name: r.get("decided_by_name"),
                decided_at: r
                    .get::<Option<OffsetDateTime>, _>("decided_at")
                    .map(rfc3339),
            })
            .collect(),
    ))
}

struct LockedRequest {
    target: i64,
    kind: GrantKind,
    requested_by: Option<i64>,
    created_at: OffsetDateTime,
}

async fn lock_pending(conn: &mut sqlx::PgConnection, id: i64) -> Result<LockedRequest, ApiError> {
    let row = sqlx::query(
        "SELECT user_id, kind, requested_by, created_at, outcome, expires_at > NOW() AS live \
         FROM admin_grant_requests WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to read the request"))?
    .ok_or_else(|| fail(StatusCode::NOT_FOUND, "No such request.", "not_found"))?;
    if row.get::<Option<String>, _>("outcome").is_some() {
        return Err(fail(
            StatusCode::CONFLICT,
            "This request was already decided.",
            "already_decided",
        ));
    }
    if !row.get::<bool, _>("live") {
        return Err(fail(
            StatusCode::CONFLICT,
            "This request has expired. Ask again.",
            "expired",
        ));
    }
    let kind = GrantKind::from_stored(&row.get::<String, _>("kind")).ok_or_else(|| {
        fail(
            StatusCode::CONFLICT,
            "Unknown request kind.",
            "unknown_kind",
        )
    })?;
    Ok(LockedRequest {
        target: row.get("user_id"),
        kind,
        requested_by: row.get("requested_by"),
        created_at: row.get("created_at"),
    })
}

/// `POST /api/admin-grant-requests/{id}/approve`: another administrator (not
/// the requester, not the account), tenured, from a recent dashboard
/// session. Applies the change in the same transaction.
pub async fn approve(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let (claims, session_id) =
        super::policy::require_recent_admin_for(&state, &ctx, "administrator approvals").await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let request = lock_pending(&mut tx, id).await?;
    if claims.user_id == request.target || request.requested_by == Some(claims.user_id) {
        warn!(
            request_id = id,
            by = claims.user_id,
            "Administrator grant approval by requester or target refused"
        );
        return Err(fail(
            StatusCode::FORBIDDEN,
            "Another administrator must approve this: not the one who asked, and not the account itself.",
            "independent_approver_required",
        ));
    }
    // Lock order: approver → target (as role changes: caller → target).
    let approver: Option<String> = sqlx::query_scalar(
        "SELECT role FROM users WHERE id = $1 AND disabled_at IS NULL FOR SHARE",
    )
    .bind(claims.user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to re-check the approver"))?;
    if approver.as_deref() != Some("admin") {
        return Err(fail(
            StatusCode::FORBIDDEN,
            "Only workspace administrators can approve this.",
            "not_admin",
        ));
    }
    // The requester must still be an enabled administrator: a request from
    // someone demoted or disabled since is void (review I3).
    let requester_admin: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM users WHERE id = $1 AND role = 'admin' AND disabled_at IS NULL)",
    )
    .bind(request.requested_by)
    .fetch_one(&mut *tx)
    .await
    .map_err(internal("Failed to check the requester"))?;
    if !requester_admin {
        return Err(fail(
            StatusCode::CONFLICT,
            "Whoever asked for this is no longer an administrator. Reject it, and ask again if it is still needed.",
            "requester_not_admin",
        ));
    }
    if !tenured(&mut tx, claims.user_id, request.created_at)
        .await
        .map_err(internal("Failed to check the approver"))?
    {
        warn!(
            request_id = id,
            by = claims.user_id,
            "Administrator grant approval by a new administrator refused"
        );
        return Err(fail(
            StatusCode::FORBIDDEN,
            "Your administrator account is too new to approve this: it must have been an administrator, unchanged, for a day before the request.",
            "independent_approver_required",
        ));
    }
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
        .bind(request.target)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to lock the account"))?;
    check_target(&mut tx, request.target, request.kind).await?;
    let applied = apply(&mut tx, request.target, request.kind)
        .await
        .map_err(internal("Failed to apply the administrator grant"))?;
    sqlx::query(
        "UPDATE admin_grant_requests SET outcome = 'approved', decided_at = NOW(), decided_by = $2 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(claims.user_id)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to approve the request"))?;
    let actor = user_actor(&claims, session_id);
    for (action, details) in [
        (
            Action::AdminGrantApprove,
            json!({ "request_id": id, "kind": request.kind.as_str(),
                    "requested_by": request.requested_by }),
        ),
        (
            request.kind.action(),
            json!({ "request_id": id, "kind": request.kind.as_str(),
                    "identities_unlinked": applied.identities_unlinked }),
        ),
    ] {
        audit::record(
            &mut tx,
            audit::Event {
                action,
                outcome: Outcome::Success,
                actor: &actor,
                client: &client,
                target_type: Some("user"),
                target_id: Some(request.target.to_string()),
                details: Some(details),
            },
        )
        .await
        .map_err(internal("Failed to audit the approval"))?;
    }
    tx.commit()
        .await
        .map_err(internal("Failed to commit the approval"))?;
    info!(
        request_id = id,
        target = request.target,
        kind = request.kind.as_str(),
        by = claims.user_id,
        "Administrator grant approved"
    );
    if applied.identities_unlinked > 0 {
        signal_recheck(&state, request.target).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/admin-grant-requests/{id}/reject`: any administrator; the
/// requester's own is recorded as cancelled.
pub async fn reject(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let claims = crate::auth::get_session_claims(&ctx)
        .filter(crate::authz::is_workspace_admin)
        .ok_or_else(|| {
            fail(
                StatusCode::FORBIDDEN,
                "Only workspace administrators can do this.",
                "not_admin",
            )
        })?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let request = lock_pending(&mut tx, id).await?;
    let outcome = if request.requested_by == Some(claims.user_id) {
        "cancelled"
    } else {
        "rejected"
    };
    sqlx::query(
        "UPDATE admin_grant_requests SET outcome = $3, decided_at = NOW(), decided_by = $2 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(claims.user_id)
    .bind(outcome)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to decide the request"))?;
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::AdminGrantReject,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&ctx, &claims),
            client: &client,
            target_type: Some("user"),
            target_id: Some(request.target.to_string()),
            details: Some(json!({ "request_id": id, "kind": request.kind.as_str(),
                                  "outcome": outcome })),
        },
    )
    .await
    .map_err(internal("Failed to audit the decision"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the decision"))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Whether the request's caller is a dashboard session with a recent
/// sign-in (for the bootstrap path), without failing the request otherwise.
pub(crate) async fn is_recent_session(state: &AppState, ctx: &AuthContext) -> bool {
    super::policy::require_recent_admin_for(state, ctx, "administrators")
        .await
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip() {
        for kind in [
            GrantKind::Promote,
            GrantKind::EmergencyAccess,
            GrantKind::Reactivate,
        ] {
            assert_eq!(GrantKind::from_stored(kind.as_str()), Some(kind));
        }
        assert_eq!(GrantKind::from_stored("admin"), None);
    }
}
