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

async fn create_role(
    admin: &reqwest::Client,
    server: &Server,
    name: &str,
    permission: &str,
) -> i64 {
    request(
        admin,
        "POST",
        &server.url("/api/roles"),
        Some(json!({ "name": name, "permissions": [permission] })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

/// Pending scheduled changes in the order they were scheduled.
async fn pending_changes(db: &sqlx::PgPool, table: &str) -> Vec<String> {
    sqlx::query_scalar(&format!(
        "SELECT patch->>'description' FROM {table} WHERE executed_at IS NULL ORDER BY created_at"
    ))
    .fetch_all(db)
    .await
    .unwrap()
}

/// M3-F: the rollback never gives anyone more than 0.3.0 did.
///
/// - A custom role reads as `viewer` in 0.2.1, and a 0.2.1 viewer reads the
///   project and its audit log: a member whose custom role lacks
///   `audit.read` or `project.read` is removed (copied to
///   `rollback_parked_project_members`) instead.
/// - 0.2.1 runs every due scheduled change outside approval environments:
///   the ones 0.3.0 holds (an author who lost the permission, no author in
///   a protected environment) are moved to `rollback_parked_scheduled_changes`.
/// - The legacy-writer trigger remaps a write that leaves the label
///   unchanged (review F6).
#[tokio::test]
async fn rollback_never_widens_access() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m036_widen").await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, prod) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut envs = Vec::new();
    for slug in ["widen-staging", "widen-approval"] {
        envs.push(
            request(
                &admin,
                "POST",
                &server.url(&format!("/api/projects/{project}/environments")),
                Some(json!({ "name": slug, "slug": slug })),
                200,
            )
            .await["id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    let (staging, approval) = (envs[0].clone(), envs[1].clone());
    for env in [&staging, &approval, &prod] {
        request(
            &admin,
            "POST",
            &server.url(&format!("/api/environments/{env}/flags")),
            Some(
                json!({ "key": "held", "is_enabled": false, "rollout_percentage": 0, "rules": [] }),
            ),
            200,
        )
        .await;
    }
    let no_audit = create_role(&admin, &server, "Writer without audit", "flag.write").await;
    let with_audit = create_role(&admin, &server, "Reader with audit", "audit.read").await;
    // Stored without project.read (a database write): 0.3.0 reads it as empty.
    let unreadable = create_role(&admin, &server, "Unreadable", "audit.read").await;
    let members = [
        ("no-audit@acme.test", json!({ "role_id": no_audit })),
        ("with-audit@acme.test", json!({ "role_id": with_audit })),
        ("writer@acme.test", json!({ "role": "editor" })),
        ("demoted@acme.test", json!({ "role": "editor" })),
        ("legacy-custom@acme.test", json!({ "role_id": with_audit })),
        ("legacy-padmin@acme.test", json!({ "role": "admin" })),
        ("unreadable@acme.test", json!({ "role_id": unreadable })),
    ];
    let mut ids = Vec::new();
    for (email, role) in &members {
        let id = create_user(&admin, &server, email).await;
        let mut body = role.clone();
        body["user_id"] = json!(id);
        request(
            &admin,
            "POST",
            &server.url(&format!("/api/projects/{project}/members")),
            Some(body),
            200,
        )
        .await;
        ids.push(id);
    }
    let [
        no_audit_user,
        with_audit_user,
        _writer,
        demoted,
        legacy_custom,
        legacy_padmin,
        unreadable_user,
    ]: [i64; 7] = ids.try_into().unwrap();
    sqlx::query("UPDATE roles SET permissions = ARRAY['audit.read'] WHERE id = $1")
        .bind(unreadable)
        .execute(&db)
        .await
        .unwrap();
    // 0.3.0's own write keeps the custom role behind the `viewer` label.
    assert_eq!(
        membership(&db, &project, legacy_custom).await,
        ("viewer".into(), None)
    );

    // Unchanged-label writes by an older binary follow the label (F6).
    sqlx::query("UPDATE project_members SET role = role WHERE user_id = ANY($1)")
        .bind(vec![legacy_custom, legacy_padmin])
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        membership(&db, &project, legacy_custom).await,
        ("viewer".into(), Some("viewer".into())),
        "a legacy write of the unchanged label 'viewer' means viewer"
    );
    assert_eq!(
        membership(&db, &project, legacy_padmin).await,
        ("editor".into(), Some("editor".into())),
        "a legacy write of 'admin' means a 0.2.x admin: an editor"
    );

    // Scheduled changes, oldest first.
    for (who, env) in [
        ("writer@acme.test", &staging),
        ("demoted@acme.test", &staging),
        ("writer@acme.test", &approval),
    ] {
        let client = login(&server, who, PASSWORD).await;
        request(
            &client,
            "POST",
            &server.url(&format!(
                "/api/environments/{env}/flags/held/scheduled-changes"
            )),
            Some(json!({ "scheduled_at": "2099-01-01T00:00:00Z",
                         "patch": { "description": who } })),
            200,
        )
        .await;
    }
    for (env, label) in [
        (&staging, "legacy-unprotected"),
        (&prod, "legacy-protected"),
    ] {
        sqlx::query(
            "INSERT INTO scheduled_changes (environment_id, flag_key, scheduled_at, patch) \
             VALUES ($1::uuid, 'held', '2099-01-01T00:00:00Z', jsonb_build_object('description', $2::text))",
        )
        .bind(env)
        .bind(label)
        .execute(&db)
        .await
        .unwrap();
    }
    // An executed change is history: never moved.
    sqlx::query(
        "INSERT INTO scheduled_changes (environment_id, flag_key, scheduled_at, patch, executed_at) \
         VALUES ($1::uuid, 'held', NOW(), '{\"description\":\"done\"}', NOW())",
    )
    .bind(&approval)
    .execute(&db)
    .await
    .unwrap();
    request(
        &admin,
        "PATCH",
        &server.url(&format!("/api/projects/{project}/members/{demoted}")),
        Some(json!({ "role": "viewer" })),
        204,
    )
    .await;
    for (path, body) in [
        (
            format!("/api/projects/{project}/environments/{approval}/require-approval"),
            json!({ "require_approval": true }),
        ),
        (
            format!("/api/projects/{project}/environments/{prod}/protected"),
            json!({ "protected": true }),
        ),
    ] {
        request(&admin, "POST", &server.url(&path), Some(body), 200).await;
    }
    drop(server);

    run_rollback_script(&db, &["environment_protection_dropped"])
        .await
        .unwrap();

    // Memberships: the custom role without audit.read is gone and recorded;
    // the one with it reads as a viewer.
    let remaining: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM project_members WHERE project_id = $1::uuid AND user_id = ANY($2)",
    )
    .bind(&project)
    .bind(vec![no_audit_user, with_audit_user, unreadable_user])
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(remaining, vec![with_audit_user]);
    assert_eq!(
        membership(&db, &project, with_audit_user).await,
        ("viewer".into(), None)
    );
    let parked: Vec<(i64, String)> = sqlx::query_as(
        "SELECT user_id, role_name FROM rollback_parked_project_members ORDER BY user_id",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        parked,
        vec![
            (no_audit_user, "Writer without audit".into()),
            (unreadable_user, "Unreadable".into())
        ]
    );

    // Scheduled changes 0.2.1 would run are only those 0.3.0 runs. The one
    // in the approval environment stays: 0.2.1 holds it too.
    assert_eq!(
        pending_changes(&db, "scheduled_changes").await,
        vec!["writer@acme.test", "writer@acme.test", "legacy-unprotected"]
    );
    assert_eq!(
        pending_changes(&db, "rollback_parked_scheduled_changes").await,
        vec!["demoted@acme.test", "legacy-protected"]
    );
    let executed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM scheduled_changes WHERE executed_at IS NOT NULL")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(executed, 1);

    // A second run (036 no longer recorded) changes nothing.
    run_rollback_script(&db, &["environment_protection_dropped"])
        .await
        .unwrap();
    assert_eq!(
        pending_changes(&db, "scheduled_changes").await,
        vec!["writer@acme.test", "writer@acme.test", "legacy-unprotected"]
    );
    let parked: i64 = sqlx::query_scalar("SELECT count(*) FROM rollback_parked_project_members")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(parked, 2);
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

/// M4: group grants never survive a rollback, so starting 0.3.0 again
/// cannot bring back a grant someone lost meanwhile; memberships from
/// identity providers go too (the next sign-in gives them again). Groups and
/// people added by hand stay. Scheduled changes of an author who may write
/// only through a group are parked. Then, with the v0.2.1
/// binary when `CHECKGATE_BASELINE_SERVER_BIN` is set: group-only members
/// have no access there.
#[tokio::test]
async fn group_grants_never_survive_a_rollback() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m037_rollback").await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let staging = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/environments")),
        Some(json!({ "name": "Staging", "slug": "grp-mig" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ann = create_user(&admin, &server, "ann@acme.test").await;
    let bo = create_user(&admin, &server, "bo@acme.test").await;
    let group = |name: &'static str| {
        let admin = admin.clone();
        let url = server.url("/api/groups");
        async move {
            request(&admin, "POST", &url, Some(json!({ "name": name })), 201).await["id"]
                .as_i64()
                .unwrap()
        }
    };
    let eng = group("Engineering").await;
    let ops = group("Ops").await;
    for (g, role) in [(eng, "editor"), (ops, "viewer")] {
        assert_eq!(
            status(
                &admin,
                "PUT",
                &server.url(&format!("/api/projects/{project}/groups/{g}")),
                json!({ "role": role })
            )
            .await,
            204
        );
    }
    assert_eq!(
        status(
            &admin,
            "POST",
            &server.url(&format!("/api/groups/{eng}/members")),
            json!({ "user_id": ann })
        )
        .await,
        204
    );
    let provider: i64 = sqlx::query_scalar(
        "INSERT INTO identity_providers (slug, display_name, issuer, client_id) \
         VALUES ('ext', 'External', 'https://idp.example/ext', 'cg') RETURNING id",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO group_members (group_id, user_id, provider_id, expires_at) \
         VALUES ($1, $2, $3, NOW() + interval '1 hour')",
    )
    .bind(ops)
    .bind(bo)
    .bind(provider)
    .execute(&db)
    .await
    .unwrap();
    // Ann writes and schedules through her group.
    let ann_client = login(&server, "ann@acme.test", PASSWORD).await;
    assert_editor_rights(&server, &ann_client, &project, &staging, 10).await;
    assert_eq!(
        status(
            &ann_client,
            "POST",
            &server.url(&format!(
                "/api/environments/{staging}/flags/mig-10/scheduled-changes"
            )),
            json!({ "scheduled_at": "2099-01-01T00:00:00Z", "patch": { "description": "later" } })
        )
        .await,
        200
    );
    let bo_client = login(&server, "bo@acme.test", PASSWORD).await;
    assert_eq!(
        status(
            &bo_client,
            "GET",
            &server.url(&format!("/api/environments/{staging}/flags")),
            json!({})
        )
        .await,
        200
    );
    drop(server);

    run_rollback_script(&db, &[]).await.unwrap();
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM group_project_roles")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(grants, 0, "no group grant left for a later 0.3.0 to read");
    let parked: Vec<(String, String)> = sqlx::query_as(
        "SELECT group_name, role_name FROM rollback_parked_group_grants ORDER BY group_name",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        parked,
        vec![
            ("Engineering".to_string(), "Editor".to_string()),
            ("Ops".to_string(), "Viewer".to_string())
        ]
    );
    let (manual, external): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE provider_id IS NULL), \
                count(*) FILTER (WHERE provider_id IS NOT NULL) FROM group_members",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((manual, external), (1, 0));
    // Group grants are parked, so a change only a group allowed is parked
    // too (0.2.1 would run it with nobody allowed to make it).
    assert_eq!(
        pending_changes(&db, "rollback_parked_scheduled_changes").await,
        vec!["later".to_string()]
    );
    assert!(pending_changes(&db, "scheduled_changes").await.is_empty());
    // Running it again changes nothing.
    run_rollback_script(&db, &[]).await.unwrap();

    if let Ok(old_bin) = std::env::var("CHECKGATE_BASELINE_SERVER_BIN") {
        let old = [(SERVER_BIN, Some(old_bin.as_str()))];
        let server = Server::spawn(&url, &env.redis_url, &old).await;
        let ann_client = login(&server, "ann@acme.test", PASSWORD).await;
        assert_eq!(
            status(
                &ann_client,
                "GET",
                &server.url(&format!("/api/environments/{staging}/flags")),
                json!({})
            )
            .await,
            403,
            "v0.2.1 knows no groups: nothing more than before"
        );
        drop(server);
    }

    // Re-upgrade: the grants are not back by themselves.
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    for email in ["ann@acme.test", "bo@acme.test"] {
        let client = login(&server, email, PASSWORD).await;
        assert_eq!(
            status(
                &client,
                "GET",
                &server.url(&format!("/api/environments/{staging}/flags")),
                json!({})
            )
            .await,
            403,
            "{email}"
        );
    }
    let members: i64 = sqlx::query_scalar("SELECT count(*) FROM group_members WHERE group_id = $1")
        .bind(eng)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(members, 1, "people added by hand stay in their groups");
}
