#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Migration 031 (`identity_by_user_id`): upgrade from v0.2.1, rollback and
//! re-upgrade.
//!
//! Since migration 032 (M1a review of 031), an id that 031 or its trigger
//! **inferred** from an email address is a display hint only: no historical
//! request, and no request an older binary writes, is anybody's own, and
//! nobody can approve one (`requester_id_verified` is false). Reviewers can
//! reject them and administrators cancel them. Only ids this release writes
//! from the authenticated account decide.
//!
//! - [`upgrade_backfill_never_guesses`] builds a v0.2.1 database by running
//!   migrations up to 030, writes the rows v0.2.1 would have written, then
//!   starts this build. No old binary needed: it runs in CI.
//! - [`rollback_and_reupgrade_with_v0_2_1`] uses the real v0.2.1 binary
//!   (`CHECKGATE_BASELINE_SERVER_BIN`) for the whole cycle: v0.2.1 writes,
//!   this build upgrades, v0.2.1 refuses to start, the documented rollback,
//!   v0.2.1 writes again, this build re-upgrades. It skips without the
//!   binary, unless `CHECKGATE_REQUIRE_BASELINE` is set.

mod common;

use common::*;
use serde_json::json;
use std::path::Path;

const MIGRATION_031: i64 = 20_261_211_000_031;
const ROLLBACK_SCRIPT: &str = "../scripts/rollback/v0.3.0-to-v0.2.1.sql";

/// Runs the shipped rollback script the way its header says to.
async fn run_rollback_script(db: &sqlx::PgPool) {
    let script =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(ROLLBACK_SCRIPT))
            .unwrap();
    let mut conn = db.acquire().await.unwrap();
    sqlx::raw_sql("SET checkgate.session_secret_rotated = 'yes'")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::raw_sql(&script).execute(&mut *conn).await.unwrap();
}

async fn verified(db: &sqlx::PgPool, cr: i64) -> bool {
    sqlx::query_scalar("SELECT requester_id_verified FROM change_requests WHERE id = $1")
        .bind(cr)
        .fetch_one(db)
        .await
        .unwrap()
}
const PASSWORD: &str = "migration-password-1";

async fn ids(db: &sqlx::PgPool, cr: i64) -> (Option<i64>, Option<i64>) {
    sqlx::query_as(
        "SELECT requested_by_user_id, reviewed_by_user_id FROM change_requests WHERE id = $1",
    )
    .bind(cr)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn user_id(db: &sqlx::PgPool, email: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(email)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn status(client: &reqwest::Client, method: &str, url: &str) -> u16 {
    client
        .request(method.parse().unwrap(), url)
        .header("X-Checkgate-Request", "true")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Applies the migrations v0.2.1 shipped (everything before 031).
async fn migrate_like_v0_2_1(db: &sqlx::PgPool) {
    let mut migrator =
        sqlx::migrate::Migrator::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations"))
            .await
            .unwrap();
    let before: Vec<_> = migrator
        .migrations
        .iter()
        .filter(|m| m.version < MIGRATION_031)
        .cloned()
        .collect();
    assert_eq!(before.len(), 31, "v0.2.1 shipped migrations 000-030");
    migrator.migrations = before.into();
    migrator.run(db).await.unwrap();
}

#[tokio::test]
async fn upgrade_backfill_never_guesses() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m031_backfill").await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    migrate_like_v0_2_1(&db).await;

    // What a v0.2.1 workspace holds. Dave's first account made a request in
    // March and was deleted; his second account dates from June.
    sqlx::query(
        "INSERT INTO users (name, email, role, created_at) VALUES \
         ('Alice', 'alice@acme.test', 'viewer', '2026-01-01'), \
         ('Bob',   'bob@acme.test',   'viewer', '2026-01-01'), \
         ('Dave',  'dave@acme.test',  'viewer', '2026-06-01'), \
         ('Eve',   'eve@acme.test',   'viewer', '2026-02-01 00:00:00')",
    )
    .execute(&db)
    .await
    .unwrap();
    let env_id: String =
        sqlx::query_scalar("SELECT id::text FROM environments ORDER BY id LIMIT 1")
            .fetch_one(&db)
            .await
            .unwrap();
    let seed = |by: &'static str,
                at: &'static str,
                status: &'static str,
                reviewer: Option<&'static str>| {
        let db = db.clone();
        let env_id = env_id.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO change_requests \
                 (environment_id, flag_key, patch, requested_by, status, reviewed_by, created_at, reviewed_at) \
                 VALUES ($1::uuid, $2, '{\"description\":\"x\"}', $3, $4, $5, $6::timestamptz, \
                         CASE WHEN $5::text IS NULL THEN NULL ELSE $6::timestamptz + interval '1 day' END) \
                 RETURNING id",
            )
            .bind(&env_id)
            .bind(format!("f-{}", by.split('@').next().unwrap()))
            .bind(by)
            .bind(status)
            .bind(reviewer)
            .bind(at)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    let alice_pending = seed("alice@acme.test", "2026-02-01", "pending", None).await;
    let dave_old = seed("dave@acme.test", "2026-03-01", "pending", None).await;
    let reviewed = seed(
        "alice@acme.test",
        "2026-02-01",
        "approved",
        Some("bob@acme.test"),
    )
    .await;
    let reviewed_by_old_dave = seed(
        "alice@acme.test",
        "2026-03-01",
        "rejected",
        Some("dave@acme.test"),
    )
    .await;
    let ghost = seed("ghost@acme.test", "2026-02-01", "pending", None).await;
    // Two minutes after Eve's account was created: inside the margin that
    // covers transaction-start timestamps, so left unresolved.
    let eve_early = seed("eve@acme.test", "2026-02-01 00:02:00", "pending", None).await;
    sqlx::query(
        "INSERT INTO flag_audit_log (environment_id, flag_key, actor_email, action) \
         VALUES ($1::uuid, 'f-alice', 'alice@acme.test', 'UPDATE')",
    )
    .bind(&env_id)
    .execute(&db)
    .await
    .unwrap();

    // Upgrade.
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let alice = user_id(&db, "alice@acme.test").await;
    let bob = user_id(&db, "bob@acme.test").await;
    assert_eq!(ids(&db, alice_pending).await, (Some(alice), None));
    assert_eq!(ids(&db, reviewed).await, (Some(alice), Some(bob)));
    // The current Dave account post-dates both rows: never matched.
    assert_eq!(ids(&db, dave_old).await, (None, None));
    assert_eq!(ids(&db, reviewed_by_old_dave).await, (Some(alice), None));
    assert_eq!(ids(&db, ghost).await, (None, None));
    assert_eq!(ids(&db, eve_early).await, (None, None));
    // The audit log is not backfilled (unbounded table); the snapshot stays.
    let audit: (Option<String>, Option<i64>) =
        sqlx::query_as("SELECT actor_email, actor_user_id FROM flag_audit_log")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(audit, (Some("alice@acme.test".into()), None));
    // An inferred id is a hint, never proof of who asked (migration 032).
    for cr in [
        alice_pending,
        reviewed,
        dave_old,
        reviewed_by_old_dave,
        ghost,
        eve_early,
    ] {
        assert!(
            !verified(&db, cr).await,
            "row {cr} must not count as verified"
        );
    }

    // Behaviour on top of it.
    let (admin, _, _) = complete_setup(&server).await;
    sqlx::query(
        "UPDATE users SET password_hash = (SELECT password_hash FROM users WHERE email = $1) \
         WHERE email <> $1",
    )
    .bind(ADMIN_EMAIL)
    .execute(&db)
    .await
    .unwrap();
    let project: String =
        sqlx::query_scalar("SELECT project_id::text FROM environments WHERE id = $1::uuid")
            .bind(&env_id)
            .fetch_one(&db)
            .await
            .unwrap();
    for id in [alice, bob, user_id(&db, "dave@acme.test").await] {
        request(
            &admin,
            "POST",
            &server.url(&format!("/api/projects/{project}/members")),
            Some(json!({ "user_id": id, "role": "editor" })),
            200,
        )
        .await;
    }
    let cr = |id: i64| server.url(&format!("/api/environments/{env_id}/change-requests/{id}"));
    let dave = login(&server, "dave@acme.test", ADMIN_PASSWORD).await;
    assert_eq!(status(&dave, "DELETE", &cr(dave_old)).await, 404);
    assert_eq!(
        status(&dave, "POST", &format!("{}/approve", cr(dave_old))).await,
        403
    );
    // Nobody approves a request whose requester is unknown.
    assert_eq!(
        status(&admin, "POST", &format!("{}/approve", cr(dave_old))).await,
        403
    );
    // Alice probably made `alice_pending`, but the database cannot prove it:
    // she cannot withdraw it as her own, and nobody can approve it.
    let alice_client = login(&server, "alice@acme.test", ADMIN_PASSWORD).await;
    assert_eq!(
        status(&alice_client, "DELETE", &cr(alice_pending)).await,
        404
    );
    let bob_client = login(&server, "bob@acme.test", ADMIN_PASSWORD).await;
    assert_eq!(
        status(
            &bob_client,
            "POST",
            &format!("{}/approve", cr(alice_pending))
        )
        .await,
        403
    );
    assert_eq!(
        status(&admin, "POST", &format!("{}/approve", cr(alice_pending))).await,
        403
    );
    // The way out: reject (any reviewer) or cancel (an admin), and propose again.
    assert_eq!(
        status(
            &bob_client,
            "POST",
            &format!("{}/reject", cr(alice_pending))
        )
        .await,
        204
    );
    // A request made by this release is Alice's for certain.
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/environments/{env_id}/flags")),
        Some(json!({ "key": "f-new", "is_enabled": false, "rollout_percentage": 0, "rules": [] })),
        200,
    )
    .await;
    request(
        &admin,
        "POST",
        &server.url(&format!(
            "/api/projects/{project}/environments/{env_id}/require-approval"
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    let fresh = request(
        &alice_client,
        "PATCH",
        &server.url(&format!("/api/environments/{env_id}/flags/f-new")),
        Some(json!({ "description": "proposed again" })),
        202,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    assert!(verified(&db, fresh).await);
    assert_eq!(status(&alice_client, "DELETE", &cr(fresh)).await, 204);
    assert_eq!(status(&admin, "DELETE", &cr(dave_old)).await, 204);
    assert_eq!(status(&admin, "DELETE", &cr(ghost)).await, 204);

    // Re-applying 031 (rollback, then upgrade again) is a no-op for the
    // rows it already resolved.
    drop(server);
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = $1")
        .bind(MIGRATION_031)
        .execute(&db)
        .await
        .unwrap();
    let _server = Server::spawn(&url, &env.redis_url, &[]).await;
    assert_eq!(ids(&db, reviewed).await, (Some(alice), Some(bob)));
    assert_eq!(ids(&db, reviewed_by_old_dave).await, (Some(alice), None));
    let applied: bool =
        sqlx::query_scalar("SELECT success FROM _sqlx_migrations WHERE version = $1")
            .bind(MIGRATION_031)
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(applied);
}

/// The fresh-install schema: three nullable id columns without a foreign
/// key, and the trigger.
#[tokio::test]
async fn fresh_install_schema() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m031_fresh").await;
    let _server = Server::spawn(&url, &env.redis_url, &[]).await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let columns: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text, is_nullable::text FROM information_schema.columns \
         WHERE column_name IN ('requested_by_user_id', 'reviewed_by_user_id', 'actor_user_id') \
         ORDER BY table_name, column_name",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        columns,
        vec![
            (
                "change_requests".into(),
                "requested_by_user_id".into(),
                "YES".into()
            ),
            (
                "change_requests".into(),
                "reviewed_by_user_id".into(),
                "YES".into()
            ),
            (
                "flag_audit_log".into(),
                "actor_user_id".into(),
                "YES".into()
            ),
        ]
    );
    let foreign_keys: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_constraint WHERE contype = 'f' \
         AND conrelid IN ('change_requests'::regclass, 'flag_audit_log'::regclass) \
         AND conkey && ARRAY(SELECT attnum FROM pg_attribute WHERE attrelid = conrelid \
             AND attname IN ('requested_by_user_id', 'reviewed_by_user_id', 'actor_user_id'))",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(foreign_keys, 0, "history must survive account deletion");
    let trigger: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_trigger WHERE tgname = 'change_requests_fill_user_ids'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(trigger, 1);
}

#[tokio::test]
async fn rollback_and_reupgrade_with_v0_2_1() {
    let Some(env) = test_env() else {
        return;
    };
    let Ok(old_bin) = std::env::var("CHECKGATE_BASELINE_SERVER_BIN") else {
        assert!(
            std::env::var("CHECKGATE_REQUIRE_BASELINE").is_err(),
            "CHECKGATE_REQUIRE_BASELINE is set but CHECKGATE_BASELINE_SERVER_BIN is not"
        );
        eprintln!("SKIP: set CHECKGATE_BASELINE_SERVER_BIN to the v0.2.1 server binary");
        return;
    };
    let old = [(SERVER_BIN, Some(old_bin.as_str()))];
    let url = env.fresh_database("cg_m031_rollback").await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();

    // 1. v0.2.1: a protected environment, three editors, two requests; then
    //    Dave's account is deleted and re-created.
    let server = Server::spawn(&url, &env.redis_url, &old).await;
    let (admin, _, prod) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    request(
        &admin,
        "POST",
        &server.url(&format!(
            "/api/projects/{project}/environments/{prod}/require-approval"
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    let editor = |email: &'static str| {
        let admin = admin.clone();
        let base = server.base.clone();
        let project = project.clone();
        async move {
            let id = request(
                &admin,
                "POST",
                &format!("{base}/api/users"),
                Some(json!({ "name": email, "email": email, "role": "viewer",
                             "password": PASSWORD })),
                200,
            )
            .await["id"]
                .as_i64()
                .unwrap();
            request(
                &admin,
                "POST",
                &format!("{base}/api/projects/{project}/members"),
                Some(json!({ "user_id": id, "role": "editor" })),
                200,
            )
            .await;
            id
        }
    };
    let alice = editor("alice@acme.test").await;
    let bob = editor("bob@acme.test").await;
    let dave_old = editor("dave@acme.test").await;
    // A running workspace's accounts are older than migration 031's
    // five-minute margin. Dave's second account, below, is not backdated: it
    // really is younger than his first account's request.
    sqlx::query("UPDATE users SET created_at = created_at - interval '1 hour'")
        .execute(&db)
        .await
        .unwrap();
    for key in ["f1", "f2", "f3", "f4"] {
        request(
            &admin,
            "POST",
            &server.url(&format!("/api/environments/{prod}/flags")),
            Some(json!({ "key": key, "is_enabled": false, "rollout_percentage": 0, "rules": [] })),
            200,
        )
        .await;
    }
    let propose = |base: String, client: reqwest::Client, key: &'static str, prod: String| async move {
        request(
            &client,
            "PATCH",
            &format!("{base}/api/environments/{prod}/flags/{key}"),
            Some(json!({ "description": "proposed" })),
            202,
        )
        .await["id"]
            .as_i64()
            .unwrap()
    };
    let r1 = propose(
        server.base.clone(),
        login(&server, "alice@acme.test", PASSWORD).await,
        "f1",
        prod.clone(),
    )
    .await;
    let r2 = propose(
        server.base.clone(),
        login(&server, "dave@acme.test", PASSWORD).await,
        "f2",
        prod.clone(),
    )
    .await;
    request(
        &admin,
        "DELETE",
        &server.url(&format!("/api/users/{dave_old}")),
        None,
        204,
    )
    .await;
    let dave = editor("dave@acme.test").await;
    drop(server);

    // 2. Upgrade.
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    assert_eq!(ids(&db, r1).await, (Some(alice), None));
    assert_eq!(ids(&db, r2).await, (None, None), "never the new Dave");
    let cr = |base: &str, id: i64| format!("{base}/api/environments/{prod}/change-requests/{id}");
    let new_dave = login(&server, "dave@acme.test", PASSWORD).await;
    assert_eq!(
        status(&new_dave, "DELETE", &cr(&server.base, r2)).await,
        404
    );
    assert_eq!(
        status(
            &new_dave,
            "POST",
            &format!("{}/approve", cr(&server.base, r2))
        )
        .await,
        403
    );
    let admin_new = login(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    assert_eq!(
        status(
            &admin_new,
            "POST",
            &format!("{}/approve", cr(&server.base, r2))
        )
        .await,
        403,
        "requester unknown: nobody approves"
    );
    // r1 is Alice's by inference only: nobody approves it; a reviewer rejects
    // it instead (migration 032).
    assert!(!verified(&db, r1).await);
    let bob_client = login(&server, "bob@acme.test", PASSWORD).await;
    assert_eq!(
        status(
            &bob_client,
            "POST",
            &format!("{}/approve", cr(&server.base, r1))
        )
        .await,
        403
    );
    assert_eq!(
        status(
            &bob_client,
            "POST",
            &format!("{}/reject", cr(&server.base, r1))
        )
        .await,
        204
    );
    assert_eq!(ids(&db, r1).await, (Some(alice), Some(bob)));
    drop(server);

    // 3. v0.2.1 refuses to start on the upgraded database (as documented
    //    for every migration since 0.2.0).
    let log = expect_startup_failure(&url, &env.redis_url, &old).await;
    assert!(log.contains("migrat"), "expected a migration error:\n{log}");

    // 4. Rollback with the shipped script.
    run_rollback_script(&db).await;
    let server = Server::spawn(&url, &env.redis_url, &old).await;
    let alice_old = login(&server, "alice@acme.test", PASSWORD).await;
    let r3 = propose(server.base.clone(), alice_old.clone(), "f3", prod.clone()).await;
    let bob_old = login(&server, "bob@acme.test", PASSWORD).await;
    assert_eq!(
        status(
            &bob_old,
            "POST",
            &format!("{}/approve", cr(&server.base, r3))
        )
        .await,
        200
    );
    // The trigger named both people although v0.2.1 wrote addresses only;
    // a hint, not proof.
    assert_eq!(ids(&db, r3).await, (Some(alice), Some(bob)));
    assert!(!verified(&db, r3).await);
    let r4 = propose(server.base.clone(), alice_old, "f4", prod.clone()).await;
    drop(server);

    // 5. Re-upgrade.
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    assert_eq!(ids(&db, r2).await, (None, None));
    assert_eq!(ids(&db, r3).await, (Some(alice), Some(bob)));
    assert_eq!(ids(&db, r4).await, (Some(alice), None));
    // r4 was written by v0.2.1 during the rollback: ownerless here.
    assert!(!verified(&db, r4).await);
    let alice_new = login(&server, "alice@acme.test", PASSWORD).await;
    assert_eq!(
        status(&alice_new, "DELETE", &cr(&server.base, r4)).await,
        404
    );
    let admin_new = login(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    assert_eq!(
        status(&admin_new, "DELETE", &cr(&server.base, r4)).await,
        204
    );
    let new_dave = login(&server, "dave@acme.test", PASSWORD).await;
    assert_eq!(
        status(&new_dave, "DELETE", &cr(&server.base, r2)).await,
        404
    );
    assert_eq!(user_id(&db, "dave@acme.test").await, dave);
}
