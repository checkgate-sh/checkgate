#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Migration 036 (`rbac_roles`, v0.3.0 M3): decision D-07, the legacy-writer
//! trigger and the rollback.
//!
//! In v0.2.1 a project `admin` had exactly an editor's rights (S-05, the
//! recorded authorization matrix). The built-in Project admin of 0.3.0 may
//! manage members, environments and SDK keys, so the upgrade turns existing
//! project admins into editors: their effective rights do not change.
//!
//! - [`upgrade_keeps_effective_rights`] runs in CI without an old binary: this
//!   build sets the data up, the shipped rollback script takes the database
//!   back to the 0.2.1 schema, a `role = 'admin'` row is written the way 0.2.1
//!   writes one, and this build upgrades again.
//! - [`rollback_and_reupgrade_with_v0_2_1`] uses the real v0.2.1 binary
//!   (`CHECKGATE_BASELINE_SERVER_BIN`) for the whole cycle.

mod common;

use common::*;
use serde_json::json;
use std::path::Path;

const ROLLBACK_SCRIPT: &str = "../scripts/rollback/v0.3.0-to-v0.2.1.sql";
const PASSWORD: &str = "migration-password-1";

async fn run_rollback_script(db: &sqlx::PgPool, confirmations: &[&str]) -> Result<(), String> {
    let script =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(ROLLBACK_SCRIPT))
            .unwrap();
    let mut conn = db.acquire().await.unwrap();
    for setting in ["session_secret_rotated"].iter().chain(confirmations) {
        sqlx::raw_sql(&format!("SET checkgate.{setting} = 'yes'"))
            .execute(&mut *conn)
            .await
            .unwrap();
    }
    let result = sqlx::raw_sql(&script).execute(&mut *conn).await;
    // A refused run leaves the script's transaction aborted on this pooled
    // connection: end it, or the next query that gets the connection fails.
    sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await.ok();
    for setting in ["session_secret_rotated"].iter().chain(confirmations) {
        sqlx::raw_sql(&format!("RESET checkgate.{setting}"))
            .execute(&mut *conn)
            .await
            .ok();
    }
    result.map(|_| ()).map_err(|e| e.to_string())
}

async fn user_id(db: &sqlx::PgPool, email: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(email)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn status(client: &reqwest::Client, method: &str, url: &str, body: serde_json::Value) -> u16 {
    client
        .request(method.parse().unwrap(), url)
        .header("X-Checkgate-Request", "true")
        .json(&body)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// (role label, built-in key of role_id) of a membership.
async fn membership(db: &sqlx::PgPool, project: &str, user: i64) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT pm.role, r.builtin_key FROM project_members pm \
         LEFT JOIN roles r ON r.id = pm.role_id \
         WHERE pm.project_id = $1::uuid AND pm.user_id = $2",
    )
    .bind(project)
    .bind(user)
    .fetch_one(db)
    .await
    .unwrap()
}

/// What a v0.2.1 project admin could do, asked of `client`: change flags
/// (yes) and manage members (no, S-05).
async fn assert_editor_rights(
    server: &Server,
    client: &reqwest::Client,
    project: &str,
    env: &str,
    n: u32,
) {
    assert_eq!(
        status(client, "POST", &server.url(&format!("/api/environments/{env}/flags")),
               json!({ "key": format!("mig-{n}"), "is_enabled": false, "rollout_percentage": 0, "rules": [] })).await,
        200,
        "a migrated project admin still writes flags"
    );
    assert_eq!(
        status(
            client,
            "POST",
            &server.url(&format!("/api/projects/{project}/environments")),
            json!({ "name": format!("E{n}"), "slug": format!("mig-env-{n}") })
        )
        .await,
        403,
        "a migrated project admin does not gain environment management"
    );
}

async fn create_user(admin: &reqwest::Client, server: &Server, email: &str) -> i64 {
    request(
        admin,
        "POST",
        &server.url("/api/users"),
        Some(json!({ "name": email, "email": email, "role": "viewer", "password": PASSWORD })),
        200,
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

#[tokio::test]
async fn upgrade_keeps_effective_rights() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m036_upgrade").await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, prod) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let padmin = create_user(&admin, &server, "padmin@acme.test").await;
    let viewer = create_user(&admin, &server, "viewer@acme.test").await;
    for (user, role) in [(padmin, "editor"), (viewer, "viewer")] {
        request(
            &admin,
            "POST",
            &server.url(&format!("/api/projects/{project}/members")),
            Some(json!({ "user_id": user, "role": role })),
            200,
        )
        .await;
    }
    request(
        &admin,
        "POST",
        &server.url(&format!(
            "/api/projects/{project}/environments/{prod}/protected"
        )),
        Some(json!({ "protected": true })),
        200,
    )
    .await;
    drop(server);

    // Back to the 0.2.1 schema: refused while an environment is protected.
    let refused = run_rollback_script(&db, &[]).await.unwrap_err();
    assert!(refused.contains("protected"), "{refused}");
    run_rollback_script(&db, &["environment_protection_dropped"])
        .await
        .unwrap();
    let trigger: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_trigger WHERE tgname = 'project_members_legacy_role')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(!trigger);
    // v0.2.1 writes a project admin (role only).
    sqlx::query("UPDATE project_members SET role = 'admin' WHERE user_id = $1")
        .bind(padmin)
        .execute(&db)
        .await
        .unwrap();

    // Upgrade (036 runs again).
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    assert_eq!(
        membership(&db, &project, padmin).await,
        ("editor".into(), Some("editor".into()))
    );
    assert_eq!(
        membership(&db, &project, viewer).await,
        ("viewer".into(), Some("viewer".into()))
    );
    let listed: Vec<i64> = sqlx::query_scalar("SELECT user_id FROM rbac_d07_project_admins")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(listed, vec![padmin]);
    let padmin_client = login(&server, "padmin@acme.test", PASSWORD).await;
    let staging = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/environments")),
        Some(json!({ "name": "Staging", "slug": "mig-staging" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_editor_rights(&server, &padmin_client, &project, &staging, 1).await;
    // Nothing became protected.
    let protected: i64 = sqlx::query_scalar("SELECT count(*) FROM environments WHERE protected")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(
        protected, 1,
        "the setting made before the rollback is kept, nothing new is protected"
    );

    // A 0.2.x instance during a rolling upgrade writes `role` only.
    let other = create_user(&admin, &server, "legacy@acme.test").await;
    sqlx::query(
        "INSERT INTO project_members (project_id, user_id, role) VALUES ($1::uuid, $2, 'admin')",
    )
    .bind(&project)
    .bind(other)
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(
        membership(&db, &project, other).await,
        ("editor".into(), Some("editor".into()))
    );
    sqlx::query("UPDATE project_members SET role = 'viewer' WHERE user_id = $1")
        .bind(other)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        membership(&db, &project, other).await,
        ("viewer".into(), Some("viewer".into()))
    );

    // The rollback gives the label back; role_id is cleared, never left stale.
    drop(server);
    run_rollback_script(&db, &["environment_protection_dropped"])
        .await
        .unwrap();
    assert_eq!(
        membership(&db, &project, padmin).await,
        ("admin".into(), None)
    );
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
    let url = env.fresh_database("cg_m036_rollback").await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();

    // 1. v0.2.1: a project admin (an editor's rights).
    let server = Server::spawn(&url, &env.redis_url, &old).await;
    let (admin, _, _) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let staging = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/environments")),
        Some(json!({ "name": "Staging", "slug": "mig-staging" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let padmin = create_user(&admin, &server, "padmin@acme.test").await;
    let newcomer = create_user(&admin, &server, "newcomer@acme.test").await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/members")),
        Some(json!({ "user_id": padmin, "role": "admin" })),
        200,
    )
    .await;
    let client = login(&server, "padmin@acme.test", PASSWORD).await;
    assert_editor_rights(&server, &client, &project, &staging, 1).await;
    drop(server);

    // 2. Upgrade: the same rights.
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    assert_eq!(
        membership(&db, &project, padmin).await,
        ("editor".into(), Some("editor".into()))
    );
    let client = login(&server, "padmin@acme.test", PASSWORD).await;
    assert_editor_rights(&server, &client, &project, &staging, 2).await;
    // A Project admin given in 0.3.0 does manage environments.
    let admin = login(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/members")),
        Some(json!({ "user_id": newcomer, "role": "admin" })),
        200,
    )
    .await;
    let newcomer_client = login(&server, "newcomer@acme.test", PASSWORD).await;
    assert_eq!(
        status(
            &newcomer_client,
            "POST",
            &server.url(&format!("/api/projects/{project}/environments")),
            json!({ "name": "N", "slug": "mig-new" })
        )
        .await,
        200
    );
    drop(server);

    // 3. Rollback; v0.2.1 starts and sees its labels; nobody has more than before.
    run_rollback_script(&db, &[]).await.unwrap();
    let server = Server::spawn(&url, &env.redis_url, &old).await;
    assert_eq!(membership(&db, &project, padmin).await.0, "admin");
    let client = login(&server, "padmin@acme.test", PASSWORD).await;
    assert_editor_rights(&server, &client, &project, &staging, 3).await;
    let newcomer_client = login(&server, "newcomer@acme.test", PASSWORD).await;
    assert_eq!(
        status(
            &newcomer_client,
            "POST",
            &server.url(&format!("/api/projects/{project}/environments")),
            json!({ "name": "N2", "slug": "mig-new2" })
        )
        .await,
        403
    );
    drop(server);

    // 4. Re-upgrade: every 'admin' label is an editor again (Project admin
    //    must be given again, documented).
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    for user in [padmin, newcomer] {
        assert_eq!(
            membership(&db, &project, user).await,
            ("editor".into(), Some("editor".into()))
        );
    }
    let client = login(&server, "padmin@acme.test", PASSWORD).await;
    assert_editor_rights(&server, &client, &project, &staging, 4).await;
    let _ = user_id(&db, "padmin@acme.test").await;
}
