//! Workspace audit events (`audit_events`, migration 033; finding S-03).
//!
//! The record of security-relevant actions. Rules:
//!
//! - A **successful change** writes its event on the same connection, inside
//!   the change's transaction ([`record`] takes a `&mut PgConnection`), so the
//!   event commits if and only if the change does.
//! - **Failed and refused** attempts (wrong password, disabled account,
//!   lockout) change nothing and are written on their own; a failure to write
//!   one is logged and does not change the response.
//! - **Never** a password, a token, a session id from a cookie, or any other
//!   credential: `credential_id` is the row id of the session or token
//!   (`user_sessions.id`, `personal_access_tokens.id`), which grants nothing.
//!   `details` holds only the fields listed per action below.
//!
//! The flag audit log (`flag_audit_log`, `GET …/audit`) is separate and
//! unchanged.

use serde_json::Value;
use sqlx::PgConnection;
use tracing::warn;

use crate::auth::{AuthContext, SessionClaims};
use crate::sessions::ClientInfo;

/// The action catalog. New actions are added here; the column is free text so
/// adding one needs no migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// Password sign-in. `failure`: wrong password or unknown account
    /// (`details.reason`); `denied`: lockout or disabled account.
    Login,
    /// First-run setup created the first administrator and signed them in.
    Setup,
    Logout,
    /// A user ended one of their own sessions from My account.
    SessionRevoke,
    /// A user signed out everywhere. `details.sessions` = how many ended.
    SessionsRevokeAll,
    /// `details.sessions_revoked`. `failure`: wrong current password.
    PasswordChange,
    /// An administrator ended another account's sessions (one or all).
    AdminSessionRevoke,
    UserCreate,
    UserDelete,
    /// `details.sessions_revoked`.
    UserDisable,
    UserEnable,
    /// `details`: scope, expires_at, parent_token_id.
    TokenCreate,
    /// `details.descendants_revoked`.
    TokenRevoke,
    /// Single sign-on (OpenID Connect). `details`: `provider` (slug) and, on
    /// failure, `reason` (a stable code). Never a token, code or claim set.
    SsoLogin,
    /// An external identity was linked to the account. `details.provider`.
    SsoLink,
    /// An external identity was unlinked. `details`: provider,
    /// sessions_revoked.
    SsoUnlink,
    /// Identity provider configuration. `details`: slug and the changed
    /// field names; never the client secret.
    IdpCreate,
    IdpUpdate,
    /// `details.sessions_revoked`, `details.identities_removed`.
    IdpDelete,
    /// A connection test. `details.result`: per-check reason codes.
    IdpTest,
    /// An administrator completed a test sign-in through a provider (M2).
    /// `details`: provider, claim states; never a claim value.
    IdpTestSignIn,
    /// The person proved their identity again in this session (password,
    /// or the provider with `prompt=login`). `details.method`.
    Reauthenticate,
    /// Workspace single sign-on policy changed. `details`: mode, token
    /// limits, sessions_revoked.
    SsoPolicyUpdate,
    /// Emergency (break-glass) access granted or removed. `details.enabled`.
    EmergencyAccess,
    /// An administrator created a single-use link invite for an account.
    SsoInviteCreate,
    /// A link invite was used: identity linked and signed in.
    SsoInviteRedeem,
    /// The operator's recovery override (`CHECKGATE_SSO_RECOVERY`) is active
    /// on an instance (recorded at startup), or let an administrator sign in
    /// with a password while single sign-on is required.
    SsoRecoveryOverride,
}

impl Action {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Action::Login => "auth.login",
            Action::Setup => "auth.setup",
            Action::Logout => "auth.logout",
            Action::SessionRevoke => "auth.session.revoke",
            Action::SessionsRevokeAll => "auth.sessions.revoke_all",
            Action::PasswordChange => "auth.password.change",
            Action::AdminSessionRevoke => "admin.user.sessions.revoke",
            Action::UserCreate => "admin.user.create",
            Action::UserDelete => "admin.user.delete",
            Action::UserDisable => "admin.user.disable",
            Action::UserEnable => "admin.user.enable",
            Action::TokenCreate => "token.create",
            Action::TokenRevoke => "token.revoke",
            Action::SsoLogin => "auth.sso.login",
            Action::SsoLink => "auth.sso.link",
            Action::SsoUnlink => "auth.sso.unlink",
            Action::IdpCreate => "admin.idp.create",
            Action::IdpUpdate => "admin.idp.update",
            Action::IdpDelete => "admin.idp.delete",
            Action::IdpTest => "admin.idp.test",
            Action::IdpTestSignIn => "admin.idp.test_sign_in",
            Action::Reauthenticate => "auth.reauthenticate",
            Action::SsoPolicyUpdate => "admin.sso.policy.update",
            Action::EmergencyAccess => "admin.user.emergency_access",
            Action::SsoInviteCreate => "admin.sso.invite.create",
            Action::SsoInviteRedeem => "auth.sso.invite.redeem",
            Action::SsoRecoveryOverride => "auth.sso.recovery_override",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Success,
    Failure,
    Denied,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Outcome::Success => "success",
            Outcome::Failure => "failure",
            Outcome::Denied => "denied",
        }
    }
}

/// Who acted, with which credential.
#[derive(Clone, Debug)]
pub(crate) struct Actor {
    pub user_id: Option<i64>,
    pub display: Option<String>,
    /// `session` or `pat` for an authenticated caller, the sign-in method
    /// (`password`, `setup`) for a sign-in.
    pub auth_method: Option<&'static str>,
    pub credential_id: Option<i64>,
}

impl Actor {
    /// The caller behind an authenticated request.
    pub(crate) fn from_ctx(ctx: &AuthContext, claims: &SessionClaims) -> Self {
        let (auth_method, credential_id) = crate::auth::credential(ctx);
        Self {
            user_id: Some(claims.user_id),
            display: Some(claims.email.clone()),
            auth_method: Some(auth_method),
            credential_id,
        }
    }
}

/// One event to write.
pub(crate) struct Event<'a> {
    pub action: Action,
    pub outcome: Outcome,
    pub actor: &'a Actor,
    pub client: &'a ClientInfo,
    pub target_type: Option<&'static str>,
    pub target_id: Option<String>,
    pub details: Option<Value>,
}

/// Longest `target_id` / `actor_display` stored, in bytes (an attempted
/// sign-in address is attacker-chosen).
const TEXT_MAX: usize = 320;

/// Writes `event` on `conn`. Inside a transaction, it commits with it.
pub(crate) async fn record(conn: &mut PgConnection, event: Event<'_>) -> Result<(), sqlx::Error> {
    let actor_type = if event.actor.user_id.is_some() {
        "user"
    } else {
        "anonymous"
    };
    sqlx::query(
        "INSERT INTO audit_events (actor_type, actor_id, actor_display, auth_method, credential_id, \
             client_ip, user_agent, action, outcome, target_type, target_id, details) \
         VALUES ($1, $2, $3, $4, $5, $6::inet, $7, $8, $9, $10, $11, $12)",
    )
    .bind(actor_type)
    .bind(event.actor.user_id)
    .bind(
        event
            .actor
            .display
            .as_deref()
            .map(|d| crate::sessions::truncate(d, TEXT_MAX)),
    )
    .bind(event.actor.auth_method)
    .bind(event.actor.credential_id)
    .bind(event.client.ip_text())
    .bind(event.client.user_agent.as_deref())
    .bind(event.action.as_str())
    .bind(event.outcome.as_str())
    .bind(event.target_type)
    .bind(
        event
            .target_id
            .as_deref()
            .map(|t| crate::sessions::truncate(t, TEXT_MAX)),
    )
    .bind(event.details)
    .execute(conn)
    .await?;
    Ok(())
}

/// Writes an event that records no change (a failed or refused attempt) on
/// its own connection. A failure is logged; the caller's response does not
/// depend on it.
pub(crate) async fn record_attempt(db: &sqlx::PgPool, event: Event<'_>) {
    let action = event.action;
    let result = match db.acquire().await {
        Ok(mut conn) => record(&mut conn, event).await,
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        warn!(error = %e, action = action.as_str(), "Could not write audit event");
    }
}

#[cfg(test)]
mod tests {
    use super::Action;

    #[test]
    fn action_names_are_unique_and_namespaced() {
        let all = [
            Action::Login,
            Action::Setup,
            Action::Logout,
            Action::SessionRevoke,
            Action::SessionsRevokeAll,
            Action::PasswordChange,
            Action::AdminSessionRevoke,
            Action::UserCreate,
            Action::UserDelete,
            Action::UserDisable,
            Action::UserEnable,
            Action::TokenCreate,
            Action::TokenRevoke,
            Action::SsoLogin,
            Action::SsoLink,
            Action::SsoUnlink,
            Action::IdpCreate,
            Action::IdpUpdate,
            Action::IdpDelete,
            Action::IdpTest,
        ];
        let mut names: Vec<&str> = all.iter().map(|a| a.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all.len());
        assert!(
            names.iter().all(|n| n.starts_with("auth.")
                || n.starts_with("admin.")
                || n.starts_with("token."))
        );
    }
}
