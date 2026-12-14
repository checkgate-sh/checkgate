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
//!   unchanged. **Once** (M8, migration 042): the marker `admin_bootstrap` is
//!   consumed by the first use, an approved grant or two enabled
//!   administrators, and stays consumed; the operator re-arms it deliberately
//!   with `CHECKGATE_ADMIN_BOOTSTRAP_REARM` ([`startup_bootstrap`], audited).
//! - Requests expire after [`REQUEST_LIFETIME_DAYS`] days. The conditions are
//!   checked again at approval (the account may have changed meanwhile).
//!
//! **Shorter audit retention (M7).** `PUT /api/audit/settings` with a period
//! shorter than the one in force files a request of kind `audit_retention`
//! (no account; the period in `retention_days`) through [`file_retention`],
//! approved or rejected through the same routes and rules. The approval
//! writes the setting under the setting's advisory lock
//! ([`crate::audit_retention::lock_setting`]), refuses while the operator
//! pins the period, and is audited as the approval plus the setting change.
//! At most one is pending: a new request, or any direct change of the
//! period, cancels the pending one. With no second administrator the
//! request is refused (`409 approver_required`): the operator sets the
//! period instead (`CHECKGATE_AUDIT_RETENTION_DAYS`); the bootstrap variable
//! does not apply to it.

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

/// Longest accepted `CHECKGATE_ADMIN_BOOTSTRAP_REARM` value.
pub(crate) const REARM_MAX_LEN: usize = 256;

/// `(consumed_at, consumed_reason, rearm_token_hash)` of the marker row.
type MarkerRow = (Option<OffsetDateTime>, Option<String>, Option<Vec<u8>>);

/// What [`startup_bootstrap`] found or did, for the startup log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BootstrapAtStartup {
    /// The one-time bootstrap is still available.
    Available,
    /// It is consumed (used, or two administrators were seen).
    Consumed,
    /// The operator's re-arm value was applied now: available again.
    Rearmed,
    /// The re-arm value was applied by an earlier start: nothing changed.
    RearmAlreadyApplied,
    /// Re-arm refused: two or more enabled administrators (audited).
    RearmRefused,
}

/// At startup (M8): marks the one-time bootstrap consumed once two enabled
/// administrators exist, and applies the operator's re-arm
/// (`CHECKGATE_ADMIN_BOOTSTRAP_REARM`) once per distinct value, only while at
/// most one administrator is enabled. A re-arm is audited (operator actor),
/// a refused one too. Replicas starting together serialize on the marker
/// row, so a value re-arms once.
pub(crate) async fn startup_bootstrap(
    db: &sqlx::PgPool,
    rearm: Option<&str>,
) -> Result<BootstrapAtStartup, sqlx::Error> {
    use sha2::{Digest as _, Sha256};
    let mut tx = db.begin().await?;
    let row: Option<MarkerRow> = sqlx::query_as(
        "SELECT consumed_at, consumed_reason, rearm_token_hash FROM admin_bootstrap \
         WHERE id FOR UPDATE",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some((consumed_at, consumed_reason, stored_hash)) = row else {
        // Migration 042 always inserts the row; without it the bootstrap
        // stays unavailable (lock_bootstrap fails closed).
        return Ok(BootstrapAtStartup::Consumed);
    };
    let admins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL",
    )
    .fetch_one(&mut *tx)
    .await?;
    if admins >= 2 {
        consume_bootstrap(&mut tx, None, ConsumedBy::TwoAdministrators).await?;
    }
    let operator = audit::Actor {
        user_id: None,
        display: Some("operator".to_string()),
        auth_method: None,
        credential_id: None,
    };
    let client = ClientInfo {
        ip: None,
        user_agent: None,
    };
    let host = std::env::var("HOSTNAME").ok();
    let outcome = match rearm {
        None if consumed_at.is_none() && admins < 2 => BootstrapAtStartup::Available,
        None => BootstrapAtStartup::Consumed,
        Some(value) => {
            let hash = Sha256::digest(value.as_bytes()).to_vec();
            if stored_hash.as_deref() == Some(hash.as_slice()) {
                BootstrapAtStartup::RearmAlreadyApplied
            } else if admins >= 2 {
                audit::record(
                    &mut tx,
                    audit::Event {
                        action: Action::AdminBootstrapRearm,
                        outcome: Outcome::Denied,
                        actor: &operator,
                        client: &client,
                        target_type: Some("workspace"),
                        target_id: None,
                        details: Some(json!({
                            "variable": "CHECKGATE_ADMIN_BOOTSTRAP_REARM",
                            "code": "two_administrators",
                            "enabled_administrators": admins,
                            "host": host,
                        })),
                    },
                )
                .await?;
                BootstrapAtStartup::RearmRefused
            } else {
                sqlx::query(
                    "UPDATE admin_bootstrap SET consumed_at = NULL, consumed_by = NULL, \
                            consumed_reason = NULL, rearmed_at = NOW(), rearm_token_hash = $1 \
                     WHERE id",
                )
                .bind(&hash)
                .execute(&mut *tx)
                .await?;
                audit::record(
                    &mut tx,
                    audit::Event {
                        action: Action::AdminBootstrapRearm,
                        outcome: Outcome::Success,
                        actor: &operator,
                        client: &client,
                        target_type: Some("workspace"),
                        target_id: None,
                        details: Some(json!({
                            "variable": "CHECKGATE_ADMIN_BOOTSTRAP_REARM",
                            "previous_consumed_at": consumed_at.map(|t| t.unix_timestamp()),
                            "previous_reason": consumed_reason,
                            "enabled_administrators": admins,
                            "host": host,
                        })),
                    },
                )
                .await?;
                BootstrapAtStartup::Rearmed
            }
        }
    };
    tx.commit().await?;
    Ok(outcome)
}

/// Counts of what [`withdraw_admin_work`] closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct AdminWorkWithdrawn {
    pub admin_grant_requests_cancelled: u64,
    pub sso_recovery_requests_cancelled: u64,
    pub sso_invites_deleted: u64,
}

/// What an administrator who is disabled, deleted or demoted left in flight
/// is closed in the caller's transaction (M8, review F1/F2/F5): their
/// pending administrator-grant and retention requests and their pending SSO
/// recovery requests are cancelled, and the unused link invites they issued
/// are deleted, so none revives if they are reactivated. Rows another
/// transaction holds (an approval or a redemption in progress) are skipped,
/// never waited for: those re-check the requester or issuer themselves.
pub(crate) async fn withdraw_admin_work(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
) -> Result<AdminWorkWithdrawn, sqlx::Error> {
    let grants = sqlx::query(
        "UPDATE admin_grant_requests SET outcome = 'cancelled', decided_at = NOW() \
         WHERE id IN (SELECT id FROM admin_grant_requests \
                       WHERE requested_by = $1 AND outcome IS NULL FOR UPDATE SKIP LOCKED)",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    let recoveries = sqlx::query(
        "UPDATE sso_recovery_requests SET outcome = 'cancelled', decided_at = NOW() \
         WHERE id IN (SELECT id FROM sso_recovery_requests \
                       WHERE requested_by = $1 AND outcome IS NULL FOR UPDATE SKIP LOCKED)",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    let invites = sqlx::query(
        "DELETE FROM sso_link_invites \
         WHERE token_hash IN (SELECT token_hash FROM sso_link_invites \
                               WHERE created_by = $1 AND used_at IS NULL FOR UPDATE SKIP LOCKED)",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(AdminWorkWithdrawn {
        admin_grant_requests_cancelled: grants,
        sso_recovery_requests_cancelled: recoveries,
        sso_invites_deleted: invites,
    })
}

/// What was pending *for* an account (rather than by it), closed when the
/// account is disabled or deleted (v0.3.0 M9, review X1): administrator
/// grants that would promote it or give it emergency access, recovery
/// requests for its sign-in, and unused link invites to it. Otherwise
/// re-enabling the account would bring them back: an invite issued before
/// the disable would link an outside identity to it again. A `reactivate`
/// request is kept: it exists only while the account is disabled, and the
/// reactivation path files it right after calling this. Rows another
/// transaction holds are skipped, as in [`withdraw_admin_work`]; the
/// reactivation path calls this again before re-enabling (the backstop).
pub(crate) async fn withdraw_work_for_account(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
) -> Result<AccountWorkWithdrawn, sqlx::Error> {
    let grants = sqlx::query(
        "UPDATE admin_grant_requests SET outcome = 'cancelled', decided_at = NOW() \
         WHERE id IN (SELECT id FROM admin_grant_requests \
                       WHERE user_id = $1 AND kind <> 'reactivate' AND outcome IS NULL \
                       FOR UPDATE SKIP LOCKED)",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    let recoveries = sqlx::query(
        "UPDATE sso_recovery_requests SET outcome = 'cancelled', decided_at = NOW() \
         WHERE id IN (SELECT id FROM sso_recovery_requests \
                       WHERE user_id = $1 AND outcome IS NULL FOR UPDATE SKIP LOCKED)",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    let invites = sqlx::query(
        "DELETE FROM sso_link_invites \
         WHERE token_hash IN (SELECT token_hash FROM sso_link_invites \
                               WHERE user_id = $1 AND used_at IS NULL FOR UPDATE SKIP LOCKED)",
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(AccountWorkWithdrawn {
        admin_grant_requests_cancelled: grants,
        sso_recovery_requests_cancelled: recoveries,
        sso_invites_deleted: invites,
    })
}

/// Counts from [`withdraw_work_for_account`], for the disable or delete event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct AccountWorkWithdrawn {
    pub admin_grant_requests_cancelled: u64,
    pub sso_recovery_requests_cancelled: u64,
    pub sso_invites_deleted: u64,
}

/// Why the one-time bootstrap was consumed (`admin_bootstrap.consumed_reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConsumedBy {
    /// The bootstrap path applied a grant.
    Bootstrap,
    /// Two enabled administrators were seen (a request filed with another
    /// possible approver, or at startup).
    TwoAdministrators,
    /// A second administrator approved an administrator grant.
    ApprovedGrant,
}

impl ConsumedBy {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Bootstrap => "bootstrap",
            Self::TwoAdministrators => "two_administrators",
            Self::ApprovedGrant => "approved_grant",
        }
    }
}

/// Locks the one-time bootstrap marker (migration 042) and returns whether
/// the bootstrap is still available. A missing marker row counts as
/// consumed (fail closed). Lock order: after the accounts a grant touches.
async fn lock_bootstrap(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    let consumed: Option<Option<OffsetDateTime>> =
        sqlx::query_scalar("SELECT consumed_at FROM admin_bootstrap WHERE id FOR UPDATE")
            .fetch_optional(&mut *conn)
            .await?;
    Ok(matches!(consumed, Some(None)))
}

/// Marks the one-time bootstrap as consumed, if it is not already. Cheap
/// when it is (no row matches, no lock is taken).
pub(crate) async fn consume_bootstrap(
    conn: &mut sqlx::PgConnection,
    by: Option<i64>,
    reason: ConsumedBy,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE admin_bootstrap SET consumed_at = NOW(), consumed_by = $1, consumed_reason = $2 \
         WHERE id AND consumed_at IS NULL",
    )
    .bind(by)
    .bind(reason.as_str())
    .execute(&mut *conn)
    .await?;
    Ok(())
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
        // The one-time marker (M8, migration 042), locked first: concurrent
        // bootstrap attempts serialize here, and a used bootstrap stays used.
        let available = lock_bootstrap(conn)
            .await
            .map_err(internal("Failed to read the bootstrap marker"))?;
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
        if !available {
            warn!(
                target_user = target,
                kind = kind.as_str(),
                "Administrator grant refused: the one-time bootstrap is already consumed"
            );
            return Err(fail(
                StatusCode::CONFLICT,
                "Another workspace administrator must approve this. The one-time bootstrap was already used (or this workspace has had two administrators), so CHECKGATE_ADMIN_BOOTSTRAP no longer applies. If no other administrator is left, the operator can re-arm it once with CHECKGATE_ADMIN_BOOTSTRAP_REARM.",
                "bootstrap_consumed",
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
        consume_bootstrap(conn, Some(requester.user_id), ConsumedBy::Bootstrap)
            .await
            .map_err(internal("Failed to record the bootstrap"))?;
        warn!(
            by = requester.user_id,
            target_user = target,
            kind = kind.as_str(),
            "Administrator grant applied through CHECKGATE_ADMIN_BOOTSTRAP"
        );
        return Ok(Filed::Bootstrapped(applied));
    }
    // Another enabled administrator exists besides the requester: the
    // workspace has two, and the bootstrap is no longer needed (M8).
    consume_bootstrap(conn, None, ConsumedBy::TwoAdministrators)
        .await
        .map_err(internal("Failed to record the bootstrap marker"))?;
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

// ── Shorter audit retention ─────────────────────────────────────────────────

/// Stored kind of a retention request.
const RETENTION_KIND: &str = "audit_retention";

/// What [`file_retention`] recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RetentionFiled {
    /// The pending request.
    pub id: i64,
    /// Whether this call created it (otherwise the same period was already
    /// pending, and nothing changed).
    pub created: bool,
    /// A pending request for another period that this one replaced.
    pub superseded: Option<i64>,
    /// Requests that had expired, closed now (the caller audits them).
    pub expired: Vec<i64>,
}

/// Asks for a shorter retention period of `days`, inside the caller's
/// transaction, which holds [`crate::audit_retention::lock_setting`] (so
/// concurrent requests and approvals are serialized on every instance). The
/// caller has verified that `requester` is an administrator with a recent
/// sign-in and that `days` is shorter than the period in force.
pub(crate) async fn file_retention(
    conn: &mut sqlx::PgConnection,
    requester: &SessionClaims,
    days: u32,
) -> Result<RetentionFiled, ApiError> {
    let approvers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL AND id <> $1",
    )
    .bind(requester.user_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(internal("Failed to count administrators"))?;
    if approvers == 0 {
        warn!(
            by = requester.user_id,
            days, "Shorter audit retention refused: no second administrator"
        );
        return Err(fail(
            StatusCode::CONFLICT,
            "Another workspace administrator must approve a shorter retention period, and there is none. With a single administrator, the server operator sets the period with CHECKGATE_AUDIT_RETENTION_DAYS.",
            "approver_required",
        ));
    }
    // An expired request still holds the one-pending slot: close it, and let
    // the caller audit that (security review L3).
    let expired: Vec<i64> = sqlx::query_scalar(
        "UPDATE admin_grant_requests SET outcome = 'cancelled', decided_at = NOW() \
         WHERE kind = $1 AND outcome IS NULL AND expires_at <= NOW() RETURNING id",
    )
    .bind(RETENTION_KIND)
    .fetch_all(&mut *conn)
    .await
    .map_err(internal("Failed to close an expired request"))?;
    let pending: Option<(i64, i32)> = sqlx::query_as(
        "SELECT id, retention_days FROM admin_grant_requests \
         WHERE kind = $1 AND outcome IS NULL FOR UPDATE",
    )
    .bind(RETENTION_KIND)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to read the pending request"))?;
    let days_i32 = i32::try_from(days).map_err(|_| {
        fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid retention period.",
            "invalid_retention",
        )
    })?;
    let superseded = match pending {
        Some((id, same)) if same == days_i32 => {
            return Ok(RetentionFiled {
                id,
                created: false,
                superseded: None,
                expired,
            });
        }
        Some((id, _)) => {
            sqlx::query(
                "UPDATE admin_grant_requests \
                 SET outcome = 'cancelled', decided_at = NOW(), decided_by = $2 WHERE id = $1",
            )
            .bind(id)
            .bind(requester.user_id)
            .execute(&mut *conn)
            .await
            .map_err(internal("Failed to replace the pending request"))?;
            Some(id)
        }
        None => None,
    };
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO admin_grant_requests (kind, requested_by, expires_at, retention_days) \
         VALUES ($1, $2, NOW() + $3 * interval '1 day', $4) RETURNING id",
    )
    .bind(RETENTION_KIND)
    .bind(requester.user_id)
    .bind(REQUEST_LIFETIME_DAYS)
    .bind(days_i32)
    .fetch_one(&mut *conn)
    .await
    .map_err(internal("Failed to record the request"))?;
    Ok(RetentionFiled {
        id,
        created: true,
        superseded,
        expired,
    })
}

/// Cancels the pending retention request, if any, because `by` changed the
/// period directly; in the caller's transaction (holding the setting lock).
/// Returns the cancelled request's id.
pub(crate) async fn cancel_pending_retention(
    conn: &mut sqlx::PgConnection,
    by: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE admin_grant_requests \
         SET outcome = 'cancelled', decided_at = NOW(), decided_by = $2 \
         WHERE kind = $1 AND outcome IS NULL AND expires_at > NOW() RETURNING id",
    )
    .bind(RETENTION_KIND)
    .bind(by)
    .fetch_optional(conn)
    .await
}

/// The pending retention request, for the settings page.
pub(crate) async fn pending_retention(
    db: impl sqlx::PgExecutor<'_>,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT r.id, r.retention_days, r.requested_by, q.name AS requested_by_name, \
                r.created_at, r.expires_at \
         FROM admin_grant_requests r LEFT JOIN users q ON q.id = r.requested_by \
         WHERE r.kind = $1 AND r.outcome IS NULL AND r.expires_at > NOW()",
    )
    .bind(RETENTION_KIND)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| {
        json!({
            "id": r.get::<i64, _>("id"),
            "retention_days": r.get::<Option<i32>, _>("retention_days"),
            "requested_by": r.get::<Option<i64>, _>("requested_by"),
            "requested_by_name": r.get::<Option<String>, _>("requested_by_name"),
            "created_at": rfc3339(r.get("created_at")),
            "expires_at": rfc3339(r.get("expires_at")),
        })
    }))
}

// ── HTTP ────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct GrantRequestView {
    id: i64,
    /// The account; `None` for a retention request.
    user_id: Option<i64>,
    /// The requested period, for a retention request.
    retention_days: Option<i32>,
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
        "SELECT r.id, r.user_id, r.retention_days, u.name AS user_name, \
                u.email AS user_email, r.kind, r.requested_by, q.name AS requested_by_name, r.created_at, r.expires_at, \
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
                retention_days: r.get("retention_days"),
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

/// What a pending request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// A grant to an account.
    Account { target: i64, kind: GrantKind },
    /// A shorter audit retention period.
    Retention { days: u32 },
}

impl Asked {
    fn kind_str(self) -> &'static str {
        match self {
            Asked::Account { kind, .. } => kind.as_str(),
            Asked::Retention { .. } => RETENTION_KIND,
        }
    }

    /// `(target_type, target_id)` of its audit events.
    fn audit_target(self) -> (&'static str, Option<String>) {
        match self {
            Asked::Account { target, .. } => ("user", Some(target.to_string())),
            Asked::Retention { .. } => ("workspace", None),
        }
    }
}

struct LockedRequest {
    asked: Asked,
    requested_by: Option<i64>,
    created_at: OffsetDateTime,
}

async fn lock_pending(conn: &mut sqlx::PgConnection, id: i64) -> Result<LockedRequest, ApiError> {
    let row = sqlx::query(
        "SELECT user_id, kind, retention_days, requested_by, created_at, outcome, \
                expires_at > NOW() AS live \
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
    let unknown = || {
        fail(
            StatusCode::CONFLICT,
            "Unknown request kind.",
            "unknown_kind",
        )
    };
    let kind: String = row.get("kind");
    let asked = if kind == RETENTION_KIND {
        let days = row
            .get::<Option<i32>, _>("retention_days")
            .and_then(|d| u32::try_from(d).ok())
            .ok_or_else(unknown)?;
        Asked::Retention { days }
    } else {
        Asked::Account {
            target: row.get::<Option<i64>, _>("user_id").ok_or_else(unknown)?,
            kind: GrantKind::from_stored(&kind).ok_or_else(unknown)?,
        }
    };
    Ok(LockedRequest {
        asked,
        requested_by: row.get("requested_by"),
        created_at: row.get("created_at"),
    })
}

/// The route of [`approve`]: a refused approval is itself audited (M8,
/// outcome `denied` with the refusal's code).
pub async fn approve_route(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let result = approve(
        State(state.clone()),
        ctx.clone(),
        ClientIp(ip),
        headers,
        Path(id),
    )
    .await;
    audit::audit_if_refused(
        &state.db,
        Action::AdminGrantApprove,
        (&ctx, &client),
        ("admin_grant_request", id.to_string()),
        audit::Place::default(),
        &result,
    )
    .await;
    result
}

/// `POST /api/admin-grant-requests/{id}/approve`: another administrator (not
/// the requester, not the account), tenured, from a recent dashboard
/// session. Applies the change in the same transaction.
pub(crate) async fn approve(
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
    // Lock order for a retention request: setting lock → request row, as in
    // `PUT /api/audit/settings` (which cancels or replaces the request).
    let stored_kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM admin_grant_requests WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal("Failed to read the request"))?;
    if stored_kind.as_deref() == Some(RETENTION_KIND) {
        crate::audit_retention::lock_setting(&mut tx)
            .await
            .map_err(internal("Failed to lock the retention setting"))?;
    }
    let request = lock_pending(&mut tx, id).await?;
    let is_target =
        matches!(request.asked, Asked::Account { target, .. } if target == claims.user_id);
    if is_target || request.requested_by == Some(claims.user_id) {
        warn!(
            request_id = id,
            by = claims.user_id,
            "Administrator approval by requester or target refused"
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
    // someone demoted or disabled since is void (review I3). Locked (M8), so
    // a concurrent demotion or disable either commits first and is seen, or
    // waits for this approval. Lock order: approver → requester → target.
    let requester_role: Option<String> = match request.requested_by {
        Some(requester) => sqlx::query_scalar(
            "SELECT role FROM users WHERE id = $1 AND disabled_at IS NULL FOR SHARE",
        )
        .bind(requester)
        .fetch_optional(&mut *tx)
        .await
        .map_err(internal("Failed to check the requester"))?,
        None => None,
    };
    if requester_role.as_deref() != Some("admin") {
        // Closed here, not left pending (M8 review M1): a disable that raced
        // this approval skipped the row it holds.
        sqlx::query(
            "UPDATE admin_grant_requests SET outcome = 'cancelled', decided_at = NOW() \
             WHERE id = $1 AND outcome IS NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to cancel the request"))?;
        let (target_type, target_id) = request.asked.audit_target();
        audit::record(
            &mut tx,
            audit::Event {
                action: Action::AdminGrantReject,
                outcome: Outcome::Success,
                actor: &audit::Actor::system("approval"),
                client: &client,
                target_type: Some(target_type),
                target_id,
                details: Some(json!({ "request_id": id, "kind": request.asked.kind_str(),
                                      "reason": "requester_not_admin" })),
            },
        )
        .await
        .map_err(internal("Failed to audit the cancellation"))?;
        tx.commit()
            .await
            .map_err(internal("Failed to commit the cancellation"))?;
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
            "Administrator approval by a new administrator refused"
        );
        return Err(fail(
            StatusCode::FORBIDDEN,
            "Your administrator account is too new to approve this: it must have been an administrator, unchanged, for a day before the request.",
            "independent_approver_required",
        ));
    }
    let actor = user_actor(&claims, session_id);
    let (target_type, target_id) = request.asked.audit_target();
    let mut unlinked_target = None;
    let applied_event = match request.asked {
        Asked::Account { target, kind } => {
            sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
                .bind(target)
                .execute(&mut *tx)
                .await
                .map_err(internal("Failed to lock the account"))?;
            check_target(&mut tx, target, kind).await?;
            let applied = apply(&mut tx, target, kind)
                .await
                .map_err(internal("Failed to apply the administrator grant"))?;
            // Two administrators decided this: the bootstrap is done (M8).
            consume_bootstrap(&mut tx, Some(claims.user_id), ConsumedBy::ApprovedGrant)
                .await
                .map_err(internal("Failed to record the bootstrap marker"))?;
            if applied.identities_unlinked > 0 {
                unlinked_target = Some(target);
            }
            (
                kind.action(),
                json!({ "request_id": id, "kind": kind.as_str(),
                        "identities_unlinked": applied.identities_unlinked }),
            )
        }
        Asked::Retention { days } => {
            // The operator's variable pins the period on this instance, or
            // on another running one (review M8, F7); an approval must not
            // write a value it would then ignore.
            if crate::audit_retention::is_operator_managed(&mut *tx)
                .await
                .map_err(internal("Failed to read the retention setting"))?
            {
                return Err(fail(
                    StatusCode::CONFLICT,
                    "The server operator sets the retention period (CHECKGATE_AUDIT_RETENTION_DAYS); it cannot be changed here.",
                    "operator_managed",
                ));
            }
            let before = crate::audit_retention::workspace_days(&mut *tx)
                .await
                .map_err(internal("Failed to read the retention setting"))?;
            crate::audit_retention::write_workspace_days(&mut tx, Some(days))
                .await
                .map_err(internal("Failed to save the retention setting"))?;
            (
                Action::AuditRetentionUpdate,
                json!({ "before": before, "after": days, "request_id": id,
                        "requested_by": request.requested_by }),
            )
        }
    };
    sqlx::query(
        "UPDATE admin_grant_requests SET outcome = 'approved', decided_at = NOW(), decided_by = $2 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(claims.user_id)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to approve the request"))?;
    let mut approval_details = json!({ "request_id": id, "kind": request.asked.kind_str(),
                                       "requested_by": request.requested_by });
    if let (Asked::Retention { days }, Some(map)) =
        (request.asked, approval_details.as_object_mut())
    {
        map.insert("retention_days".into(), json!(days));
    }
    for (action, details) in [(Action::AdminGrantApprove, approval_details), applied_event] {
        audit::record(
            &mut tx,
            audit::Event {
                action,
                outcome: Outcome::Success,
                actor: &actor,
                client: &client,
                target_type: Some(target_type),
                target_id: target_id.clone(),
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
        kind = request.asked.kind_str(),
        by = claims.user_id,
        "Administrator request approved"
    );
    if let Some(target) = unlinked_target {
        signal_recheck(&state, target).await;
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
    let (target_type, target_id) = request.asked.audit_target();
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::AdminGrantReject,
            outcome: Outcome::Success,
            actor: &audit::Actor::from_ctx(&ctx, &claims),
            client: &client,
            target_type: Some(target_type),
            target_id,
            details: Some(json!({ "request_id": id, "kind": request.asked.kind_str(),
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
