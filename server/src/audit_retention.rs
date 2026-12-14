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

use rand::RngExt as _;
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
/// This process's key among the [`PIN_PREFIX`] rows.
static INSTANCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Records the operator's setting for the API (once, at startup).
pub(crate) fn install(config: AuditRetentionConfig) {
    if CONFIG.set(config).is_err() {
        warn!("Audit retention configuration installed twice; keeping the first");
    }
}

// ---------------------------------------------------------------------------
// Every instance's operator setting (review M8, F7)
// ---------------------------------------------------------------------------
//
// `CHECKGATE_AUDIT_RETENTION_DAYS` is read by each process. Replicas started
// with different values (one pinned, one not) would disagree: the unpinned
// one lets an administrator change a period the pinned one ignores, and
// whichever runs the next pass decides what is deleted. So each instance
// records its setting in `settings` (one row per process, refreshed every
// [`PIN_REFRESH`], deleted at graceful shutdown), and:
//
// - the workspace setting cannot be changed (`409 operator_managed`) while
//   any live instance is pinned;
// - a retention pass runs only while every live instance recorded the same
//   setting as the one running it (otherwise nothing is deleted, and a
//   warning says why).
//
// A row counts as live for [`PIN_FRESH`] after its last refresh (database
// clock): 24 times the refresh period, so a database outage of up to a day
// never makes a running pinned instance look gone (the unsafe direction),
// while a crashed instance stops counting after a day (deletions and
// changes wait until then: the safe direction).

/// Prefix of the `settings` rows recording each instance's setting.
const PIN_PREFIX: &str = "audit_retention_pin:";
/// How often an instance refreshes its row.
const PIN_REFRESH: Duration = Duration::from_secs(3600);
/// How long a row counts after its last refresh.
const PIN_FRESH: Duration = Duration::from_secs(24 * 3600);

/// An instance's setting as recorded: `None` not pinned, `Some(None)` keep
/// forever, `Some(Some(days))`.
type Pin = Option<Option<u32>>;

fn pin_text(pin: Pin) -> String {
    match pin {
        None => "none".to_string(),
        Some(None) => "forever".to_string(),
        Some(Some(days)) => days.to_string(),
    }
}

/// `<pin>@<unix seconds>`; `None` for anything else (written by hand, or
/// by a newer release): such a row is ignored.
fn parse_pin_row(value: &str) -> Option<(Pin, i64)> {
    let (pin, at) = value.split_once('@')?;
    let at = at.parse::<i64>().ok()?;
    let pin = match pin {
        "none" => None,
        "forever" => Some(None),
        days => Some(Some(
            days.parse::<u32>()
                .ok()
                .filter(|d| (1..=MAX_DAYS).contains(d))?,
        )),
    };
    Some((pin, at))
}

/// This process's row key.
fn instance_key() -> String {
    let id = INSTANCE.get_or_init(|| {
        let mut bytes = [0u8; 8];
        rand::rng().fill(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    });
    format!("{PIN_PREFIX}{id}")
}

/// Records (or refreshes) this instance's setting.
pub(crate) async fn record_pin(
    db: &PgPool,
    config: AuditRetentionConfig,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO settings (key, value) \
         VALUES ($1, $2 || '@' || extract(epoch FROM NOW())::bigint::text) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(instance_key())
    .bind(pin_text(config.operator))
    .execute(db)
    .await
    .map(|_| ())
}

/// The settings recorded by the other live instances. Rows past
/// [`PIN_FRESH`] are skipped.
pub(crate) async fn peer_pins(db: impl sqlx::PgExecutor<'_>) -> Result<Vec<Pin>, sqlx::Error> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT key, value, extract(epoch FROM NOW())::bigint FROM settings \
         WHERE starts_with(key, $1) AND key <> $2",
    )
    .bind(PIN_PREFIX)
    .bind(instance_key())
    .fetch_all(db)
    .await?;
    let fresh = i64::try_from(PIN_FRESH.as_secs()).unwrap_or(i64::MAX);
    Ok(rows
        .iter()
        .filter_map(|(_, value, now)| {
            let (pin, at) = parse_pin_row(value)?;
            (now.saturating_sub(at) <= fresh).then_some(pin)
        })
        .collect())
}

/// Whether the workspace setting is managed by an operator: this instance
/// is pinned, or another live one is.
pub(crate) fn operator_managed(own: Pin, peers: &[Pin]) -> bool {
    own.is_some() || peers.iter().any(Option::is_some)
}

/// Whether a pass may run on an instance set up with `own`: every other
/// live instance recorded the same setting.
pub(crate) fn pins_agree(own: Pin, peers: &[Pin]) -> bool {
    peers.iter().all(|p| *p == own)
}

/// [`operator_managed`] for this instance, read now.
pub(crate) async fn is_operator_managed(
    db: impl sqlx::PgExecutor<'_>,
) -> Result<bool, sqlx::Error> {
    let own = installed().operator;
    if own.is_some() {
        return Ok(true);
    }
    Ok(operator_managed(own, &peer_pins(db).await?))
}

/// Refreshes this instance's row every [`PIN_REFRESH`], removes rows past
/// [`PIN_FRESH`], and deletes its own row when `cancel` fires.
pub async fn run_pin_heartbeat(
    db: PgPool,
    config: AuditRetentionConfig,
    cancel: CancellationToken,
) {
    loop {
        if let Err(e) = record_pin(&db, config).await {
            warn!(error = %e, "Could not record this instance's audit retention setting; retrying");
        }
        if let Err(e) = sqlx::query(
            "DELETE FROM settings WHERE starts_with(key, $1) AND key <> $2 \
             AND CASE WHEN value ~ '@[0-9]{1,12}$' \
                      THEN substring(value FROM '@([0-9]{1,12})$')::bigint \
                           < extract(epoch FROM NOW())::bigint - $3 \
                      ELSE true END",
        )
        .bind(PIN_PREFIX)
        .bind(instance_key())
        .bind(i64::try_from(PIN_FRESH.as_secs()).unwrap_or(i64::MAX))
        .execute(&db)
        .await
        {
            warn!(error = %e, "Could not remove stale audit retention settings");
        }
        tokio::select! {
            () = cancel.cancelled() => break,
            () = tokio::time::sleep(PIN_REFRESH) => {}
        }
    }
    if let Err(e) = sqlx::query("DELETE FROM settings WHERE key = $1")
        .bind(instance_key())
        .execute(&db)
        .await
    {
        warn!(error = %e, "Could not remove this instance's audit retention setting");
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
    let peers = peer_pins(&mut **conn).await?;
    if !pins_agree(config.operator, &peers) {
        warn!(
            this_instance = %pin_text(config.operator),
            others = ?peers.iter().map(|p| pin_text(*p)).collect::<Vec<_>>(),
            "Audit retention skipped: the running servers have different CHECKGATE_AUDIT_RETENTION_DAYS settings; give every server the same value"
        );
        return Ok(Check::NotDue);
    }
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
    fn pins_are_recorded_and_compared_across_instances() {
        for pin in [None, Some(None), Some(Some(1)), Some(Some(MAX_DAYS))] {
            let row = format!("{}@1765000000", pin_text(pin));
            assert_eq!(parse_pin_row(&row), Some((pin, 1_765_000_000)), "{row}");
        }
        for bad in [
            "", "none", "90", "90@", "@1", "0@1", "3651@1", "x@1", "90@x",
        ] {
            assert_eq!(parse_pin_row(bad), None, "{bad}");
        }
        // Changes: refused while any live instance is pinned.
        assert!(!operator_managed(None, &[]));
        assert!(!operator_managed(None, &[None, None]));
        assert!(operator_managed(None, &[None, Some(Some(90))]));
        assert!(operator_managed(None, &[Some(None)]));
        assert!(operator_managed(Some(Some(90)), &[]));
        // Passes: only while every live instance agrees.
        assert!(pins_agree(None, &[]));
        assert!(pins_agree(None, &[None]));
        assert!(
            !pins_agree(None, &[Some(None)]),
            "unpinned next to a pinned one"
        );
        assert!(!pins_agree(None, &[Some(Some(90))]));
        assert!(pins_agree(Some(Some(90)), &[Some(Some(90))]));
        assert!(!pins_agree(Some(Some(90)), &[Some(Some(30))]));
        assert!(
            !pins_agree(Some(Some(90)), &[None]),
            "pinned next to an unpinned one"
        );
        assert!(!pins_agree(Some(Some(90)), &[Some(Some(90)), Some(None)]));
    }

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
