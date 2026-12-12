#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Migrations 032 and 033 (sessions, credential lifecycle, audit events):
//! fresh install, upgrade from v0.2.1, rollback with the shipped script, and
//! re-upgrade. Rollback must not re-enable a disabled account or revive a
//! credential 0.3.0 ended.
//!
//! [`rollback_keeps_disabled_accounts_out`] uses the real v0.2.1 binary
//! (`CHECKGATE_BASELINE_SERVER_BIN`) and skips without it, unless
//! `CHECKGATE_REQUIRE_BASELINE` is set.

mod common;

use common::*;
use serde_json::json;
use std::path::Path;

const PASSWORD: &str = "lifecycle-password-1";
const ROLLBACK_SCRIPT: &str = "../scripts/rollback/v0.3.0-to-v0.2.1.sql";
/// The SESSION_SECRET an operator sets for the rolled-back deployment.
const ROTATED_SECRET: &str = "rotated-secret-abcdefghijklmnopqrstuvwxyz-0123456789";

fn script() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(ROLLBACK_SCRIPT)).unwrap()
}

fn session_cookie(resp: &reqwest::Response) -> Option<String> {
    resp.headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| {
            (v.starts_with("cg_session=") || v.starts_with("lg_session="))
                && !v.contains("Max-Age=0")
        })
        .map(|v| v.split(';').next().unwrap().to_string())
}

async fn login_status(server: &Server, email: &str) -> (u16, Option<String>) {
    let resp = reqwest::Client::new()
        .post(server.url("/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": email, "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    let cookie = session_cookie(&resp);
    (resp.status().as_u16(), cookie)
}

async fn get(server: &Server, path: &str, cookie: Option<&str>, bearer: Option<&str>) -> u16 {
    let mut req = reqwest::Client::new().get(server.url(path));
    if let Some(c) = cookie {
        req = req.header("Cookie", c);
    }
    if let Some(b) = bearer {
        req = req.header("Authorization", format!("Bearer {b}"));
    }
    req.send().await.unwrap().status().as_u16()
}

/// A fresh install has the session and audit tables, the new columns, and
/// the legacy-cookie marker.
#[tokio::test]
async fn fresh_install_schema() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_fresh").await;
    let _server = Server::spawn(&url, &env.redis_url, &[]).await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT table_name || '.' || column_name FROM information_schema.columns \
         WHERE (table_name = 'users' AND column_name IN ('disabled_at', 'sessions_valid_after', 'password_changed_at')) \
            OR (table_name = 'personal_access_tokens' AND column_name = 'parent_token_id') \
            OR (table_name = 'change_requests' AND column_name = 'requester_id_verified') \
         ORDER BY 1",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(columns.len(), 5, "{columns:?}");
    for table in ["user_sessions", "audit_events"] {
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(table)
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(exists, "{table}");
    }
    let since: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'sessions_v2_since'")
            .fetch_optional(&db)
            .await
            .unwrap();
    assert!(since.is_some());
    // The script refuses to run before SESSION_SECRET was rotated.
    let err = sqlx::raw_sql(&script()).execute(&db).await.unwrap_err();
    assert!(err.to_string().contains("SESSION_SECRET"), "{err}");
}

#[tokio::test]
async fn rollback_keeps_disabled_accounts_out() {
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
    let old_rotated = [
        (SERVER_BIN, Some(old_bin.as_str())),
        ("SESSION_SECRET", Some(ROTATED_SECRET)),
    ];
    let url = env.fresh_database("cg_m1a_rollback").await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();

    // 1. v0.2.1: Kim (to be disabled) and Lee, each with a token and a
    //    session cookie.
    let server = Server::spawn(&url, &env.redis_url, &old).await;
    let (admin, _, _) = complete_setup(&server).await;
    let mut ids = Vec::new();
    for email in ["kim@acme.test", "lee@acme.test"] {
        ids.push(
            request(
                &admin,
                "POST",
                &server.url("/api/users"),
                Some(json!({ "name": email, "email": email, "role": "viewer", "password": PASSWORD })),
                200,
            )
            .await["id"]
                .as_i64()
                .unwrap(),
        );
    }
    let kim = ids[0];
    let (status, kim_legacy) = login_status(&server, "kim@acme.test").await;
    assert_eq!(status, 200);
    let kim_legacy = kim_legacy.unwrap();
    assert!(kim_legacy.starts_with("lg_session="));
    let (_, lee_legacy) = login_status(&server, "lee@acme.test").await;
    let lee_legacy = lee_legacy.unwrap();
    let kim_token = request(
        &with_cookie_client(&kim_legacy),
        "POST",
        &server.url("/api/tokens"),
        Some(json!({ "name": "ci", "scope": "read_write" })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    drop(server);

    // 2. Upgrade: v0.2.1 cookies still work, as one revocable session each.
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    assert_eq!(
        get(&server, "/api/auth/me", Some(&kim_legacy), None).await,
        200
    );
    assert_eq!(
        get(&server, "/api/auth/me", Some(&lee_legacy), None).await,
        200
    );
    let admin_cookie = {
        let resp = reqwest::Client::new()
            .post(server.url("/api/auth/login"))
            .header("X-Checkgate-Request", "true")
            .json(&json!({ "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD }))
            .send()
            .await
            .unwrap();
        session_cookie(&resp).unwrap()
    };
    let admin_new = with_cookie_client(&admin_cookie);
    request(
        &admin_new,
        "POST",
        &server.url(&format!("/api/users/{kim}/disable")),
        None,
        200,
    )
    .await;
    assert_eq!(
        get(&server, "/api/auth/me", Some(&kim_legacy), None).await,
        401
    );
    assert_eq!(
        get(&server, "/api/projects", None, Some(&kim_token)).await,
        401
    );
    // Lee signs out everywhere: their v0.2.1 cookie is dead here too.
    request(
        &with_cookie_client(&lee_legacy),
        "POST",
        &server.url("/api/account/sessions/revoke-all"),
        None,
        200,
    )
    .await;
    assert_eq!(
        get(&server, "/api/auth/me", Some(&lee_legacy), None).await,
        401
    );
    let since: String =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'sessions_v2_since'")
            .fetch_one(&db)
            .await
            .unwrap();
    drop(server);

    // 3. v0.2.1 refuses the upgraded database until it is rolled back.
    let log = expect_startup_failure(&url, &env.redis_url, &old).await;
    assert!(log.contains("migrat"), "{log}");

    // 4. The script refuses to run until SESSION_SECRET was rotated.
    let mut conn = db.acquire().await.unwrap();
    let err = sqlx::raw_sql(&script())
        .execute(&mut *conn)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("SESSION_SECRET"), "{err}");
    // Nothing was changed: the script stopped inside its own transaction
    // (psql with ON_ERROR_STOP would exit here).
    sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await.unwrap();
    let still_applied: i64 =
        sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version >= 20261211000031")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    // 031–037 (035: single sign-on enforcement, M2; 036: roles, M3; 037:
    // groups and provisioning, M4).
    assert_eq!(still_applied, 7);
    sqlx::raw_sql("SET checkgate.session_secret_rotated = 'yes'")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::raw_sql(&script()).execute(&mut *conn).await.unwrap();
    // Running it twice is harmless.
    sqlx::raw_sql(&script()).execute(&mut *conn).await.unwrap();
    drop(conn);

    // Why the rotation is required: with the OLD secret, v0.2.1 would accept
    // the cookies 0.3.0 had ended (it keeps sessions in the cookie only).
    let unsafe_server = Server::spawn(&url, &env.redis_url, &old).await;
    assert_eq!(
        get(&unsafe_server, "/api/auth/me", Some(&lee_legacy), None).await,
        200
    );
    // The disabled account stays out even so: password and token are parked.
    assert_eq!(login_status(&unsafe_server, "kim@acme.test").await.0, 401);
    assert_eq!(
        get(&unsafe_server, "/api/projects", None, Some(&kim_token)).await,
        401
    );
    drop(unsafe_server);

    // 5. v0.2.1 with the rotated secret, as the script requires.
    let server = Server::spawn(&url, &env.redis_url, &old_rotated).await;
    assert_eq!(
        get(&server, "/api/auth/me", Some(&lee_legacy), None).await,
        401
    );
    assert_eq!(
        get(&server, "/api/auth/me", Some(&kim_legacy), None).await,
        401
    );
    assert_eq!(
        login_status(&server, "kim@acme.test").await.0,
        401,
        "disabled stays out"
    );
    assert_eq!(
        get(&server, "/api/projects", None, Some(&kim_token)).await,
        401
    );
    assert_eq!(login_status(&server, "lee@acme.test").await.0, 200);
    drop(server);

    // 6. Re-upgrade: Kim is still disabled (the right password says so), and
    //    reactivation restores the original password and token.
    let server = Server::spawn(
        &url,
        &env.redis_url,
        &[("SESSION_SECRET", Some(ROTATED_SECRET))],
    )
    .await;
    assert_eq!(login_status(&server, "kim@acme.test").await.0, 403);
    assert_eq!(
        get(&server, "/api/projects", None, Some(&kim_token)).await,
        401
    );
    let since_again: String =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'sessions_v2_since'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(since, since_again, "the legacy window is never reopened");
    let parked: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM users WHERE password_hash LIKE 'cg-disabled:%') \
              + (SELECT count(*) FROM personal_access_tokens WHERE token_hash LIKE 'cg-disabled:%')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(parked, 0);
    let admin_cookie = {
        let resp = reqwest::Client::new()
            .post(server.url("/api/auth/login"))
            .header("X-Checkgate-Request", "true")
            .json(&json!({ "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD }))
            .send()
            .await
            .unwrap();
        session_cookie(&resp).unwrap()
    };
    request(
        &with_cookie_client(&admin_cookie),
        "POST",
        &server.url(&format!("/api/users/{kim}/enable")),
        None,
        200,
    )
    .await;
    assert_eq!(login_status(&server, "kim@acme.test").await.0, 200);
    assert_eq!(
        get(&server, "/api/projects", None, Some(&kim_token)).await,
        200
    );
    // Sessions ended before the rollback stay ended.
    let revived: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM user_sessions WHERE user_id = $1 AND auth_method = 'legacy' AND revoked_at IS NULL",
    )
    .bind(kim)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(revived, 0);
}

fn with_cookie_client(cookie: &str) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("Cookie", cookie.parse().unwrap());
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap()
}
