use crate::state::AppState;
use sqlx::Row;
use std::time::Duration;
use tracing::{error, info};

/// Claim each due job and apply its flag patch in the same transaction.
/// Stops between runs once `cancel` fires; a run in progress is not cut
/// short (each job is its own transaction, so being killed mid-run is safe
/// too, and a lost change event is recovered by reconciliation).
pub async fn run(state: AppState, cancel: tokio_util::sync::CancellationToken) {
    let mut interval = tokio::time::interval(Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                info!("Scheduler stopped");
                return;
            }
            _ = interval.tick() => execute_due(&state).await,
        }
    }
}

pub(crate) async fn execute_due(state: &AppState) {
    for _ in 0..50 {
        let mut tx = match state.db.begin().await {
            Ok(tx) => tx,
            Err(e) => {
                error!(error = %e, "Scheduler: begin failed");
                return;
            }
        };
        let row = match sqlx::query(
            "SELECT id::text, environment_id::text, flag_key, patch, created_by_user_id \
             FROM scheduled_changes \
             WHERE executed_at IS NULL AND scheduled_at <= NOW() \
               AND (last_attempt_at IS NULL OR last_attempt_at <= NOW() - INTERVAL '60 seconds') \
             ORDER BY scheduled_at, id LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(e) => {
                error!(error = %e, "Scheduler: claim failed");
                return;
            }
        };
        let id: String = row.get("id");
        let env_id: String = row.get("environment_id");
        let key: String = row.get("flag_key");
        let patch: serde_json::Value = row.get("patch");
        let created_by: Option<i64> = row.get("created_by_user_id");
        // A change whose author is stopped (a person or service account
        // disabled or deleted) is cancelled, never held for a reactivation
        // (M6 for service accounts, M8 for people; disabling withdraws them
        // too, this covers one that raced the disable).
        if let Some(author) = created_by {
            match cancel_if_author_stopped(&mut tx, &id, &env_id, &key, author).await {
                Ok(false) => {}
                Ok(true) => {
                    if let Err(e) = tx.commit().await {
                        error!(error = %e, id, "Scheduler: could not commit a cancellation");
                        return;
                    }
                    info!(
                        id,
                        key, "Scheduler: change of a disabled or deleted author cancelled"
                    );
                    continue;
                }
                Err(e) => {
                    error!(error = %e, id, "Scheduler: author check failed");
                    return;
                }
            }
        }
        // A savepoint lets us undo a failed flag write while retaining the job claim
        // until its failure/backoff metadata commits. Other workers cannot retry it early.
        if let Err(e) = sqlx::query("SAVEPOINT flag_patch").execute(&mut *tx).await {
            error!(error = %e, id, "Scheduler: savepoint failed");
            return;
        }
        let result = async {
            let env = crate::api::flags::lock_environment_state(&mut tx, &env_id).await?;
            if env.require_approval {
                return Err(axum::http::StatusCode::CONFLICT);
            }
            // The change runs with the permissions its author has now, in the
            // environment as it is now: a revoked author or a since-protected
            // environment holds it (retried, `last_error` = 403). Changes
            // scheduled before 0.3.0 have no recorded author: they run as
            // before, except in a protected environment.
            let needed = crate::authz::flag_write_permission(env.protected);
            let allowed = match created_by {
                Some(user_id) => crate::authz::env_permissions_locked(&mut tx, user_id, &env_id)
                    .await
                    .map_err(|e| {
                        error!(error = %e, "Scheduler: permission check failed");
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR
                    })?
                    .contains(needed),
                None => !env.protected,
            };
            if !allowed {
                return Err(axum::http::StatusCode::FORBIDDEN);
            }
            let applied =
                crate::api::flags::apply_patch_in_tx(&mut tx, &env, &env_id, &key, patch).await?;
            // Audited in this transaction (M6): the server applied it, on
            // behalf of the change's author.
            crate::api::flags::audit_patch(
                &mut tx,
                &crate::audit_events::Actor::system("scheduler"),
                &crate::sessions::ClientInfo {
                    ip: None,
                    user_agent: None,
                },
                &env_id,
                &key,
                &applied,
                Some(&serde_json::json!({
                    "scheduled_change_id": id,
                    "scheduled_by_user_id": created_by,
                })),
            )
            .await?;
            sqlx::query(
                "UPDATE scheduled_changes SET executed_at = NOW(), last_error = NULL, \
                         last_attempt_at = NOW(), attempts = attempts + 1 WHERE id = $1::uuid",
            )
            .bind(&id)
            .execute(&mut *tx)
            .await
            .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
            Ok(applied)
        }
        .await;
        match result {
            Ok(applied) => {
                if let Err(e) = tx.commit().await {
                    error!(error = %e, id, "Scheduler: commit failed; job remains pending");
                    return;
                }
                crate::api::flags::emit_patch(state, &env_id, &key, applied, None, Some(&id)).await;
                info!(id, key, "Scheduler: change applied");
            }
            Err(status) => {
                // Leave the job pending. Backoff prevents a failed job monopolizing the batch.
                if let Err(e) = sqlx::query("ROLLBACK TO SAVEPOINT flag_patch")
                    .execute(&mut *tx)
                    .await
                {
                    error!(error = %e, id, "Scheduler: could not roll back failed patch");
                    return;
                }
                if let Err(e) = sqlx::query(
                    "UPDATE scheduled_changes SET last_error = $2, last_attempt_at = NOW(), \
                     attempts = attempts + 1 WHERE id = $1::uuid AND executed_at IS NULL",
                )
                .bind(&id)
                .bind(status.to_string())
                .execute(&mut *tx)
                .await
                {
                    error!(error = %e, id, "Scheduler: could not record failure");
                    return;
                }
                if let Err(e) = tx.commit().await {
                    error!(error = %e, id, "Scheduler: could not commit failure status");
                    return;
                }
                error!(id, key, %status, "Scheduler: change failed; retained for retry");
            }
        }
    }
}

/// Cancels a due change whose author can no longer have it applied: a person
/// or service account that is disabled, or that no longer exists. The
/// author's row is read `FOR SHARE`: a disable in progress (which skips this
/// claimed job instead of waiting for it) commits first and is seen here.
async fn cancel_if_author_stopped(
    tx: &mut sqlx::PgTransaction<'_>,
    id: &str,
    env_id: &str,
    key: &str,
    author: i64,
) -> Result<bool, sqlx::Error> {
    let person: Option<bool> =
        sqlx::query_scalar("SELECT disabled_at IS NOT NULL FROM users WHERE id = $1 FOR SHARE")
            .bind(author)
            .fetch_optional(&mut **tx)
            .await?;
    let reason = match person {
        Some(false) => return Ok(false),
        Some(true) => "user_disabled",
        None => {
            let service: Option<bool> = sqlx::query_scalar(
                "SELECT disabled_at IS NOT NULL FROM service_accounts WHERE id = $1 FOR SHARE",
            )
            .bind(author)
            .fetch_optional(&mut **tx)
            .await?;
            match service {
                Some(false) => return Ok(false),
                Some(true) => "service_account_disabled",
                None => "author_deleted",
            }
        }
    };
    sqlx::query("DELETE FROM scheduled_changes WHERE id = $1::uuid")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    crate::audit_events::record_at(
        tx,
        crate::audit_events::Event {
            action: crate::audit_events::Action::ScheduleDelete,
            outcome: crate::audit_events::Outcome::Success,
            actor: &crate::audit_events::Actor::system("scheduler"),
            client: &crate::sessions::ClientInfo {
                ip: None,
                user_agent: None,
            },
            target_type: Some("scheduled_change"),
            target_id: Some(id.to_string()),
            details: Some(serde_json::json!({
                "flag_key": key,
                "scheduled_by_user_id": author,
                "reason": reason,
            })),
        },
        crate::audit_events::Place::environment(env_id),
    )
    .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use axum_extra::extract::cookie::Key;
    use dashmap::DashMap;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::{RwLock, broadcast};

    #[tokio::test]
    async fn failed_jobs_retry_and_concurrent_workers_execute_once() {
        let (Ok(db_url), Ok(redis_url)) = (
            std::env::var("CHECKGATE_TEST_DATABASE_URL"),
            std::env::var("CHECKGATE_TEST_REDIS_URL"),
        ) else {
            return;
        };
        let db = sqlx::PgPool::connect(&db_url).await.unwrap();
        sqlx::migrate!().run(&db).await.unwrap();
        let env: String = sqlx::query_scalar(
            "INSERT INTO environments (name,slug,project_id) VALUES ('Scheduler Regression', \
             'scheduler-regression', (SELECT id FROM projects LIMIT 1)) RETURNING id::text",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let data = json!({"key":"scheduler_retry_regression","is_enabled":true,"rules":[]});
        sqlx::query("INSERT INTO flags (environment_id,key,data) VALUES ($1::uuid,'scheduler_retry_regression',$2)")
            .bind(&env).bind(data).execute(&db).await.unwrap();
        let id: String = sqlx::query_scalar(
            "INSERT INTO scheduled_changes (environment_id,flag_key,scheduled_at,patch) \
             VALUES ($1::uuid,'scheduler_retry_regression',NOW() - INTERVAL '1 second', \
             '{\"is_enabled\":false}') RETURNING id::text",
        )
        .bind(&env)
        .fetch_one(&db)
        .await
        .unwrap();
        sqlx::query(
            "CREATE FUNCTION scheduler_regression_failure() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN IF NEW.key = 'scheduler_retry_regression' THEN RAISE EXCEPTION 'transient test failure'; \
             END IF; RETURN NEW; END $$",
        ).execute(&db).await.unwrap();
        sqlx::query("CREATE TRIGGER scheduler_regression_failure BEFORE UPDATE ON flags FOR EACH ROW EXECUTE FUNCTION scheduler_regression_failure()")
            .execute(&db).await.unwrap();
        let redis_client = redis::Client::open(redis_url).unwrap();
        let quota_conn = redis_client.get_connection_manager().await.unwrap();
        let state = AppState {
            db: db.clone(),
            redis_conn: redis_client.get_connection_manager().await.unwrap(),
            resync_pending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            redis_client,
            flag_tx: broadcast::channel(256).0,
            sdk_keys: Arc::new(RwLock::new(vec![])),
            session_key: Key::generate(),
            sessions: Arc::new(crate::sessions::SessionConfig::from_lookup(|_| None).unwrap()),
            connected_clients: Arc::new(DashMap::new()),
            webhook_client: reqwest::Client::new(),
            identity: Arc::new(crate::identity::Identity::new(
                crate::identity::config::IdentityConfig::from_lookup(
                    |_| None,
                    |_| Err(String::new()),
                )
                .unwrap(),
                10,
            )),
            setup_token: None,
            sync: crate::sync::SyncState::new(crate::sync::SyncConfig::from_env().unwrap()),
            metrics: crate::metrics::Metrics::new(5),
            lifecycle: Arc::new(crate::lifecycle::Lifecycle::new(
                crate::lifecycle::LifecycleConfig::from_env().unwrap(),
            )),
            sse_limits: Arc::new(crate::stream::SseLimits::from_env(5).unwrap()),
            ingest_quota: Arc::new(crate::ingest_quota::IngestQuota::new(
                crate::ingest_quota::IngestQuotaConfig::default(),
                quota_conn,
                "scheduler-test",
                crate::metrics::Metrics::new(5),
            )),
        };
        tokio::time::timeout(Duration::from_secs(5), execute_due(&state))
            .await
            .unwrap();
        let row = sqlx::query(
            "SELECT executed_at, attempts, last_error FROM scheduled_changes WHERE id=$1::uuid",
        )
        .bind(&id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert!(
            row.get::<Option<time::OffsetDateTime>, _>("executed_at")
                .is_none()
        );
        assert_eq!(row.get::<i64, _>("attempts"), 1);
        assert!(row.get::<Option<String>, _>("last_error").is_some());
        let enabled: bool = sqlx::query_scalar("SELECT (data->>'is_enabled')::bool FROM flags WHERE environment_id=$1::uuid AND key='scheduler_retry_regression'")
            .bind(&env).fetch_one(&db).await.unwrap();
        assert!(enabled, "failed patch rolled back");
        sqlx::query("DROP TRIGGER scheduler_regression_failure ON flags")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("DROP FUNCTION scheduler_regression_failure()")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("UPDATE scheduled_changes SET last_attempt_at=NOW() - INTERVAL '2 minutes' WHERE id=$1::uuid")
            .bind(&id).execute(&db).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(execute_due(&state), execute_due(&state));
        })
        .await
        .unwrap();
        let row = sqlx::query(
            "SELECT executed_at, attempts, last_error FROM scheduled_changes WHERE id=$1::uuid",
        )
        .bind(&id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert!(
            row.get::<Option<time::OffsetDateTime>, _>("executed_at")
                .is_some()
        );
        assert_eq!(
            row.get::<i64, _>("attempts"),
            2,
            "one failure and exactly one successful execution"
        );
        assert!(row.get::<Option<String>, _>("last_error").is_none());
        let audits: i64 = sqlx::query_scalar("SELECT count(*) FROM flag_audit_log WHERE environment_id=$1::uuid AND flag_key='scheduler_retry_regression'")
            .bind(&env).fetch_one(&db).await.unwrap();
        assert_eq!(
            audits, 1,
            "concurrent workers do not emit duplicate changes"
        );
        sqlx::query("DELETE FROM environments WHERE id=$1::uuid")
            .bind(&env)
            .execute(&db)
            .await
            .unwrap();
        db.close().await;
    }
}
