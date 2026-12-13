//! Audit retention (v0.3.0 M6): deletes `audit_events` older than the
//! retention period, in small batches, from one instance at a time.
//!
//! **The period.** `CHECKGATE_AUDIT_RETENTION_DAYS`, when the operator sets
//! it, decides (`0` keeps events forever) and the dashboard shows it as
//! managed by the operator. Otherwise a workspace administrator sets it in
//! the dashboard (`settings` row `audit_retention_days`, at least
//! [`MIN_WORKSPACE_DAYS`]). With neither, events are kept forever (the M0
//! default, v0.2.1 behaviour).
//!
//! **What is deleted.** Rows of `audit_events` whose `occurred_at` (the
//! server's clock) is older than the period. Nothing else: no decision of
//! the server reads `audit_events` (administrator tenure is
//! `users.privileged_since`, revocation lives on the token and session
//! rows, approvals on `change_requests` and `admin_grant_requests`), so
//! deleting history changes no authorization. `flag_audit_log`, the
//! per-flag history the dashboard shows, is not touched (decision M6-3,
//! pending owner review). Rows are deleted, never rewritten; a completed pass
//! that deleted anything records one `audit.retention.purge` event by the
//! `system` actor.
//!
//! **How.** No new worker: the analytics retention loop
//! ([`crate::analytics_retention::run`]) calls [`check_once`] on each tick,
//! after its own check. It takes the same session-level advisory lock, so
//! one maintenance pass runs at a time across the deployment, and runs a
//! pass when [`INTERVAL`] has passed since the last completed one (database
//! time, `settings` row `audit_retention_last_run`). Each batch deletes at
//! most `batch_size` of the oldest rows through `audit_events_time_id`, in
//! its own short transaction with `statement_timeout` and `lock_timeout`;
//! new events (always newer than the cutoff) never wait for it.

use sqlx::{PgPool, pool::PoolConnection, postgres::Postgres};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::audit_events::{self as audit, Action, Outcome};

/// `settings` row holding the workspace retention period, in days.
pub(crate) const SETTING_KEY: &str = "audit_retention_days";
/// `settings` row holding the Unix time of the last completed pass.
const LAST_RUN_KEY: &str = "audit_retention_last_run";
/// Shortest period an administrator can set in the dashboard: deleting
/// recent history must not be a one-click way to hide what just happened.
pub(crate) const MIN_WORKSPACE_DAYS: u32 = 30;
/// Longest period anywhere (ten years).
pub(crate) const MAX_DAYS: u32 = 3650;
/// Minimum time between completed passes.
pub(crate) const INTERVAL: Duration = Duration::from_secs(3600);
const BATCH_PAUSE: Duration = Duration::from_millis(50);
const STATEMENT_TIMEOUT: &str = "30s";
const LOCK_TIMEOUT: &str = "5s";

/// The operator's setting, read once at startup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AuditRetentionConfig {
    /// `None`: not set, the workspace setting decides. `Some(None)`: keep
    /// forever. `Some(Some(days))`: delete after `days`.
    pub operator: Option<Option<u32>>,
}

impl AuditRetentionConfig {
    /// Reads `CHECKGATE_AUDIT_RETENTION_DAYS` (`0` keeps events forever;
    /// otherwise 1 to [`MAX_DAYS`]).
    pub fn from_env() -> Result<Self, String> {
        Self::from_value(std::env::var("CHECKGATE_AUDIT_RETENTION_DAYS").ok())
    }

    fn from_value(value: Option<String>) -> Result<Self, String> {
        let Some(raw) = value else {
            return Ok(Self::default());
        };
        match raw.trim().parse::<u32>() {
            Ok(0) => Ok(Self {
                operator: Some(None),
            }),
            Ok(days) if days <= MAX_DAYS => Ok(Self {
                operator: Some(Some(days)),
            }),
            _ => Err(format!(
                "CHECKGATE_AUDIT_RETENTION_DAYS must be an integer from 0 (keep forever) to {MAX_DAYS}, got {raw:?}"
            )),
        }
    }

    /// Whether no pass can ever delete anything (the operator keeps events
    /// forever): the maintenance loop then skips the audit check.
    pub(crate) fn never_purges(self) -> bool {
        self.operator == Some(None)
    }
}

static CONFIG: std::sync::OnceLock<AuditRetentionConfig> = std::sync::OnceLock::new();

/// Records the operator's setting for the API (once, at startup).
pub(crate) fn install(config: AuditRetentionConfig) {
    if CONFIG.set(config).is_err() {
        warn!("Audit retention configuration installed twice; keeping the first");
    }
}

/// The operator's setting (unset before [`install`]).
pub(crate) fn installed() -> AuditRetentionConfig {
    CONFIG.get().copied().unwrap_or_default()
}

/// Where the period in force comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Operator,
    Workspace,
    Default,
}

impl Source {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Source::Operator => "operator",
            Source::Workspace => "workspace",
            Source::Default => "default",
        }
    }
}

/// The period in force (`None` = keep forever) and where it comes from.
pub(crate) async fn effective_days(
    db: impl sqlx::PgExecutor<'_>,
    config: AuditRetentionConfig,
) -> Result<(Option<u32>, Source), sqlx::Error> {
    if let Some(days) = config.operator {
        return Ok((days, Source::Operator));
    }
    Ok(match workspace_days(db).await? {
        Some(days) => (Some(days), Source::Workspace),
        None => (None, Source::Default),
    })
}

/// The workspace setting. A value out of range (written by hand) counts as
/// unset: keep forever, never delete more than intended.
pub(crate) async fn workspace_days(
    db: impl sqlx::PgExecutor<'_>,
) -> Result<Option<u32>, sqlx::Error> {
    let raw: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = $1")
        .bind(SETTING_KEY)
        .fetch_optional(db)
        .await?;
    Ok(raw
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|d| (MIN_WORKSPACE_DAYS..=MAX_DAYS).contains(d)))
}

/// Serializes changes of the workspace setting (direct saves, approvals of
/// a shorter period) until the caller's transaction ends, on every instance.
pub(crate) async fn lock_setting(conn: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(SETTING_KEY)
        .execute(conn)
        .await
        .map(|_| ())
}

/// Writes the workspace setting (`None` keeps events forever), in the
/// caller's transaction, which holds [`lock_setting`].
pub(crate) async fn write_workspace_days(
    conn: &mut sqlx::PgConnection,
    days: Option<u32>,
) -> Result<(), sqlx::Error> {
    match days {
        Some(days) => {
            sqlx::query(
                "INSERT INTO settings (key, value) VALUES ($1, $2) \
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            )
            .bind(SETTING_KEY)
            .bind(days.to_string())
            .execute(conn)
            .await
        }
        None => {
            sqlx::query("DELETE FROM settings WHERE key = $1")
                .bind(SETTING_KEY)
                .execute(conn)
                .await
        }
    }
    .map(|_| ())
}

/// Whether `after` keeps events for less time than `before` (`None` =
/// forever). A shorter period needs a second administrator's approval
/// (M7); a longer one, or forever, applies at once.
pub(crate) fn is_reduction(before: Option<u32>, after: Option<u32>) -> bool {
    match (before, after) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(before), Some(after)) => after < before,
    }
}

/// When the last pass completed, if one has.
pub(crate) async fn last_run(
    db: impl sqlx::PgExecutor<'_>,
) -> Result<Option<time::OffsetDateTime>, sqlx::Error> {
    let secs: Option<i64> = sqlx::query_scalar(
        "SELECT CASE WHEN value ~ '^[0-9]{1,12}$' THEN value::bigint END \
         FROM settings WHERE key = $1",
    )
    .bind(LAST_RUN_KEY)
    .fetch_optional(db)
    .await?
    .flatten();
    Ok(secs.and_then(|s| time::OffsetDateTime::from_unix_timestamp(s).ok()))
}

/// What a check did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    /// Another instance holds the maintenance lock.
    Busy,
    /// A pass completed within the interval, or events are kept forever.
    NotDue,
    /// A pass ran: rows deleted, and whether shutdown interrupted it.
    Ran { deleted: u64, interrupted: bool },
}

/// Takes the maintenance lock and runs a pass if one is due. Errors are the
/// caller's to log; the lock is always released (or its connection closed).
pub(crate) async fn check_once(
    db: &PgPool,
    config: AuditRetentionConfig,
    interval: Duration,
    batch_size: u32,
    cancel: &CancellationToken,
) -> Result<Check, sqlx::Error> {
    if config.never_purges() {
        return Ok(Check::NotDue);
    }
    let mut conn = db.acquire().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(crate::analytics_retention::LOCK_KEY)
        .fetch_one(&mut *conn)
        .await?;
    if !locked {
        return Ok(Check::Busy);
    }
    let result = locked_check(&mut conn, config, interval, batch_size, cancel).await;
    let released = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(crate::analytics_retention::LOCK_KEY)
        .fetch_one(&mut *conn)
        .await;
    if !matches!(released, Ok(true)) {
        warn!("Could not release the maintenance lock; closing its connection");
        drop(conn.detach());
    }
    result
}

async fn locked_check(
    conn: &mut PoolConnection<Postgres>,
    config: AuditRetentionConfig,
    interval: Duration,
    batch_size: u32,
    cancel: &CancellationToken,
) -> Result<Check, sqlx::Error> {
    let (Some(days), _) = effective_days(&mut **conn, config).await? else {
        return Ok(Check::NotDue);
    };
    let interval_secs = i64::try_from(interval.as_secs()).unwrap_or(i64::MAX);
    let due: bool = sqlx::query_scalar(
        "SELECT COALESCE( \
             (SELECT CASE WHEN value ~ '^[0-9]{1,12}$' THEN value::bigint END \
              FROM settings WHERE key = $1) \
             <= extract(epoch FROM NOW())::bigint - $2, \
             true)",
    )
    .bind(LAST_RUN_KEY)
    .bind(interval_secs)
    .fetch_one(&mut **conn)
    .await?;
    if !due {
        return Ok(Check::NotDue);
    }
    let cutoff: time::OffsetDateTime =
        sqlx::query_scalar("SELECT NOW() - make_interval(days => $1)")
            .bind(i32::try_from(days).unwrap_or(i32::MAX))
            .fetch_one(&mut **conn)
            .await?;
    let (deleted, interrupted) = purge(conn, cutoff, batch_size, cancel).await?;
    if !interrupted {
        let mut tx = sqlx::Connection::begin(&mut **conn).await?;
        sqlx::query(
            "INSERT INTO settings (key, value) \
             VALUES ($1, extract(epoch FROM NOW())::bigint::text) \
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(LAST_RUN_KEY)
        .execute(&mut *tx)
        .await?;
        if deleted > 0 {
            audit::record(
                &mut tx,
                audit::Event {
                    action: Action::AuditRetentionPurge,
                    outcome: Outcome::Success,
                    actor: &audit::Actor::system("audit retention"),
                    client: &crate::sessions::ClientInfo {
                        ip: None,
                        user_agent: None,
                    },
                    target_type: None,
                    target_id: None,
                    details: Some(serde_json::json!({
                        "deleted": deleted,
                        "retention_days": days,
                        "cutoff": cutoff
                            .format(&time::format_description::well_known::Rfc3339)
                            .unwrap_or_default(),
                    })),
                },
            )
            .await?;
        }
        tx.commit().await?;
    }
    Ok(Check::Ran {
        deleted,
        interrupted,
    })
}

/// Deletes every event before `cutoff`, oldest first, batch by batch.
/// Returns how many rows went and whether shutdown stopped it.
pub(crate) async fn purge(
    conn: &mut PoolConnection<Postgres>,
    cutoff: time::OffsetDateTime,
    batch_size: u32,
    cancel: &CancellationToken,
) -> Result<(u64, bool), sqlx::Error> {
    let mut deleted: u64 = 0;
    loop {
        if cancel.is_cancelled() {
            return Ok((deleted, true));
        }
        let mut tx = sqlx::Connection::begin(&mut **conn).await?;
        sqlx::query(&format!(
            "SET LOCAL statement_timeout = '{STATEMENT_TIMEOUT}'"
        ))
        .execute(&mut *tx)
        .await?;
        sqlx::query(&format!("SET LOCAL lock_timeout = '{LOCK_TIMEOUT}'"))
            .execute(&mut *tx)
            .await?;
        let n = sqlx::query(
            "DELETE FROM audit_events WHERE id IN ( \
                 SELECT id FROM audit_events WHERE occurred_at < $1 \
                 ORDER BY occurred_at, id LIMIT $2)",
        )
        .bind(cutoff)
        .bind(i64::from(batch_size))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        deleted = deleted.saturating_add(n);
        if n < u64::from(batch_size) {
            return Ok((deleted, false));
        }
        tokio::select! {
            () = cancel.cancelled() => return Ok((deleted, true)),
            () = tokio::time::sleep(BATCH_PAUSE) => {}
        }
    }
}

/// One maintenance tick's audit part, logging what happened.
pub(crate) async fn tick(
    db: &PgPool,
    config: AuditRetentionConfig,
    batch_size: u32,
    cancel: &CancellationToken,
) {
    match check_once(db, config, INTERVAL, batch_size, cancel).await {
        Ok(Check::Ran {
            deleted,
            interrupted,
        }) => {
            if interrupted {
                info!(
                    deleted,
                    "Audit retention pass interrupted by shutdown; the next check resumes it"
                );
            } else {
                info!(deleted, "Audit retention pass complete");
            }
        }
        Ok(Check::Busy | Check::NotDue) => {}
        Err(e) => error!(error = %e, "Audit retention pass failed; it will be retried"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_shorter_period_is_a_reduction() {
        assert!(is_reduction(None, Some(3650)));
        assert!(is_reduction(Some(90), Some(30)));
        assert!(!is_reduction(Some(30), Some(90)));
        assert!(!is_reduction(Some(30), Some(30)));
        assert!(!is_reduction(Some(30), None));
        assert!(!is_reduction(None, None));
    }

    #[test]
    fn operator_setting() {
        assert_eq!(
            AuditRetentionConfig::from_value(None).unwrap(),
            AuditRetentionConfig { operator: None }
        );
        let forever = AuditRetentionConfig::from_value(Some("0".into())).unwrap();
        assert_eq!(forever.operator, Some(None));
        assert!(forever.never_purges());
        let days = AuditRetentionConfig::from_value(Some(" 7 ".into())).unwrap();
        assert_eq!(days.operator, Some(Some(7)));
        assert!(!days.never_purges());
        for bad in ["-1", "3651", "30d", "", "1e3"] {
            assert!(
                AuditRetentionConfig::from_value(Some(bad.into())).is_err(),
                "{bad}"
            );
        }
    }
}
