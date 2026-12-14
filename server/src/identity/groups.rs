//! Identity provider groups and just-in-time accounts (v0.3.0 M4).
//!
//! - `GET    /api/identity-providers/{id}/provisioning`           settings, mappings, sync status (admin)
//! - `PUT    /api/identity-providers/{id}/provisioning`           change settings (admin, recent sign-in)
//! - `POST   /api/identity-providers/{id}/group-mappings`         map `{claim, value, group_id}` (admin, recent sign-in)
//! - `DELETE /api/identity-providers/{id}/group-mappings/{mid}`   unmap (admin, recent sign-in)
//!
//! **Group mapping.** A mapping says: when this provider's validated
//! `groups` (or `roles`) claim contains `value`, the person is in the
//! Checkgate group. Claims come from the M2 extraction only
//! ([`super::presets::derive`]: the provider's configured claim path, never
//! email or name). Mappings are per provider, so equal values from two
//! providers never match each other's mappings. A group carries project
//! roles only: no claim can make anyone a workspace admin or give emergency
//! access.
//!
//! **Reconciliation** ([`reconcile`]) runs in the sign-in transaction, after
//! the session is created, so the session, the memberships and the audit
//! event commit together:
//!
//! 1. Emergency administrators are skipped: their access never depends on a
//!    provider.
//! 2. A sign-in that started before the last one applied for this person
//!    and provider, or at or before `users.group_sync_not_before` (an
//!    administrator removed external memberships, disabled or reactivated
//!    the account), changes nothing: a sign-in that was already under way
//!    cannot restore what was removed. Both compare this server's clock (the
//!    transaction start), never the provider's `iat`.
//! 3. Every claim a mapping uses must be present and complete. Absent,
//!    invalid, incomplete (Entra ID overage, more than 200 values) or not
//!    configured: the person keeps **no** external membership from this
//!    provider (fail closed; never a partial list). Manual memberships and
//!    direct project roles are never touched.
//! 4. Otherwise the external memberships become exactly the mapped groups,
//!    each valid for `group_grant_hours` (1–720, default 24) from now.
//!    Without a new sign-in they lapse: a personal access token never
//!    renews them, and expired rows grant nothing.
//!
//! **Just-in-time accounts** ([`provision`]) are off by default. With
//! `jit_mode = claim` a person whose validated group or role claim contains
//! one of `jit_values` gets an account at the first sign-in; with
//! `jit_mode = tenant` (Entra ID with a tenant, Google with allowed domains
//! only) everyone the preset's tenant or domain rule admits does. The new
//! account is a workspace member without a password and without project
//! access, unless mapped groups give some. It is never linked to an existing
//! account (an equal email address is refused, not matched), concurrent
//! first sign-ins of one identity create one account (advisory lock on the
//! identity), and a disabled account is never recreated or reactivated
//! (its identity stays linked, so sign-in stops at "disabled").

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::BTreeSet;
use tracing::{error, info, warn};

use super::presets::{ClaimList, ClaimState, Derived, Preset};
use super::providers::{self, Provider};
use crate::api::account::signal_recheck_many;
use crate::audit_events::{self as audit, Action, Outcome};
use crate::auth::AuthContext;
use crate::client_ip::ClientIp;
use crate::sessions::ClientInfo;
use crate::state::AppState;

/// Mappings per provider.
const MAX_MAPPINGS: i64 = 500;
/// Admission values for `jit_mode = claim`.
const MAX_JIT_VALUES: usize = 50;
const MIN_GRANT_HOURS: i32 = 1;
const MAX_GRANT_HOURS: i32 = 720;
/// Recent provisioning and synchronization events shown per provider.
const RECENT_EVENTS: i64 = 50;

type ApiError = (StatusCode, Json<serde_json::Value>);

fn fail(status: StatusCode, msg: &str, code: &str) -> ApiError {
    (
        status,
        Json(serde_json::json!({ "error": msg, "code": code })),
    )
}

fn internal(what: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| {
        error!(error = %e, "{what}");
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal error.",
            "internal",
        )
    }
}

fn rfc3339(t: time::OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

// ── Settings ────────────────────────────────────────────────────────────────

/// Just-in-time provisioning of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JitMode {
    /// No account is created at sign-in (the default).
    Off,
    /// A group or role claim value in `jit_values` admits.
    Claim,
    /// The preset's tenant (Entra ID) or hosted-domain (Google) rule admits.
    Tenant,
}

impl JitMode {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "off" => Self::Off,
            "claim" => Self::Claim,
            "tenant" => Self::Tenant,
            _ => return None,
        })
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Claim => "claim",
            Self::Tenant => "tenant",
        }
    }
}

/// Whether a preset restricts sign-in to one organization strongly enough
/// for `jit_mode = tenant`: Entra ID with a tenant, Google with at least one
/// allowed domain (checked on every token by [`super::presets::derive`]).
fn tenant_restricted(p: &Provider) -> bool {
    match p.preset {
        Preset::Entra => p.tenant_id.is_some(),
        Preset::Google => !p.allowed_domains.is_empty(),
        Preset::Generic | Preset::Kanidm | Preset::Keycloak | Preset::Okta => false,
    }
}

fn claim_configured(p: &Provider, claim: &str) -> bool {
    match claim {
        "groups" => p.groups_claim.is_some(),
        "roles" => p.roles_claim.is_some(),
        _ => false,
    }
}

/// A claim value as the extraction keeps it: 1–256 bytes, no control
/// characters (`presets::extract_list`).
fn valid_value(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= super::presets::MAX_CLAIM_VALUE_LEN
        && !v.chars().any(char::is_control)
}

// ── Membership removal on provider and identity changes ─────────────────────

/// Deletes every external membership from `provider_id` (provider disabled,
/// its identity rules or claims changed); returns the people affected.
pub(crate) async fn drop_provider_memberships(
    conn: &mut sqlx::PgConnection,
    provider_id: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH gone AS (DELETE FROM group_members WHERE provider_id = $1 RETURNING user_id) \
         SELECT DISTINCT user_id FROM gone",
    )
    .bind(provider_id)
    .fetch_all(&mut *conn)
    .await
}

/// The people with external memberships from `provider_id` (before a delete
/// cascades them away).
pub(crate) async fn provider_member_ids(
    conn: &mut sqlx::PgConnection,
    provider_id: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT DISTINCT user_id FROM group_members WHERE provider_id = $1")
        .bind(provider_id)
        .fetch_all(&mut *conn)
        .await
}

/// Deletes one person's external memberships (all providers, or one) and
/// stops older ID tokens from restoring them. Returns how many went.
pub(crate) async fn drop_user_memberships(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
    provider_id: Option<i64>,
) -> Result<u64, sqlx::Error> {
    sqlx::query("UPDATE users SET group_sync_not_before = NOW() WHERE id = $1")
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    Ok(sqlx::query(
        "DELETE FROM group_members WHERE user_id = $1 AND provider_id IS NOT NULL \
           AND ($2::bigint IS NULL OR provider_id = $2)",
    )
    .bind(user_id)
    .bind(provider_id)
    .execute(&mut *conn)
    .await?
    .rows_affected())
}

/// Hourly cleanup: external memberships expired more than a week ago (the
/// dashboard shows recently expired ones). Bounded per pass.
pub(crate) async fn cleanup_expired(db: &sqlx::PgPool) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "DELETE FROM group_members WHERE ctid = ANY (ARRAY( \
             SELECT ctid FROM group_members \
              WHERE expires_at IS NOT NULL AND expires_at < NOW() - interval '7 days' \
              LIMIT 10000))",
    )
    .execute(db)
    .await?
    .rows_affected())
}

// ── Reconciliation at sign-in ───────────────────────────────────────────────

/// Why external memberships were (or were not) applied. Stored in
/// `idp_group_sync.status`; the dashboard explains each in plain words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncStatus {
    /// Applied: the memberships match the mapped claim values.
    Ok,
    /// The provider has no mappings: no external memberships.
    NoMappings,
    /// A mapped claim was not usable: no external memberships (fail closed).
    Claim(ClaimState),
    /// An older ID token than one already applied, or one issued before an
    /// administrator removed memberships: nothing changed.
    StaleToken,
    /// Emergency administrators are never synchronized.
    SkippedEmergency,
}

impl SyncStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NoMappings => "no_mappings",
            Self::Claim(ClaimState::Absent) => "claim_absent",
            Self::Claim(ClaimState::Incomplete) => "claim_incomplete",
            Self::Claim(ClaimState::Invalid) => "claim_invalid",
            Self::Claim(ClaimState::NotConfigured) => "claim_not_configured",
            // Present is never a failure; kept total for the match.
            Self::Claim(ClaimState::Present) => "ok",
            Self::StaleToken => "stale_token",
            Self::SkippedEmergency => "skipped_emergency",
        }
    }

    /// Whether the status means the provider's claim could not be used.
    fn is_claim_problem(self) -> bool {
        matches!(self, Self::Claim(s) if s != ClaimState::Present)
    }
}

/// What a reconciliation did.
#[derive(Debug, Default)]
pub(crate) struct Reconciled {
    /// Groups the person left (their streams must be re-checked).
    pub removed: Vec<i64>,
    pub added: Vec<i64>,
}

/// The groups a claim set maps to, or why none may be used. Pure: the
/// mappings are `(claim, value, group_id)`.
pub(crate) fn mapped_groups(
    mappings: &[(String, String, i64)],
    groups: &ClaimList,
    roles: &ClaimList,
) -> Result<BTreeSet<i64>, SyncStatus> {
    if mappings.is_empty() {
        return Err(SyncStatus::NoMappings);
    }
    let list_of = |claim: &str| if claim == "roles" { roles } else { groups };
    // Every claim a mapping uses must be complete; one unusable claim
    // drops everything (never a partial list).
    for claim in ["groups", "roles"] {
        if mappings.iter().any(|(c, _, _)| c == claim) {
            let state = list_of(claim).state;
            if state != ClaimState::Present {
                return Err(SyncStatus::Claim(state));
            }
        }
    }
    Ok(mappings
        .iter()
        .filter(|(claim, value, _)| list_of(claim).values.iter().any(|v| v == value))
        .map(|(_, _, group)| *group)
        .collect())
}

/// Reconciles `user_id`'s external memberships from `provider` with the
/// claims of a validated sign-in, inside the sign-in transaction (see the
/// module documentation). `actor` attributes the audit event.
pub(crate) async fn reconcile(
    conn: &mut sqlx::PgConnection,
    provider: &Provider,
    user_id: i64,
    derived: &Derived,
    started_at: i64,
    actor: &audit::Actor,
    client: &ClientInfo,
) -> Result<Reconciled, sqlx::Error> {
    // The sign-in transaction's start, by this server's clock (never the
    // provider's `iat`, whose clock may run ahead within the skew).
    let started = time::OffsetDateTime::from_unix_timestamp(started_at)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    // The account row is share-locked by the session start; this reads it.
    let (emergency, not_before): (bool, Option<time::OffsetDateTime>) =
        sqlx::query_as("SELECT emergency_access, group_sync_not_before FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&mut *conn)
            .await?;
    // One synchronization per person and provider at a time.
    sqlx::query(
        "INSERT INTO idp_group_sync (user_id, provider_id, status) VALUES ($1, $2, 'pending') \
         ON CONFLICT (user_id, provider_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(provider.id)
    .execute(&mut *conn)
    .await?;
    let last: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "SELECT sign_in_started_at FROM idp_group_sync WHERE user_id = $1 AND provider_id = $2 \
         FOR UPDATE",
    )
    .bind(user_id)
    .bind(provider.id)
    .fetch_one(&mut *conn)
    .await?;

    let decided: Result<BTreeSet<i64>, SyncStatus> = if emergency {
        Err(SyncStatus::SkippedEmergency)
    } else if last.is_some_and(|l| started < l) || not_before.is_some_and(|n| started <= n) {
        Err(SyncStatus::StaleToken)
    } else {
        let mappings: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT claim, value, group_id FROM idp_group_mappings WHERE provider_id = $1",
        )
        .bind(provider.id)
        .fetch_all(&mut *conn)
        .await?;
        mapped_groups(&mappings, &derived.groups, &derived.roles)
    };

    let mut result = Reconciled::default();
    let status = match &decided {
        Ok(_) => SyncStatus::Ok,
        Err(s) => *s,
    };
    // Skipped and stale: nothing changes, not even the recorded token.
    if !matches!(
        status,
        SyncStatus::SkippedEmergency | SyncStatus::StaleToken
    ) {
        let target: Vec<i64> = decided.clone().unwrap_or_default().into_iter().collect();
        result.removed = sqlx::query_scalar(
            "DELETE FROM group_members WHERE user_id = $1 AND provider_id = $2 \
               AND NOT (group_id = ANY ($3)) RETURNING group_id",
        )
        .bind(user_id)
        .bind(provider.id)
        .bind(&target)
        .fetch_all(&mut *conn)
        .await?;
        // Renew those kept; add the new ones. `xmax = 0` tells an insert
        // from an update.
        let rows: Vec<(i64, bool)> = sqlx::query_as(
            "INSERT INTO group_members (group_id, user_id, provider_id, expires_at) \
             SELECT g, $2, $3, NOW() + make_interval(hours => $4) FROM unnest($1::bigint[]) g \
             ON CONFLICT (group_id, user_id, provider_id) WHERE provider_id IS NOT NULL \
             DO UPDATE SET expires_at = EXCLUDED.expires_at \
             RETURNING group_id, (xmax = 0) AS inserted",
        )
        .bind(&target)
        .bind(user_id)
        .bind(provider.id)
        .bind(provider.group_grant_hours)
        .fetch_all(&mut *conn)
        .await?;
        result.added = rows
            .into_iter()
            .filter_map(|(g, inserted)| inserted.then_some(g))
            .collect();
        sqlx::query(
            "UPDATE idp_group_sync SET sign_in_started_at = $3, synced_at = NOW(), status = $4, \
                    groups = $5 \
             WHERE user_id = $1 AND provider_id = $2",
        )
        .bind(user_id)
        .bind(provider.id)
        .bind(started)
        .bind(status.as_str())
        .bind(i32::try_from(target.len()).unwrap_or(i32::MAX))
        .execute(&mut *conn)
        .await?;
    } else {
        sqlx::query(
            "UPDATE idp_group_sync SET synced_at = NOW(), status = $3 \
             WHERE user_id = $1 AND provider_id = $2",
        )
        .bind(user_id)
        .bind(provider.id)
        .bind(status.as_str())
        .execute(&mut *conn)
        .await?;
    }
    let changed = !result.added.is_empty() || !result.removed.is_empty();
    if changed || (status != SyncStatus::Ok && status != SyncStatus::NoMappings) {
        if status.is_claim_problem() {
            warn!(user_id, provider = %provider.slug, status = status.as_str(),
                "Group claim not usable: external group memberships removed");
        }
        audit::record(
            conn,
            audit::Event {
                action: Action::GroupSync,
                outcome: Outcome::Success,
                actor,
                client,
                target_type: Some("user"),
                target_id: Some(user_id.to_string()),
                details: Some(serde_json::json!({
                    "provider": provider.slug,
                    "status": status.as_str(),
                    "added": result.added,
                    "removed": result.removed,
                })),
            },
        )
        .await?;
    }
    Ok(result)
}

// ── Just-in-time provisioning ───────────────────────────────────────────────

/// Why an identity without an account did not get one. Codes are stored in
/// the audit event; the dashboard explains them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rejection {
    /// Provisioning is off for this provider (the default).
    Off,
    /// No admission value in the person's group or role claims.
    NotAdmitted,
    /// The group or role claim admission depends on was not usable.
    ClaimUnusable,
    /// The ID token had no email address with `email_verified: true`
    /// (accounts need one; `/userinfo` addresses never count).
    EmailMissing,
    /// An account with this email already exists: it is never linked
    /// automatically.
    EmailInUse,
}

impl Rejection {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Off => "jit_off",
            Self::NotAdmitted => "jit_not_admitted",
            Self::ClaimUnusable => "jit_claim_unusable",
            Self::EmailMissing => "jit_email_missing",
            Self::EmailInUse => "jit_email_in_use",
        }
    }
}

/// Whether `derived` is admitted by the provider's rule. Pure.
pub(crate) fn admit(
    mode: JitMode,
    values: &[String],
    tenant_ok: bool,
    derived: &Derived,
) -> Result<(), Rejection> {
    match mode {
        JitMode::Off => Err(Rejection::Off),
        // The preset rule already refused other tenants or domains before
        // this point (`presets::derive`); `tenant_ok` says the provider is
        // configured to restrict them at all.
        JitMode::Tenant => {
            if tenant_ok {
                Ok(())
            } else {
                Err(Rejection::Off)
            }
        }
        JitMode::Claim => {
            if values.is_empty() {
                return Err(Rejection::Off);
            }
            let lists = [&derived.groups, &derived.roles];
            let usable: Vec<&ClaimList> = lists
                .into_iter()
                .filter(|l| l.state == ClaimState::Present)
                .collect();
            if usable.is_empty() {
                return Err(Rejection::ClaimUnusable);
            }
            let admitted = usable
                .iter()
                .any(|l| l.values.iter().any(|v| values.contains(v)));
            if admitted {
                Ok(())
            } else if lists_incomplete(derived) {
                // A value may be among those left out: never decide from a
                // partial list.
                Err(Rejection::ClaimUnusable)
            } else {
                Err(Rejection::NotAdmitted)
            }
        }
    }
}

fn lists_incomplete(d: &Derived) -> bool {
    [d.groups.state, d.roles.state]
        .iter()
        .any(|s| matches!(s, ClaimState::Incomplete | ClaimState::Invalid))
}

/// Serializes first sign-ins of one identity across instances (taken before
/// the identity lookup, only for providers with provisioning on).
pub(crate) async fn lock_identity(
    conn: &mut sqlx::PgConnection,
    issuer: &str,
    subject: &str,
) -> Result<(), sqlx::Error> {
    // A separator that cannot occur in an issuer URL: only the lock's
    // granularity depends on it, never authorization.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ' ' || $2, 4))")
        .bind(issuer)
        .bind(subject)
        .execute(&mut *conn)
        .await
        .map(|_| ())
}

/// Creates an account for an identity that has none, when the provider
/// admits it; links the identity. Inside the sign-in transaction, after
/// [`lock_identity`]. `Ok(Err(_))` is a refusal (nothing written).
pub(crate) async fn provision(
    conn: &mut sqlx::PgConnection,
    provider: &Provider,
    derived: &Derived,
    email: Option<&str>,
    name: Option<&str>,
) -> Result<Result<(i64, String), Rejection>, sqlx::Error> {
    if let Err(r) = admit(
        provider.jit_mode,
        &provider.jit_values,
        tenant_restricted(provider),
        derived,
    ) {
        return Ok(Err(r));
    }
    let Some(email) = email
        .map(|e| e.trim().to_lowercase())
        .filter(|e| e.len() <= 320 && e.contains('@') && !e.chars().any(char::is_whitespace))
    else {
        return Ok(Err(Rejection::EmailMissing));
    };
    let display = name.map(str::trim).filter(|n| !n.is_empty()).map_or_else(
        || email.split('@').next().unwrap_or_default().to_string(),
        |n| crate::sessions::truncate(n, 100),
    );
    // Never linked to an existing account: an equal address is refused.
    let user_id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO users (name, email, role, password_hash, provisioned_by_provider) \
         VALUES ($1, $2, 'viewer', NULL, $3) ON CONFLICT (email) DO NOTHING RETURNING id",
    )
    .bind(&display)
    .bind(&email)
    .bind(provider.id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(user_id) = user_id else {
        return Ok(Err(Rejection::EmailInUse));
    };
    sqlx::query(
        "INSERT INTO user_identities \
             (user_id, provider_id, issuer, subject, email_at_link, subject_strategy) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(user_id)
    .bind(provider.id)
    .bind(&provider.issuer)
    .bind(&derived.subject_key)
    .bind(&email)
    .bind(provider.subject_strategy.as_str())
    .execute(&mut *conn)
    .await?;
    Ok(Ok((user_id, email)))
}

// ── Administration ──────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct MappingView {
    id: i64,
    claim: String,
    value: String,
    group_id: i64,
    group_name: String,
}

#[derive(Serialize)]
pub struct SyncCount {
    status: String,
    people: i64,
}

#[derive(Serialize)]
pub struct RecentEvent {
    at: String,
    action: String,
    outcome: String,
    user_id: Option<String>,
    status: Option<String>,
    reason: Option<String>,
    added: i64,
    removed: i64,
}

#[derive(Serialize)]
pub struct ProvisioningView {
    provider_id: i64,
    slug: String,
    preset: &'static str,
    jit_mode: &'static str,
    jit_values: Vec<String>,
    group_grant_hours: i32,
    /// Which claims mappings and admission can use.
    groups_claim: Option<String>,
    roles_claim: Option<String>,
    /// Whether `jit_mode = tenant` is possible (Entra ID tenant, Google
    /// domains).
    tenant_restricted: bool,
    mappings: Vec<MappingView>,
    sync: Vec<SyncCount>,
    recent: Vec<RecentEvent>,
}

fn admin_of(ctx: &AuthContext) -> Result<crate::auth::SessionClaims, ApiError> {
    crate::auth::get_session_claims(ctx)
        .filter(crate::authz::is_workspace_admin)
        .ok_or_else(|| {
            fail(
                StatusCode::FORBIDDEN,
                "Only workspace administrators can manage sign-in providers.",
                "forbidden",
            )
        })
}

async fn load(db: &sqlx::PgPool, id: i64) -> Result<Provider, ApiError> {
    providers::by_id(db, id)
        .await
        .map_err(internal("Provider lookup failed"))?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Not found.", "not_found"))
}

/// The provider row locked `FOR UPDATE`: sign-ins through it (which take
/// it `FOR SHARE`) wait, so none reconciles with the old mappings after
/// this change commits.
async fn lock(conn: &mut sqlx::PgConnection, id: i64) -> Result<Provider, ApiError> {
    let row = sqlx::query(&format!(
        "SELECT {} FROM identity_providers WHERE id = $1 FOR UPDATE",
        providers::SELECT_COLUMNS
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal("Failed to lock the provider"))?;
    row.as_ref()
        .and_then(Provider::from_row)
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Not found.", "not_found"))
}

/// `GET /api/identity-providers/{id}/provisioning`.
pub async fn get_provisioning(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(id): Path<i64>,
) -> Result<Json<ProvisioningView>, ApiError> {
    admin_of(&ctx)?;
    let p = load(&state.db, id).await?;
    let mappings = sqlx::query(
        "SELECT x.id, x.claim, x.value, x.group_id, g.name FROM idp_group_mappings x \
         JOIN groups g ON g.id = x.group_id WHERE x.provider_id = $1 \
         ORDER BY x.claim, x.value, lower(g.name)",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to list mappings"))?
    .iter()
    .map(|r| MappingView {
        id: r.get("id"),
        claim: r.get("claim"),
        value: r.get("value"),
        group_id: r.get("group_id"),
        group_name: r.get("name"),
    })
    .collect();
    let sync = sqlx::query(
        "SELECT status, count(*) AS people FROM idp_group_sync WHERE provider_id = $1 \
         GROUP BY status ORDER BY status",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to count synchronizations"))?
    .iter()
    .map(|r| SyncCount {
        status: r.get("status"),
        people: r.get("people"),
    })
    .collect();
    // Recent provisioning and synchronization events of this provider
    // (time index, newest first, bounded).
    let recent = sqlx::query(
        "SELECT occurred_at, action, outcome, target_id, details->>'status' AS status, \
                details->>'reason' AS reason, \
                COALESCE(jsonb_array_length(CASE WHEN jsonb_typeof(details->'added') = 'array' \
                    THEN details->'added' END), 0) AS added, \
                COALESCE(jsonb_array_length(CASE WHEN jsonb_typeof(details->'removed') = 'array' \
                    THEN details->'removed' END), 0) AS removed \
         FROM audit_events \
         WHERE action IN ('auth.sso.provision', 'auth.sso.group_sync') \
           AND details->>'provider' = $1 \
           AND occurred_at > NOW() - interval '30 days' \
         ORDER BY occurred_at DESC LIMIT $2",
    )
    .bind(&p.slug)
    .bind(RECENT_EVENTS)
    .fetch_all(&state.db)
    .await
    .map_err(internal("Failed to read recent events"))?
    .iter()
    .map(|r| RecentEvent {
        at: rfc3339(r.get("occurred_at")),
        action: r.get("action"),
        outcome: r.get("outcome"),
        user_id: r.get("target_id"),
        status: r.get("status"),
        reason: r.get("reason"),
        added: i64::from(r.get::<i32, _>("added")),
        removed: i64::from(r.get::<i32, _>("removed")),
    })
    .collect();
    Ok(Json(ProvisioningView {
        provider_id: p.id,
        slug: p.slug.clone(),
        preset: p.preset.as_str(),
        jit_mode: p.jit_mode.as_str(),
        jit_values: p.jit_values.clone(),
        group_grant_hours: p.group_grant_hours,
        groups_claim: p.groups_claim.clone(),
        roles_claim: p.roles_claim.clone(),
        tenant_restricted: tenant_restricted(&p),
        mappings,
        sync,
        recent,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisioningInput {
    jit_mode: String,
    #[serde(default)]
    jit_values: Vec<String>,
    group_grant_hours: i32,
}

/// `PUT /api/identity-providers/{id}/provisioning`.
pub async fn put_provisioning(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ProvisioningInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (claims, session_id) =
        super::policy::require_recent_admin_for(&state, &ctx, "provisioning settings").await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mode = JitMode::parse(&input.jit_mode).ok_or_else(|| {
        fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Choose off, claim or tenant.",
            "invalid_mode",
        )
    })?;
    if !(MIN_GRANT_HOURS..=MAX_GRANT_HOURS).contains(&input.group_grant_hours) {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Group access from the provider must last between 1 and 720 hours.",
            "invalid_hours",
        ));
    }
    let mut values: Vec<String> = Vec::new();
    for v in &input.jit_values {
        let v = v.trim();
        if !valid_value(v) {
            return Err(fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Each admission value must be 1 to 256 characters.",
                "invalid_value",
            ));
        }
        if !values.iter().any(|x| x == v) {
            values.push(v.to_string());
        }
    }
    if values.len() > MAX_JIT_VALUES {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Give at most 50 admission values.",
            "too_many_values",
        ));
    }
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let p = lock(&mut tx, id).await?;
    match mode {
        JitMode::Off => values.clear(),
        JitMode::Claim => {
            if values.is_empty() {
                return Err(fail(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Name at least one group or role value that admits new accounts.",
                    "values_required",
                ));
            }
            if p.groups_claim.is_none() && p.roles_claim.is_none() {
                return Err(fail(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "This provider has no group or role claim configured, so it cannot admit by claim.",
                    "no_claim",
                ));
            }
        }
        JitMode::Tenant => {
            if !tenant_restricted(&p) {
                return Err(fail(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Admitting a whole organization needs Microsoft Entra ID with a tenant, or Google Workspace with allowed domains.",
                    "tenant_required",
                ));
            }
            values.clear();
        }
    }
    sqlx::query(
        "UPDATE identity_providers SET jit_mode = $2, jit_values = $3, group_grant_hours = $4 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(mode.as_str())
    .bind(&values)
    .bind(input.group_grant_hours)
    .execute(&mut *tx)
    .await
    .map_err(internal("Failed to update provisioning"))?;
    // A shorter validity applies to memberships already given (streams
    // notice the earlier expiry at their periodic recheck).
    if input.group_grant_hours < p.group_grant_hours {
        sqlx::query(
            "UPDATE group_members SET expires_at = NOW() + make_interval(hours => $2) \
             WHERE provider_id = $1 AND expires_at > NOW() + make_interval(hours => $2)",
        )
        .bind(id)
        .bind(input.group_grant_hours)
        .execute(&mut *tx)
        .await
        .map_err(internal("Failed to shorten memberships"))?;
    }
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::ProvisioningUpdate,
            outcome: Outcome::Success,
            actor: &crate::api::account::user_actor(&claims, session_id),
            client: &client,
            target_type: Some("identity_provider"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({
                "provider": p.slug,
                "before": { "jit_mode": p.jit_mode.as_str(), "jit_values": p.jit_values,
                            "group_grant_hours": p.group_grant_hours },
                "after": { "jit_mode": mode.as_str(), "jit_values": values,
                           "group_grant_hours": input.group_grant_hours },
            })),
        },
    )
    .await
    .map_err(internal("Failed to audit provisioning"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit provisioning"))?;
    info!(provider = %p.slug, jit = mode.as_str(), hours = input.group_grant_hours, "Provisioning updated");
    Ok(Json(serde_json::json!({
        "jit_mode": mode.as_str(), "jit_values": values,
        "group_grant_hours": input.group_grant_hours,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MappingInput {
    claim: String,
    value: String,
    group_id: i64,
}

/// `POST /api/identity-providers/{id}/group-mappings`.
pub async fn create_mapping(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<MappingInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let (claims, session_id) =
        super::policy::require_recent_admin_for(&state, &ctx, "group mappings").await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let value = input.value.trim().to_string();
    if !matches!(input.claim.as_str(), "groups" | "roles") {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Map a value of the groups or roles claim.",
            "invalid_claim",
        ));
    }
    if !valid_value(&value) {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The value must be 1 to 256 characters.",
            "invalid_value",
        ));
    }
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let p = lock(&mut tx, id).await?;
    if !claim_configured(&p, &input.claim) {
        let msg = if p.preset == Preset::Google {
            "Google Workspace does not send groups to sign-in. Add people to groups by hand."
        } else {
            "This provider has no such claim configured. Set the claim in the provider settings first."
        };
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            msg,
            "claim_not_configured",
        ));
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM idp_group_mappings WHERE provider_id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(internal("Failed to count mappings"))?;
    if count >= MAX_MAPPINGS {
        return Err(fail(
            StatusCode::CONFLICT,
            "This provider has the most mappings it can have (500).",
            "mapping_limit",
        ));
    }
    let group: Option<String> =
        sqlx::query_scalar("SELECT name FROM groups WHERE id = $1 FOR SHARE")
            .bind(input.group_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal("Failed to read the group"))?;
    let Some(group_name) = group else {
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "That group does not exist.",
            "unknown_group",
        ));
    };
    let mapping_id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO idp_group_mappings (provider_id, claim, value, group_id, created_by) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(id)
    .bind(&input.claim)
    .bind(&value)
    .bind(input.group_id)
    .bind(claims.user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to create the mapping"))?;
    let Some(mapping_id) = mapping_id else {
        return Err(fail(
            StatusCode::CONFLICT,
            "This value is already mapped to that group.",
            "mapping_exists",
        ));
    };
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::GroupMappingCreate,
            outcome: Outcome::Success,
            actor: &crate::api::account::user_actor(&claims, session_id),
            client: &client,
            target_type: Some("identity_provider"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({
                "provider": p.slug, "mapping_id": mapping_id, "claim": input.claim,
                "value": value, "group_id": input.group_id,
            })),
        },
    )
    .await
    .map_err(internal("Failed to audit the mapping"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the mapping"))?;
    info!(provider = %p.slug, mapping_id, group_id = input.group_id, "Group mapping created");
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "id": mapping_id, "claim": input.claim, "value": value,
            "group_id": input.group_id, "group_name": group_name,
        })),
    ))
}

/// `DELETE /api/identity-providers/{id}/group-mappings/{mapping_id}`. The
/// external memberships of that group from this provider end at once
/// (whichever mapping gave them): people still matched by another mapping
/// get them back at their next sign-in.
pub async fn delete_mapping(
    State(state): State<AppState>,
    ctx: AuthContext,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((id, mapping_id)): Path<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let (claims, session_id) =
        super::policy::require_recent_admin_for(&state, &ctx, "group mappings").await?;
    let client = ClientInfo::from_parts(Some(ip), &headers);
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(internal("Failed to begin transaction"))?;
    let p = lock(&mut tx, id).await?;
    let removed: Option<(String, String, i64)> = sqlx::query_as(
        "DELETE FROM idp_group_mappings WHERE id = $1 AND provider_id = $2 \
         RETURNING claim, value, group_id",
    )
    .bind(mapping_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal("Failed to delete the mapping"))?;
    let Some((claim, value, group_id)) = removed else {
        return Err(fail(StatusCode::NOT_FOUND, "Not found.", "not_found"));
    };
    let people: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM group_members WHERE provider_id = $1 AND group_id = $2 RETURNING user_id",
    )
    .bind(id)
    .bind(group_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(internal("Failed to remove mapped memberships"))?;
    audit::record(
        &mut tx,
        audit::Event {
            action: Action::GroupMappingDelete,
            outcome: Outcome::Success,
            actor: &crate::api::account::user_actor(&claims, session_id),
            client: &client,
            target_type: Some("identity_provider"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({
                "provider": p.slug, "mapping_id": mapping_id, "claim": claim, "value": value,
                "group_id": group_id, "memberships_removed": people.len(),
            })),
        },
    )
    .await
    .map_err(internal("Failed to audit the mapping removal"))?;
    tx.commit()
        .await
        .map_err(internal("Failed to commit the mapping removal"))?;
    info!(provider = %p.slug, mapping_id, removed = people.len(), "Group mapping deleted");
    signal_recheck_many(&state, &people).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests {
    use super::*;

    fn list(state: ClaimState, values: &[&str]) -> ClaimList {
        ClaimList {
            state,
            values: values.iter().map(|v| (*v).to_string()).collect(),
        }
    }

    fn derived(groups: ClaimList, roles: ClaimList) -> Derived {
        Derived {
            subject_key: "s".into(),
            tenant: None,
            hosted_domain: None,
            groups,
            roles,
        }
    }

    fn m(claim: &str, value: &str, group: i64) -> (String, String, i64) {
        (claim.into(), value.into(), group)
    }

    #[test]
    fn mapping_is_exact_and_per_claim() {
        let maps = [
            m("groups", "/eng", 1),
            m("groups", "/ops", 2),
            m("roles", "Release", 3),
        ];
        let g = list(ClaimState::Present, &["/eng", "/ENG", "/sales"]);
        let r = list(ClaimState::Present, &["release"]);
        // Case matters; a roles value never matches a groups mapping.
        assert_eq!(mapped_groups(&maps, &g, &r).unwrap(), BTreeSet::from([1]));
        let r = list(ClaimState::Present, &["Release", "/ops"]);
        assert_eq!(
            mapped_groups(&maps, &g, &r).unwrap(),
            BTreeSet::from([1, 3])
        );
    }

    #[test]
    fn unusable_claims_fail_closed() {
        let maps = [m("groups", "/eng", 1), m("roles", "Release", 3)];
        let ok = list(ClaimState::Present, &["/eng", "Release"]);
        for bad in [
            ClaimState::Absent,
            ClaimState::Incomplete,
            ClaimState::Invalid,
            ClaimState::NotConfigured,
        ] {
            // A partial list (overage) is never used, even for values it has.
            let broken = list(bad, &["/eng"]);
            assert_eq!(
                mapped_groups(&maps, &broken, &ok),
                Err(SyncStatus::Claim(bad))
            );
            assert_eq!(
                mapped_groups(&maps, &ok, &broken),
                Err(SyncStatus::Claim(bad))
            );
        }
        // A claim no mapping uses does not matter.
        let only_groups = [m("groups", "/eng", 1)];
        let broken = list(ClaimState::Incomplete, &[]);
        assert_eq!(
            mapped_groups(&only_groups, &ok, &broken).unwrap(),
            BTreeSet::from([1])
        );
        assert_eq!(mapped_groups(&[], &ok, &ok), Err(SyncStatus::NoMappings));
    }

    #[test]
    fn an_empty_present_list_removes_everything() {
        let maps = [m("groups", "/eng", 1)];
        let empty = list(ClaimState::Present, &[]);
        assert!(mapped_groups(&maps, &empty, &empty).unwrap().is_empty());
    }

    #[test]
    fn admission_rules() {
        let vals = vec!["checkgate-users".to_string()];
        let present = derived(
            list(ClaimState::Present, &["checkgate-users", "x"]),
            list(ClaimState::NotConfigured, &[]),
        );
        assert_eq!(
            admit(JitMode::Off, &vals, true, &present),
            Err(Rejection::Off)
        );
        assert_eq!(admit(JitMode::Claim, &vals, false, &present), Ok(()));
        assert_eq!(
            admit(JitMode::Claim, &[], false, &present),
            Err(Rejection::Off)
        );
        let other = derived(
            list(ClaimState::Present, &["x"]),
            list(ClaimState::NotConfigured, &[]),
        );
        assert_eq!(
            admit(JitMode::Claim, &vals, false, &other),
            Err(Rejection::NotAdmitted)
        );
        // Overage: the admitting value could be among those left out.
        let overage = derived(
            list(ClaimState::Present, &["x"]),
            list(ClaimState::Incomplete, &[]),
        );
        assert_eq!(
            admit(JitMode::Claim, &vals, false, &overage),
            Err(Rejection::ClaimUnusable)
        );
        let none = derived(
            list(ClaimState::Absent, &[]),
            list(ClaimState::NotConfigured, &[]),
        );
        assert_eq!(
            admit(JitMode::Claim, &vals, false, &none),
            Err(Rejection::ClaimUnusable)
        );
        // Tenant admission only where the preset restricts the tenant.
        assert_eq!(admit(JitMode::Tenant, &[], true, &none), Ok(()));
        assert_eq!(
            admit(JitMode::Tenant, &[], false, &none),
            Err(Rejection::Off)
        );
    }

    #[test]
    fn modes_round_trip() {
        for m in [JitMode::Off, JitMode::Claim, JitMode::Tenant] {
            assert_eq!(JitMode::parse(m.as_str()), Some(m));
        }
        assert_eq!(JitMode::parse("on"), None);
        assert!(valid_value("/checkgate/release"));
        assert!(!valid_value(""));
        assert!(!valid_value(&"x".repeat(257)));
        assert!(!valid_value("a\nb"));
    }
}
