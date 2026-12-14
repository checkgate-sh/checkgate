//! Workspace audit events (`audit_events`, migration 033; finding S-03;
//! completed in M6).
//!
//! The record of security-relevant and governance actions. Rules:
//!
//! - A **successful change** writes its event on the same connection, inside
//!   the change's transaction ([`record`] takes a `&mut PgConnection`), so the
//!   event commits if and only if the change does. Flag changes write their
//!   `flag_audit_log` row the same way ([`record_flag`]): both or neither.
//! - **Failed and refused** attempts (wrong password, disabled account,
//!   lockout) change nothing and are written on their own; a failure to write
//!   one is logged and does not change the response.
//! - **Never** a password, a token, a session id from a cookie, or any other
//!   credential: `credential_id` is the row id of the session or token
//!   (`user_sessions.id`, `personal_access_tokens.id`), which grants nothing.
//!   `details` holds only the fields listed per action below, and every
//!   write passes through [`details_text`]: keys that name a secret and
//!   values shaped like a Checkgate credential are replaced, nesting is
//!   capped, and a payload over [`DETAILS_MAX`] bytes keeps only its small
//!   top-level fields.
//! - **Who:** `actor_id` is the immutable account or service-account id
//!   (never reused: one sequence), `actor_display` a snapshot of the email or
//!   name at the time, so renaming or deleting the account changes no event.
//!   `actor_type` tells a person (`user`) from a service account
//!   (`service`), an SDK key and the server itself (`system`: the
//!   scheduler, retention); `auth_method` tells a dashboard session from a
//!   personal access token and a service token.
//!
//! Storage is an ordinary table: anyone with write access to the database
//! (the operator, a database administrator) can change or delete rows. The
//! API offers no way to; see `docs/guide/audit-log.md`.

use serde_json::{Map, Value};
use sqlx::PgConnection;
use tracing::warn;

use crate::auth::{AuthContext, SessionClaims};
use crate::sessions::ClientInfo;

/// A group of actions, for filtering. Stable API values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Category {
    /// Sign-in, sign-out, sessions, single sign-on, re-authentication.
    Authentication,
    /// Accounts, administrator grants, emergency access, recovery.
    Administrators,
    /// Identity providers, single sign-on policy, groups, provisioning.
    Identity,
    /// Roles, project members, group and service-account project roles.
    Access,
    /// Personal access tokens, service accounts and their tokens, SDK keys.
    Credentials,
    /// Projects and environments, including approval and protection.
    Projects,
    /// Flags, segments, experiments, schedules, change requests.
    Flags,
    /// Webhooks and chat integrations.
    Integrations,
    /// Audit exports and retention.
    Audit,
}

impl Category {
    pub(crate) const ALL: [Category; 9] = [
        Category::Authentication,
        Category::Administrators,
        Category::Identity,
        Category::Access,
        Category::Credentials,
        Category::Projects,
        Category::Flags,
        Category::Integrations,
        Category::Audit,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Category::Authentication => "authentication",
            Category::Administrators => "administrators",
            Category::Identity => "identity",
            Category::Access => "access",
            Category::Credentials => "credentials",
            Category::Projects => "projects",
            Category::Flags => "flags",
            Category::Integrations => "integrations",
            Category::Audit => "audit",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// The action names of this category.
    pub(crate) fn actions(self) -> Vec<&'static str> {
        Action::ALL
            .iter()
            .filter(|a| a.category() == self)
            .map(|a| a.as_str())
            .collect()
    }
}

/// Declares the action catalog: each action's stored name and category, and
/// [`Action::ALL`], from one list (so no action can miss either).
macro_rules! actions {
    ($( $(#[$doc:meta])* $variant:ident => $name:literal, $category:ident; )*) => {
        /// The action catalog. New actions are added here; the column is free
        /// text so adding one needs no migration.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Action {
            $( $(#[$doc])* $variant, )*
        }

        impl Action {
            /// Every action, in catalog order.
            pub(crate) const ALL: &'static [Action] = &[ $( Action::$variant, )* ];

            pub(crate) fn as_str(self) -> &'static str {
                match self { $( Action::$variant => $name, )* }
            }

            pub(crate) fn category(self) -> Category {
                match self { $( Action::$variant => Category::$category, )* }
            }
        }
    };
}

actions! {
    /// Password sign-in. `failure`: wrong password or unknown account
    /// (`details.reason`); `denied`: lockout or disabled account.
    Login => "auth.login", Authentication;
    /// First-run setup created the first administrator and signed them in.
    Setup => "auth.setup", Authentication;
    Logout => "auth.logout", Authentication;
    /// A user ended one of their own sessions from My account.
    SessionRevoke => "auth.session.revoke", Authentication;
    /// A user signed out everywhere. `details.sessions` = how many ended.
    SessionsRevokeAll => "auth.sessions.revoke_all", Authentication;
    /// `details.sessions_revoked`. `failure`: wrong current password.
    PasswordChange => "auth.password.change", Authentication;
    /// An administrator ended another account's sessions (one or all).
    AdminSessionRevoke => "admin.user.sessions.revoke", Administrators;
    UserCreate => "admin.user.create", Administrators;
    UserDelete => "admin.user.delete", Administrators;
    /// `details.sessions_revoked`.
    UserDisable => "admin.user.disable", Administrators;
    UserEnable => "admin.user.enable", Administrators;
    /// `details`: scope, expires_at, parent_token_id.
    TokenCreate => "token.create", Credentials;
    /// `details.descendants_revoked`.
    TokenRevoke => "token.revoke", Credentials;
    /// Single sign-on (OpenID Connect). `details`: `provider` (slug) and, on
    /// failure, `reason` (a stable code). Never a token, code or claim set.
    SsoLogin => "auth.sso.login", Authentication;
    /// An external identity was linked to the account. `details.provider`.
    SsoLink => "auth.sso.link", Authentication;
    /// An external identity was unlinked. `details`: provider,
    /// sessions_revoked.
    SsoUnlink => "auth.sso.unlink", Authentication;
    /// Identity provider configuration. `details`: slug and the changed
    /// field names; never the client secret.
    IdpCreate => "admin.idp.create", Identity;
    IdpUpdate => "admin.idp.update", Identity;
    /// `details.sessions_revoked`, `details.identities_removed`.
    IdpDelete => "admin.idp.delete", Identity;
    /// A connection test. `details.result`: per-check reason codes.
    IdpTest => "admin.idp.test", Identity;
    /// An administrator completed a test sign-in through a provider (M2).
    /// `details`: provider, claim states; never a claim value.
    IdpTestSignIn => "admin.idp.test_sign_in", Identity;
    /// The person proved their identity again in this session (password,
    /// or the provider with `prompt=login`). `details.method`.
    Reauthenticate => "auth.reauthenticate", Authentication;
    /// Workspace single sign-on policy changed. `details`: mode, token
    /// limits, sessions_revoked.
    SsoPolicyUpdate => "admin.sso.policy.update", Identity;
    /// Emergency (break-glass) access granted or removed. `details.enabled`.
    EmergencyAccess => "admin.user.emergency_access", Administrators;
    /// An administrator created a single-use link invite for an account.
    SsoInviteCreate => "admin.sso.invite.create", Identity;
    /// A link invite was used: identity linked and signed in.
    SsoInviteRedeem => "auth.sso.invite.redeem", Authentication;
    /// The operator's recovery override (`CHECKGATE_SSO_RECOVERY`) is active
    /// on an instance (recorded at startup), or let an administrator sign in
    /// with a password while single sign-on is required.
    SsoRecoveryOverride => "auth.sso.recovery_override", Authentication;
    /// A workspace role changed (M3). `details`: before, after,
    /// sessions_revoked (none: the next request sees the new role).
    UserRoleUpdate => "admin.user.role.update", Administrators;
    /// Custom roles (M3). `details`: name, permissions (after; and before
    /// for an update).
    RoleCreate => "admin.role.create", Access;
    RoleUpdate => "admin.role.update", Access;
    RoleDelete => "admin.role.delete", Access;
    /// Project membership (M3). `target_id` = the member's user id;
    /// `details`: role before / after (role id and name).
    MemberAdd => "project.member.add", Access;
    MemberUpdate => "project.member.update", Access;
    MemberRemove => "project.member.remove", Access;
    /// An environment's approval or protection setting changed (M3, S-07).
    /// `details`: setting, before, after.
    EnvPolicyUpdate => "env.policy.update", Projects;
    /// Project administration, delegated to project roles in M3 (review
    /// F2). `details`: names; for deletes, what went with it.
    ProjectRename => "project.rename", Projects;
    ProjectDelete => "project.delete", Projects;
    EnvCreate => "env.create", Projects;
    EnvDelete => "env.delete", Projects;
    EnvDefault => "env.default", Projects;
    /// `details`: name, environment id; never the key value.
    SdkKeyCreate => "sdk_key.create", Credentials;
    SdkKeyRevoke => "sdk_key.revoke", Credentials;
    /// Groups (M4). `target_id` = group id; `details`: name (and before /
    /// after for an update; members and grants removed for a delete).
    GroupCreate => "admin.group.create", Identity;
    GroupUpdate => "admin.group.update", Identity;
    GroupDelete => "admin.group.delete", Identity;
    /// A person added to or removed from a group by an administrator.
    /// `target_id` = group id; `details`: user_id, source (`manual` or the
    /// provider slug for an external membership removed by hand).
    GroupMemberAdd => "admin.group.member.add", Identity;
    GroupMemberRemove => "admin.group.member.remove", Identity;
    /// A group's role in a project given, changed or taken away.
    /// `target_id` = group id; `details`: role before / after.
    GroupGrantSet => "project.group_grant.set", Access;
    GroupGrantRemove => "project.group_grant.remove", Access;
    /// An identity provider claim value mapped to a group, or unmapped.
    /// `details`: provider, claim, value, group_id; for a delete,
    /// memberships_removed.
    GroupMappingCreate => "admin.idp.group_mapping.create", Identity;
    GroupMappingDelete => "admin.idp.group_mapping.delete", Identity;
    /// Just-in-time provisioning and external-grant settings of a provider.
    /// `details`: before, after.
    ProvisioningUpdate => "admin.idp.provisioning.update", Identity;
    /// External group memberships reconciled at sign-in. `details`:
    /// provider, status (`ok` or why the claim was not used), added,
    /// removed (group ids), groups (count after). Written when something
    /// changed or the claim could not be used.
    GroupSync => "auth.sso.group_sync", Authentication;
    /// An account created just in time at its first sign-in (`success`) or
    /// refused (`denied`, `details.reason`). `details.provider`; never a
    /// claim value beyond the mapped ones.
    SsoProvision => "auth.sso.provision", Authentication;
    /// An administrator removed a person's external group memberships (all
    /// or one provider's); they come back only with a newer sign-in.
    ExternalGroupsClear => "admin.user.external_groups.clear", Identity;
    /// Recovery of an administrator's sign-in (M4): requested by one
    /// administrator, approved or rejected by another. `target_id` = the
    /// account; `details.request_id`.
    RecoveryRequest => "admin.sso_recovery.request", Administrators;
    RecoveryApprove => "admin.sso_recovery.approve", Administrators;
    RecoveryReject => "admin.sso_recovery.reject", Administrators;
    /// Service accounts (M5). `target_id` = the service account's id;
    /// `details`: name (and before / after for an update; for a disable or
    /// delete, tokens_revoked).
    ServiceAccountCreate => "admin.service_account.create", Credentials;
    ServiceAccountUpdate => "admin.service_account.update", Credentials;
    ServiceAccountDisable => "admin.service_account.disable", Credentials;
    ServiceAccountEnable => "admin.service_account.enable", Credentials;
    ServiceAccountDelete => "admin.service_account.delete", Credentials;
    /// A service account's role in a project given, changed or taken away.
    /// `details`: project_id, role before / after.
    ServiceAccountGrantSet => "admin.service_account.grant.set", Access;
    ServiceAccountGrantRemove => "admin.service_account.grant.remove", Access;
    /// A service-account token created, rotated or revoked. `target_id` =
    /// the service account; `details`: token_id, scope, expires_at (create),
    /// replaced token_id and grace (rotate), count (revoke all). Never the
    /// token value.
    ServiceTokenCreate => "admin.service_account.token.create", Credentials;
    ServiceTokenRotate => "admin.service_account.token.rotate", Credentials;
    ServiceTokenRevoke => "admin.service_account.token.revoke", Credentials;
    /// An administrator revoked another person's personal access tokens
    /// (M5). `target_id` = the account; `details`: token_id (or all) and
    /// descendants_revoked.
    AdminTokenRevoke => "admin.user.token.revoke", Credentials;
    /// Two-person administrator grants (M5, M4-12): a request to make an
    /// account an administrator, give it emergency access or reactivate an
    /// administrator; its approval (which applies it), rejection or
    /// cancellation; and the operator's single-administrator bootstrap.
    /// `target_id` = the account; `details`: request_id, kind.
    AdminGrantRequest => "admin.admin_grant.request", Administrators;
    AdminGrantApprove => "admin.admin_grant.approve", Administrators;
    AdminGrantReject => "admin.admin_grant.reject", Administrators;
    AdminGrantBootstrap => "admin.admin_grant.bootstrap", Administrators;
    /// The operator re-armed the one-time bootstrap
    /// (`CHECKGATE_ADMIN_BOOTSTRAP_REARM`, M8): `actor_display` = operator;
    /// `details`: host, previous consumed_at and reason. A refused re-arm
    /// (two or more enabled administrators) is recorded as `denied`.
    AdminBootstrapRearm => "admin.admin_grant.bootstrap_rearm", Administrators;
    /// Flag changes (M6), written with the `flag_audit_log` row in the
    /// change's transaction. `target_id` = the flag key; `details`: before,
    /// after (bounded), flag_audit_id, and the change request or scheduled
    /// change that applied it.
    FlagCreate => "flag.create", Flags;
    FlagUpdate => "flag.update", Flags;
    FlagDelete => "flag.delete", Flags;
    /// `details`: from_env_id, to_env_id, after.
    FlagPromote => "flag.promote", Flags;
    FlagArchive => "flag.archive", Flags;
    FlagUnarchive => "flag.unarchive", Flags;
    /// Segments (M6). `target_id` = the segment key; `details`: before,
    /// after (bounded), flags_rerevisioned.
    SegmentCreate => "segment.create", Flags;
    SegmentUpdate => "segment.update", Flags;
    SegmentDelete => "segment.delete", Flags;
    /// Experiments (M6). `target_id` = the experiment key; `details`:
    /// before, after (bounded).
    ExperimentCreate => "experiment.create", Flags;
    ExperimentUpdate => "experiment.update", Flags;
    ExperimentDelete => "experiment.delete", Flags;
    /// Scheduled flag changes (M6). `target_id` = the scheduled change id;
    /// `details`: flag_key, scheduled_at, patch (bounded). Its application
    /// is a `flag.update` by the `system` actor.
    ScheduleCreate => "schedule.create", Flags;
    ScheduleDelete => "schedule.delete", Flags;
    /// Change requests (M6). `target_id` = the request id; `details`:
    /// flag_key, kind (create or update), requested_by (and reason for a
    /// rejection). An approval also writes the `flag.*` event it applied.
    ChangeRequestCreate => "change_request.create", Flags;
    ChangeRequestApprove => "change_request.approve", Flags;
    ChangeRequestReject => "change_request.reject", Flags;
    ChangeRequestCancel => "change_request.cancel", Flags;
    /// Webhooks (M6). `target_id` = the webhook id; `details`: the URL's
    /// host, events, enabled; never the URL path, query or secret.
    WebhookCreate => "webhook.create", Integrations;
    WebhookUpdate => "webhook.update", Integrations;
    WebhookDelete => "webhook.delete", Integrations;
    /// Chat integrations (M6). `target_id` = the integration id; `details`:
    /// kind, name, events, enabled; never the incoming-webhook URL.
    IntegrationCreate => "integration.create", Integrations;
    IntegrationUpdate => "integration.update", Integrations;
    IntegrationDelete => "integration.delete", Integrations;
    /// A test message sent through an integration.
    IntegrationTest => "integration.test", Integrations;
    /// `details.name`.
    ProjectCreate => "project.create", Projects;
    /// An audit export (M6). `details`: format, filters, rows (the most it
    /// can contain). Outcome `denied` for a refused export (`details`:
    /// reason, project_id) or one ended because the caller's access ended
    /// while it streamed; `failure` for one the server ended early
    /// (`details`: reason, rows_sent).
    AuditExport => "audit.export", Audit;
    /// A refused audit log search or event read (outcome `denied` only:
    /// successful reads are not recorded). `details`: reason
    /// (`forbidden`, `project_required`), project_id.
    AuditSearch => "audit.search", Audit;
    /// The audit retention period changed. `details`: before, after (days;
    /// null = keep forever).
    AuditRetentionUpdate => "audit.retention.update", Audit;
    /// A retention pass deleted old audit events (`system` actor).
    /// `details`: deleted, cutoff, retention_days.
    AuditRetentionPurge => "audit.retention.purge", Audit;
}

impl Action {
    /// The action stored as `name`, if it is in the catalog.
    pub(crate) fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.as_str() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Success,
    Failure,
    Denied,
}

impl Outcome {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Outcome::Success => "success",
            Outcome::Failure => "failure",
            Outcome::Denied => "denied",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        [Outcome::Success, Outcome::Failure, Outcome::Denied]
            .into_iter()
            .find(|o| o.as_str() == s)
    }
}

/// `auth_method` of the server's own actions (scheduler, retention).
const SYSTEM: &str = "system";

/// Who acted, with which credential.
#[derive(Clone, Debug)]
pub(crate) struct Actor {
    pub user_id: Option<i64>,
    pub display: Option<String>,
    /// `session`, `pat`, `service_token` or `sdk_key` for an authenticated
    /// caller, the sign-in method (`password`, `setup`) for a sign-in,
    /// `system` for the server itself.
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

    /// The caller of a request, whatever authenticated it (an SDK key has no
    /// account: `actor_type` is then `sdk_key`).
    pub(crate) fn from_request(ctx: &AuthContext) -> Self {
        match crate::auth::get_session_claims(ctx) {
            Some(claims) => Self::from_ctx(ctx, &claims),
            None => Self {
                user_id: None,
                display: None,
                auth_method: Some("sdk_key"),
                credential_id: None,
            },
        }
    }

    /// The server itself (`actor_type` `system`), e.g. `scheduler`.
    pub(crate) fn system(display: &str) -> Self {
        Self {
            user_id: None,
            display: Some(display.to_string()),
            auth_method: Some(SYSTEM),
            credential_id: None,
        }
    }

    /// The stored `actor_type`.
    fn actor_type(&self) -> &'static str {
        match self.auth_method {
            // A service account (M5): `actor_id` is its id.
            Some("service_token") => "service",
            Some(SYSTEM) => "system",
            Some("sdk_key") if self.user_id.is_none() => "sdk_key",
            _ if self.user_id.is_some() => "user",
            _ => "anonymous",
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

/// Largest `details` stored, in bytes of JSON. A larger payload (a big
/// flag's before and after) keeps only its small top-level fields; the full
/// flag values stay in `flag_audit_log` (`details.flag_audit_id`).
pub(crate) const DETAILS_MAX: usize = 16 * 1024;
/// A top-level field kept when `details` is over [`DETAILS_MAX`]: at most
/// this many bytes of JSON, at most [`KEPT_FIELDS`] of them.
const KEPT_FIELD_MAX: usize = 512;
const KEPT_FIELDS: usize = 32;
/// Deepest nesting kept; deeper values are replaced.
const DEPTH_MAX: usize = 16;
const REDACTED: &str = "[redacted]";

/// Whether an object key names a secret. Exact names, plus `*_secret`,
/// `*_token` and anything containing `password`.
fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    matches!(
        k.as_str(),
        "secret"
            | "token"
            | "authorization"
            | "cookie"
            | "set-cookie"
            | "api_key"
            | "apikey"
            | "private_key"
            | "authorization_code"
            | "code_verifier"
            | "nonce"
            | "id_token"
            | "access_token"
            | "refresh_token"
            | "webhook_url"
            | "incoming_webhook_url"
            | "setup_token"
            | "link"
            | "recovery_link"
            | "secret_key"
            | "signing_key"
            | "encryption_key"
            | "credential"
            | "credentials"
            | "client_assertion"
            | "signature"
            | "session_id"
            | "session_token"
            | "invite_code"
            | "recovery_code"
    ) || k.ends_with("_secret")
        || k.ends_with("_token")
        || k.contains("password")
}

/// Whether a string value is shaped like a Checkgate credential (a full
/// personal access token, service token or SDK key: a displayed prefix such
/// as `sk_live_1234abcd…` is shorter) or an HTTP bearer credential.
fn looks_like_secret(s: &str) -> bool {
    let credential = ["pat_", "cgs_", "sk_live_"]
        .iter()
        .any(|p| s.starts_with(p))
        && s.len() >= 24
        && !s.contains('…');
    credential
        || s.get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("bearer "))
}

/// Replaces secrets in `value`, in place (no copy of the payload).
fn sanitize(value: &mut Value, depth: usize) {
    if depth > DEPTH_MAX {
        *value = Value::String("[truncated]".into());
        return;
    }
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if is_secret_key(k) && !v.is_null() {
                    *v = Value::String(REDACTED.into());
                } else {
                    sanitize(v, depth.saturating_add(1));
                }
            }
        }
        Value::Array(items) => {
            for v in items.iter_mut() {
                sanitize(v, depth.saturating_add(1));
            }
        }
        Value::String(s) if looks_like_secret(s) => *value = Value::String(REDACTED.into()),
        _ => {}
    }
}

fn json_len(v: &Value) -> usize {
    serde_json::to_vec(v).map_or(usize::MAX, |b| b.len())
}

/// `details` as stored, as JSON text: sanitized, and bounded to
/// [`DETAILS_MAX`] bytes. Serialized once in the common case (the text is
/// what is sent to the database).
pub(crate) fn details_text(mut details: Value) -> String {
    sanitize(&mut details, 0);
    let text = details.to_string();
    let len = text.len();
    if len <= DETAILS_MAX {
        return text;
    }
    // Room for the markers below; every kept field counts its key, value
    // and separators, so the result never exceeds DETAILS_MAX (review L3).
    let mut room = DETAILS_MAX.saturating_sub(64);
    let mut kept = Map::new();
    if let Value::Object(map) = details {
        for (k, v) in map {
            if kept.len() >= KEPT_FIELDS {
                break;
            }
            let size = json_len(&v);
            let cost = size.saturating_add(k.len()).saturating_add(4);
            if size <= KEPT_FIELD_MAX && cost <= room {
                room = room.saturating_sub(cost);
                kept.insert(k, v);
            }
        }
    }
    kept.insert("truncated".into(), Value::Bool(true));
    kept.insert("original_bytes".into(), Value::from(len));
    Value::Object(kept).to_string()
}

/// [`details_text`], parsed back (tests).
#[cfg(test)]
fn bound_details(details: Value) -> Value {
    serde_json::from_str(&details_text(details)).unwrap_or(Value::Null)
}

/// The host of a destination URL (webhooks, integrations): what an audit
/// event may say about it. The path and query of a chat webhook URL are its
/// credential, so they are never recorded.
pub(crate) fn url_host(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| truncate_host(h, 253)))
}

fn truncate_host(h: &str, max: usize) -> String {
    crate::sessions::truncate(h, max)
}

/// The project and environment an event belongs to, for per-project
/// filtering (`audit_events.project_id`, `environment_id`). With only an
/// environment, the project is the environment's.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Place<'a> {
    pub project_id: Option<&'a str>,
    pub environment_id: Option<&'a str>,
}

impl<'a> Place<'a> {
    pub(crate) fn environment(environment_id: &'a str) -> Self {
        Self {
            project_id: None,
            environment_id: Some(environment_id),
        }
    }

    pub(crate) fn project(project_id: &'a str) -> Self {
        Self {
            project_id: Some(project_id),
            environment_id: None,
        }
    }
}

/// Writes `event` on `conn`. Inside a transaction, it commits with it.
pub(crate) async fn record(conn: &mut PgConnection, event: Event<'_>) -> Result<(), sqlx::Error> {
    record_at(conn, event, Place::default()).await
}

/// [`record`] for an event that belongs to a project (and environment).
pub(crate) async fn record_at(
    conn: &mut PgConnection,
    event: Event<'_>,
    place: Place<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO audit_events (actor_type, actor_id, actor_display, auth_method, credential_id, \
             client_ip, user_agent, action, outcome, target_type, target_id, details, \
             project_id, environment_id) \
         VALUES ($1, $2, $3, $4, $5, $6::inet, $7, $8, $9, $10, $11, $12::jsonb, \
             COALESCE($13::uuid, (SELECT project_id FROM environments WHERE id = $14::uuid)), \
             $14::uuid)",
    )
    .bind(event.actor.actor_type())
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
    .bind(event.details.map(details_text))
    .bind(place.project_id)
    .bind(place.environment_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Records a successful change by an authenticated caller, on `conn` (the
/// change's transaction).
#[allow(
    clippy::too_many_arguments,
    reason = "one call site shape for every delegated change"
)]
pub(crate) async fn record_change(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    claims: &SessionClaims,
    client: &ClientInfo,
    action: Action,
    target: (&'static str, String),
    details: Value,
    place: Place<'_>,
) -> Result<(), sqlx::Error> {
    record_at(
        conn,
        Event {
            action,
            outcome: Outcome::Success,
            actor: &Actor::from_ctx(ctx, claims),
            client,
            target_type: Some(target.0),
            target_id: Some(target.1),
            details: Some(details),
        },
        place,
    )
    .await
}

/// [`record_change`] for a caller that may be an SDK key, in an environment.
pub(crate) async fn record_env_change(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    client: &ClientInfo,
    action: Action,
    target: (&'static str, String),
    details: Value,
    environment_id: &str,
) -> Result<(), sqlx::Error> {
    record_at(
        conn,
        Event {
            action,
            outcome: Outcome::Success,
            actor: &Actor::from_request(ctx),
            client,
            target_type: Some(target.0),
            target_id: Some(target.1),
            details: Some(details),
        },
        Place::environment(environment_id),
    )
    .await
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

/// Records a refused sensitive operation (M8): outcome `denied` and the
/// refusal's machine `code` (or its status) in `details`, written on its own
/// connection because the caller's transaction rolls back. Only refusals
/// (403, 409, 422) are recorded; not-found and server errors are not. Some
/// refusals answer 422 (e.g. removing the last administrator), so a
/// malformed request answered 422 by a wrapped handler is recorded too. `audit_events` has no foreign keys, so this
/// insert never waits on a row the refused transaction still locks.
pub(crate) async fn record_refusal(
    db: &sqlx::PgPool,
    action: Action,
    actor: &Actor,
    client: &ClientInfo,
    target: (Option<&'static str>, Option<String>),
    refusal: (axum::http::StatusCode, Option<&Value>),
    place: Place<'_>,
) {
    use axum::http::StatusCode;
    let (status, body) = refusal;
    if !matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY
    ) {
        return;
    }
    let code = body
        .and_then(|b| b.get("code"))
        .and_then(Value::as_str)
        .map(|c| crate::sessions::truncate(c, 64));
    record_attempt_at(
        db,
        Event {
            action,
            outcome: Outcome::Denied,
            actor,
            client,
            target_type: target.0,
            target_id: target.1,
            details: Some(serde_json::json!({ "status": status.as_u16(), "code": code })),
        },
        place,
    )
    .await;
}

/// [`record_refusal`] for a handler's result: records `action` as refused
/// when `result` is a refusal answered with a JSON body (`ApiError`).
pub(crate) async fn audit_if_refused<T>(
    db: &sqlx::PgPool,
    action: Action,
    (ctx, client): (&AuthContext, &ClientInfo),
    target: (&'static str, String),
    place: Place<'_>,
    result: &Result<T, (axum::http::StatusCode, axum::Json<Value>)>,
) {
    if let Err((status, axum::Json(body))) = result {
        record_refusal(
            db,
            action,
            &Actor::from_request(ctx),
            client,
            (Some(target.0), Some(target.1)),
            (*status, Some(body)),
            place,
        )
        .await;
    }
}

/// [`record_refusal`] for a finished response (M8), for handlers that may
/// answer a refusal inside `Ok`: when the status is a refusal, the (small)
/// JSON body is read for its `code` and the response is rebuilt unchanged.
/// Refusal bodies are a few hundred bytes; the read is capped at 64 KiB.
pub(crate) async fn audit_refused_response(
    db: &sqlx::PgPool,
    action: Action,
    (ctx, client): (&AuthContext, &ClientInfo),
    target: (&'static str, Option<String>),
    response: axum::response::Response,
) -> axum::response::Response {
    use axum::http::StatusCode;
    let status = response.status();
    if !matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY
    ) {
        return response;
    }
    let (parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(e) => {
            warn!(error = %e, action = action.as_str(), "Refusal body unreadable; not audited");
            return axum::response::Response::from_parts(parts, axum::body::Body::empty());
        }
    };
    let json: Option<Value> = serde_json::from_slice(&bytes).ok();
    record_refusal(
        db,
        action,
        &Actor::from_request(ctx),
        client,
        (Some(target.0), target.1),
        (status, json.as_ref()),
        Place::default(),
    )
    .await;
    axum::response::Response::from_parts(parts, axum::body::Body::from(bytes))
}

/// [`audit_if_refused`] for handlers that answer with a bare status.
pub(crate) async fn audit_if_refused_status<T>(
    db: &sqlx::PgPool,
    action: Action,
    (ctx, client): (&AuthContext, &ClientInfo),
    target: (&'static str, String),
    place: Place<'_>,
    result: &Result<T, axum::http::StatusCode>,
) {
    if let Err(status) = result {
        record_refusal(
            db,
            action,
            &Actor::from_request(ctx),
            client,
            (Some(target.0), Some(target.1)),
            (*status, None),
            place,
        )
        .await;
    }
}

/// [`record_attempt`] for an event that belongs to a project or
/// environment.
pub(crate) async fn record_attempt_at(db: &sqlx::PgPool, event: Event<'_>, place: Place<'_>) {
    let action = event.action;
    let result = match db.acquire().await {
        Ok(mut conn) => record_at(&mut conn, event, place).await,
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        warn!(error = %e, action = action.as_str(), "Could not write audit event");
    }
}

// ---------------------------------------------------------------------------
// Flag changes
// ---------------------------------------------------------------------------

/// A flag change, as `flag_audit_log` (the v0.2 flag history API) stores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlagAction {
    Create,
    Update,
    Delete,
    Promote,
    Archive,
    Unarchive,
}

impl FlagAction {
    /// The `flag_audit_log.action` value.
    fn legacy(self) -> &'static str {
        match self {
            FlagAction::Create => "CREATE",
            FlagAction::Update => "UPDATE",
            FlagAction::Delete => "DELETE",
            FlagAction::Promote => "PROMOTE",
            FlagAction::Archive => "ARCHIVE",
            FlagAction::Unarchive => "UNARCHIVE",
        }
    }

    fn action(self) -> Action {
        match self {
            FlagAction::Create => Action::FlagCreate,
            FlagAction::Update => Action::FlagUpdate,
            FlagAction::Delete => Action::FlagDelete,
            FlagAction::Promote => Action::FlagPromote,
            FlagAction::Archive => Action::FlagArchive,
            FlagAction::Unarchive => Action::FlagUnarchive,
        }
    }
}

/// One flag change to record.
pub(crate) struct FlagChange<'a> {
    pub environment_id: &'a str,
    pub flag_key: &'a str,
    pub action: FlagAction,
    pub before: Option<&'a Value>,
    pub after: Option<&'a Value>,
    /// Context stored in both logs (`flag_audit_log.metadata`, and merged
    /// into `details`): change_request_id, scheduled_change_id, promotion
    /// source, archived.
    pub metadata: Option<&'a Value>,
}

/// Writes a flag change to `flag_audit_log` and `audit_events`, on `conn`
/// (the change's transaction): both commit with the change or neither does.
/// `actor` is who made it take effect (the reviewer of an approved request;
/// [`Actor::system`] for the scheduler).
pub(crate) async fn record_flag(
    conn: &mut PgConnection,
    actor: &Actor,
    client: &ClientInfo,
    change: FlagChange<'_>,
) -> Result<(), sqlx::Error> {
    // The v0.2 history keeps its shape: an email snapshot and the account id
    // of a person or service account; nothing for the server itself.
    let (legacy_email, legacy_id) = if actor.auth_method == Some(SYSTEM) {
        (None, None)
    } else {
        (actor.display.as_deref(), actor.user_id)
    };
    let mut details = Map::new();
    if let Some(Value::Object(meta)) = change.metadata {
        for (k, v) in meta {
            details.insert(k.clone(), v.clone());
        }
    }
    if let Some(before) = change.before {
        details.insert("before".into(), before.clone());
    }
    if let Some(after) = change.after {
        details.insert("after".into(), after.clone());
    }
    // One statement for both rows (one round trip, as a flag change cost
    // before the workspace event existed); `flag_audit_id` links them and is
    // added after bounding, so it is always present.
    sqlx::query(
        "WITH f AS ( \
             INSERT INTO flag_audit_log \
                 (environment_id, flag_key, actor_email, actor_user_id, action, before_data, \
                  after_data, metadata) \
             VALUES ($1::uuid, $2, $3, $4, $5, $6, $7, $8) RETURNING id) \
         INSERT INTO audit_events (actor_type, actor_id, actor_display, auth_method, \
             credential_id, client_ip, user_agent, action, outcome, target_type, target_id, \
             details, project_id, environment_id) \
         SELECT $9, $10, $11, $12, $13, $14::inet, $15, $16, 'success', 'flag', $17, \
             jsonb_set($18::jsonb, '{flag_audit_id}', to_jsonb(f.id)), \
             (SELECT project_id FROM environments WHERE id = $1::uuid), $1::uuid \
         FROM f",
    )
    .bind(change.environment_id)
    .bind(change.flag_key)
    .bind(legacy_email)
    .bind(legacy_id)
    .bind(change.action.legacy())
    .bind(change.before)
    .bind(change.after)
    .bind(change.metadata)
    .bind(actor.actor_type())
    .bind(actor.user_id)
    .bind(
        actor
            .display
            .as_deref()
            .map(|d| crate::sessions::truncate(d, TEXT_MAX)),
    )
    .bind(actor.auth_method)
    .bind(actor.credential_id)
    .bind(client.ip_text())
    .bind(client.user_agent.as_deref())
    .bind(change.action.action().as_str())
    .bind(crate::sessions::truncate(change.flag_key, TEXT_MAX))
    .bind(details_text(Value::Object(details)))
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn action_names_are_unique_namespaced_and_parse_back() {
        let mut names: Vec<&str> = Action::ALL.iter().map(|a| a.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Action::ALL.len(), "duplicate action name");
        for a in Action::ALL {
            assert_eq!(Action::parse(a.as_str()), Some(*a));
            let n = a.as_str();
            assert!(
                [
                    "auth.",
                    "admin.",
                    "token.",
                    "project.",
                    "env.",
                    "sdk_key.",
                    "flag.",
                    "segment.",
                    "experiment.",
                    "schedule.",
                    "change_request.",
                    "webhook.",
                    "integration.",
                    "audit.",
                ]
                .iter()
                .any(|p| n.starts_with(p)),
                "{n}"
            );
        }
        assert_eq!(Action::parse("auth.nope"), None);
    }

    #[test]
    fn every_category_has_actions_and_parses_back() {
        let total: usize = Category::ALL.iter().map(|c| c.actions().len()).sum();
        assert_eq!(total, Action::ALL.len());
        for c in Category::ALL {
            assert!(!c.actions().is_empty(), "{c:?}");
            assert_eq!(Category::parse(c.as_str()), Some(c));
        }
    }

    #[test]
    fn secrets_are_redacted_at_any_depth() {
        // Credential-shaped values are built at run time: a literal would look
        // like a real key to secret scanners.
        let body = "0123456789abcdef".repeat(2);
        let pat = format!("pat_{body}");
        let cgs = format!("cgs_{body}");
        let sdk = ["sk", "live", &body].join("_");
        let out = bound_details(json!({
            "name": "ok",
            "client_secret": "s3cr3t",
            "nested": [{ "password": "x", "new_password": "y", "Authorization": "Bearer abc" }],
            "value": pat,
            "service": cgs,
            "sdk": sdk,
            "prefix": "sk_live_01234567…",
            "header": "Bearer eyJhbGciOi",
            "webhook_url": "https://hooks.example/T000/B000/XXXX",
            "token_id": 7,
            "tokens_revoked": 2,
            "authorization_code": null,
            "code": "sso_required",
        }));
        let text = out.to_string();
        for leaked in [
            "s3cr3t",
            "pat_0123",
            "cgs_0123",
            &sdk[..25],
            "eyJ",
            "hooks.example",
            "\"x\"",
            "\"y\"",
        ] {
            assert!(!text.contains(leaked), "{leaked} in {text}");
        }
        assert_eq!(out["name"], "ok");
        assert_eq!(
            out["prefix"], "sk_live_01234567…",
            "a displayed prefix is kept"
        );
        assert_eq!(out["token_id"], 7);
        assert_eq!(out["tokens_revoked"], 2);
        assert_eq!(
            out["authorization_code"],
            Value::Null,
            "a null secret field stays null"
        );
        assert_eq!(out["code"], "sso_required", "reason codes are kept");
    }

    #[test]
    fn oversized_details_keep_only_small_fields() {
        let big = "v".repeat(DETAILS_MAX);
        let out = bound_details(json!({
            "flag_key": "checkout",
            "flag_audit_id": 42,
            "before": { "description": big },
            "after": { "description": "short" },
        }));
        assert!(json_len(&out) <= DETAILS_MAX);
        assert_eq!(out["truncated"], true);
        assert_eq!(out["flag_key"], "checkout");
        assert_eq!(out["flag_audit_id"], 42);
        assert!(out.get("before").is_none());
        assert!(out["original_bytes"].as_u64().unwrap() > DETAILS_MAX as u64);
        // A small payload is untouched.
        let small = json!({ "a": 1, "b": [1, 2] });
        assert_eq!(bound_details(small.clone()), small);
    }

    #[test]
    fn many_mid_sized_fields_still_fit() {
        let mut m = Map::new();
        for i in 0..100 {
            m.insert(format!("field_{i:03}"), Value::String("x".repeat(500)));
        }
        let out = bound_details(Value::Object(m));
        assert!(json_len(&out) <= DETAILS_MAX, "{}", json_len(&out));
        assert_eq!(out["truncated"], true);
    }

    #[test]
    fn more_secret_names_are_redacted() {
        let out = bound_details(json!({
            "secret_key": "AAEC", "credentials": { "user": "u" }, "client_assertion": "eyJ",
            "signature": "abc", "session_id": "s1", "flag_key": "checkout", "key_id": 3,
        }));
        for k in [
            "secret_key",
            "credentials",
            "client_assertion",
            "signature",
            "session_id",
        ] {
            assert_eq!(out[k], REDACTED, "{k}");
        }
        assert_eq!(out["flag_key"], "checkout");
        assert_eq!(out["key_id"], 3);
    }

    #[test]
    fn deep_nesting_is_capped() {
        let mut v = json!("leaf");
        for _ in 0..100 {
            v = json!({ "n": v });
        }
        let out = bound_details(v).to_string();
        assert!(out.contains("[truncated]") && !out.contains("leaf"));
    }

    #[test]
    fn actor_types() {
        let mut a = Actor::system("scheduler");
        assert_eq!(a.actor_type(), "system");
        a = Actor {
            user_id: Some(3),
            display: None,
            auth_method: Some("service_token"),
            credential_id: Some(1),
        };
        assert_eq!(a.actor_type(), "service");
        a.auth_method = Some("pat");
        assert_eq!(a.actor_type(), "user");
        a.auth_method = Some("session");
        assert_eq!(a.actor_type(), "user");
        a.user_id = None;
        a.auth_method = Some("sdk_key");
        assert_eq!(a.actor_type(), "sdk_key");
        a.auth_method = Some("password");
        assert_eq!(a.actor_type(), "anonymous");
    }
}
