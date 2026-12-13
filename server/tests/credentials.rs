#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Revocable sessions and credential lifecycle (v0.3.0 M1a).
//!
//! Every test drives the real binary over HTTP, most with two instances on
//! one database and one Redis, because the guarantee under test is "effective
//! on every instance at the next request". Cookies are sent as fixed headers,
//! so a test can keep a copy of a cookie the way a thief would.
//!
//! Needs `CHECKGATE_TEST_DATABASE_URL` and `CHECKGATE_TEST_REDIS_URL`.

mod common;

use common::chaos::ChaosProxy;
use common::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PASSWORD: &str = "credential-pass-1";

// ── Helpers ─────────────────────────────────────────────────────────────────

/// The `name=value` pair of the session cookie a response set.
fn session_cookie(resp: &reqwest::Response) -> Option<String> {
    resp.headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| {
            (v.starts_with("cg_session=") || v.starts_with("__Host-cg_session="))
                && !v.contains("Max-Age=0")
        })
        .map(|v| v.split(';').next().unwrap().to_string())
}

/// A client that always sends `cookie` (and nothing it is told to store).
fn with_cookie(cookie: &str) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("Cookie", cookie.parse().unwrap());
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap()
}

/// Signs in and returns the session cookie pair.
async fn sign_in(server: &Server, email: &str, password: &str) -> String {
    let resp = reqwest::Client::new()
        .post(server.url("/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": email, "password": password }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "login {email}");
    session_cookie(&resp).expect("session cookie")
}

async fn code(client: &reqwest::Client, method: &str, url: &str, body: Option<Value>) -> u16 {
    let mut req = client
        .request(method.parse().unwrap(), url)
        .header("X-Checkgate-Request", "true");
    if let Some(body) = body {
        req = req.json(&body);
    }
    req.send().await.unwrap().status().as_u16()
}

async fn me(server: &Server, cookie: &str) -> u16 {
    code(
        &with_cookie(cookie),
        "GET",
        &server.url("/api/auth/me"),
        None,
    )
    .await
}

async fn new_user(admin: &reqwest::Client, server: &Server, email: &str, role: &str) -> i64 {
    request(
        admin,
        "POST",
        &server.url("/api/users"),
        Some(json!({ "name": email, "email": email, "role": role, "password": PASSWORD })),
        200,
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

async fn project_of(admin: &reqwest::Client, server: &Server) -> String {
    request(admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn add_member(
    admin: &reqwest::Client,
    server: &Server,
    project: &str,
    user: i64,
    role: &str,
) {
    request(
        admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/members")),
        Some(json!({ "user_id": user, "role": role })),
        200,
    )
    .await;
}

/// Creates a token with `client` and returns (token, id).
async fn mint(client: &reqwest::Client, server: &Server, body: Value) -> (String, i64) {
    let v = request(client, "POST", &server.url("/api/tokens"), Some(body), 200).await;
    (
        v["token"].as_str().unwrap().to_string(),
        v["id"].as_i64().unwrap(),
    )
}

fn rw(name: &str) -> Value {
    json!({ "name": name, "scope": "read_write" })
}

async fn db(url: &str) -> sqlx::PgPool {
    sqlx::PgPool::connect(url).await.unwrap()
}

/// A v0.2.x `lg_session` cookie, encrypted the way v0.2.1 did it.
fn legacy_cookie(user_id: i64, email: &str, expires_at: i64) -> String {
    let key = cookie::Key::derive_from(SESSION_SECRET.as_bytes());
    let mut jar = cookie::CookieJar::new();
    let payload = json!({ "user_id": user_id, "expires_at": expires_at, "email": email,
                          "name": email, "role": "viewer" })
    .to_string();
    jar.private_mut(&key)
        .add(cookie::Cookie::new("lg_session", payload));
    format!("lg_session={}", jar.get("lg_session").unwrap().value())
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .cast_signed()
}

/// Opens an SSE stream and returns it once the server accepted it.
async fn open_stream(client: &reqwest::Client, url: &str) -> reqwest::Response {
    let resp = client.get(url).send().await.unwrap();
    assert_eq!(resp.status(), 200, "open stream {url}");
    resp
}

/// How long until the server ends `stream`; `None` if it is still open after
/// `within`.
async fn ends_within(mut stream: reqwest::Response, within: Duration) -> Option<Duration> {
    let start = Instant::now();
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, stream.chunk()).await {
            Err(_) => return None,
            Ok(Ok(Some(_))) => {}
            Ok(Ok(None) | Err(_)) => return Some(start.elapsed()),
        }
    }
}

async fn audit_actions(db: &sqlx::PgPool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT action, outcome FROM audit_events ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap()
}

// ── Tests ───────────────────────────────────────────────────────────────────

/// Logout, "sign out everywhere" and administrator revocation on one instance
/// are effective on the other at its next request.
#[tokio::test]
async fn sessions_are_revoked_on_every_instance() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_revoke").await;
    let a = Server::spawn(&url, &env.redis_url, &[]).await;
    let b = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&a).await;
    let user = new_user(&admin, &a, "ana@acme.test", "viewer").await;

    // Logout on A ends the session on B.
    let c1 = sign_in(&a, "ana@acme.test", PASSWORD).await;
    assert_eq!(me(&b, &c1).await, 200);
    assert_eq!(
        code(&with_cookie(&c1), "POST", &a.url("/api/auth/logout"), None).await,
        204
    );
    assert_eq!(
        me(&b, &c1).await,
        401,
        "a copy of a logged-out cookie is dead everywhere"
    );
    assert_eq!(me(&a, &c1).await, 401);

    // Sign out everywhere from B ends A's sessions too, this browser included.
    let c2 = sign_in(&a, "ana@acme.test", PASSWORD).await;
    let c3 = sign_in(&b, "ana@acme.test", PASSWORD).await;
    let listed = request(
        &with_cookie(&c2),
        "GET",
        &a.url("/api/account/sessions"),
        None,
        200,
    )
    .await;
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["current"] == json!(true))
            .count(),
        1
    );
    let out = request(
        &with_cookie(&c2),
        "POST",
        &b.url("/api/account/sessions/revoke-all"),
        None,
        200,
    )
    .await;
    assert_eq!(out["sessions_ended"], 2);
    assert_eq!(me(&a, &c3).await, 401);
    assert_eq!(me(&a, &c2).await, 401);

    // One session, by its owner, from another one.
    let c4 = sign_in(&a, "ana@acme.test", PASSWORD).await;
    let c5 = sign_in(&a, "ana@acme.test", PASSWORD).await;
    let sessions = request(
        &with_cookie(&c5),
        "GET",
        &a.url("/api/account/sessions"),
        None,
        200,
    )
    .await;
    let other = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["current"] == json!(false))
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    request(
        &with_cookie(&c5),
        "DELETE",
        &b.url(&format!("/api/account/sessions/{other}")),
        None,
        204,
    )
    .await;
    assert_eq!(me(&a, &c4).await, 401);
    assert_eq!(me(&a, &c5).await, 200);

    // An administrator: one session, then all.
    let c6 = sign_in(&a, "ana@acme.test", PASSWORD).await;
    let listed = request(
        &admin,
        "GET",
        &b.url(&format!("/api/users/{user}/sessions")),
        None,
        200,
    )
    .await;
    assert_eq!(listed.as_array().unwrap().len(), 2);
    let c5_id = request(
        &with_cookie(&c5),
        "GET",
        &a.url("/api/account/sessions"),
        None,
        200,
    )
    .await
    .as_array()
    .unwrap()
    .iter()
    .find(|s| s["current"] == json!(true))
    .unwrap()["id"]
        .as_i64()
        .unwrap();
    request(
        &admin,
        "DELETE",
        &a.url(&format!("/api/users/{user}/sessions/{c5_id}")),
        None,
        204,
    )
    .await;
    assert_eq!(me(&b, &c5).await, 401);
    assert_eq!(me(&b, &c6).await, 200);
    let out = request(
        &admin,
        "DELETE",
        &a.url(&format!("/api/users/{user}/sessions")),
        None,
        200,
    )
    .await;
    assert_eq!(out["sessions_ended"], 1);
    assert_eq!(me(&b, &c6).await, 401);
    // Revoking again finds nothing; another account's session id is 404.
    assert_eq!(
        code(
            &admin,
            "DELETE",
            &a.url(&format!("/api/users/{user}/sessions/{c5_id}")),
            None
        )
        .await,
        404
    );
}

/// Disabling an account stops its sessions, tokens (and their descendants)
/// and streams on every instance, and its sign-in. Reactivating restores the
/// tokens, never the sessions. The last enabled admin cannot be removed.
#[tokio::test]
async fn disabling_an_account_stops_every_credential() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_disable").await;
    let a = Server::spawn(&url, &env.redis_url, &[]).await;
    let b = Server::spawn(
        &url,
        &env.redis_url,
        &[("SSE_SESSION_RECHECK_SECS", Some("60"))],
    )
    .await;
    let (admin, _, prod) = complete_setup(&a).await;
    let db = db(&url).await;
    let project = project_of(&admin, &a).await;
    let ben = new_user(&admin, &a, "ben@acme.test", "viewer").await;
    let cy = new_user(&admin, &a, "cy@acme.test", "viewer").await;
    add_member(&admin, &a, &project, ben, "editor").await;
    add_member(&admin, &a, &project, cy, "viewer").await;

    let session = sign_in(&a, "ben@acme.test", PASSWORD).await;
    let (pat, _) = mint(&with_cookie(&session), &a, rw("ci")).await;
    let (child, _) = mint(
        &bearer_client(&pat),
        &a,
        json!({ "name": "child", "scope": "read_only" }),
    )
    .await;
    let flags = b.url(&format!("/api/environments/{prod}/flags"));
    assert_eq!(code(&bearer_client(&child), "GET", &flags, None).await, 200);

    // Streams on B, by session and by token; Cy's stays open (control).
    let s_stream = open_stream(&with_cookie(&session), &b.url("/stream")).await;
    let t_stream = open_stream(&bearer_client(&pat), &b.url("/stream")).await;
    let cy_cookie = sign_in(&b, "cy@acme.test", PASSWORD).await;
    let control = open_stream(&with_cookie(&cy_cookie), &b.url("/stream")).await;
    let s_end = tokio::spawn(ends_within(s_stream, Duration::from_secs(10)));
    let t_end = tokio::spawn(ends_within(t_stream, Duration::from_secs(10)));
    let c_end = tokio::spawn(ends_within(control, Duration::from_secs(6)));
    tokio::time::sleep(Duration::from_millis(500)).await;

    let out = request(
        &admin,
        "POST",
        &a.url(&format!("/api/users/{ben}/disable")),
        None,
        200,
    )
    .await;
    assert_eq!(out["sessions_ended"], 1);
    for server in [&a, &b] {
        assert_eq!(me(server, &session).await, 401);
        assert_eq!(
            code(
                &bearer_client(&pat),
                "GET",
                &server.url("/api/projects"),
                None
            )
            .await,
            401
        );
        assert_eq!(
            code(
                &bearer_client(&child),
                "GET",
                &server.url("/api/projects"),
                None
            )
            .await,
            401
        );
    }
    // Recheck every 60 s on B: closing within seconds is the signal's work.
    let s = s_end.await.unwrap().expect("session stream closed");
    let t = t_end.await.unwrap().expect("token stream closed");
    assert!(
        s < Duration::from_secs(5) && t < Duration::from_secs(5),
        "{s:?} {t:?}"
    );
    assert_eq!(
        c_end.await.unwrap(),
        None,
        "another user's stream stays open"
    );

    // Sign-in: the right password says "disabled"; a wrong one reveals nothing.
    let resp = reqwest::Client::new()
        .post(a.url("/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": "ben@acme.test", "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    assert!(resp.text().await.unwrap().contains("disabled"));
    assert_eq!(
        code(
            &reqwest::Client::new(),
            "POST",
            &a.url("/api/auth/login"),
            Some(json!({ "email": "ben@acme.test", "password": "wrong-password" }))
        )
        .await,
        401
    );
    let users = request(&admin, "GET", &a.url("/api/users"), None, 200).await;
    let row = users
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == json!(ben))
        .unwrap();
    assert!(row["disabled_at"].is_string());
    assert_eq!(row["active_sessions"], 0);

    // Reactivation: tokens work again, the old session does not.
    request(
        &admin,
        "POST",
        &b.url(&format!("/api/users/{ben}/enable")),
        None,
        200,
    )
    .await;
    assert_eq!(
        code(&bearer_client(&pat), "GET", &a.url("/api/projects"), None).await,
        200
    );
    assert_eq!(
        code(&bearer_client(&child), "GET", &a.url("/api/projects"), None).await,
        200
    );
    assert_eq!(me(&a, &session).await, 401);
    sign_in(&a, "ben@acme.test", PASSWORD).await;

    // Guards: yourself, and the last enabled admin (also through delete).
    let admin_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(
        code(
            &admin,
            "POST",
            &a.url(&format!("/api/users/{admin_id}/disable")),
            None
        )
        .await,
        422
    );
    // M5-3: administrators come from an approved grant (helper).
    let second = new_user(&admin, &a, "second@acme.test", "viewer").await;
    grant_admin(&url, second).await;
    let second_client = with_cookie(&sign_in(&a, "second@acme.test", PASSWORD).await);
    request(
        &second_client,
        "POST",
        &a.url(&format!("/api/users/{admin_id}/disable")),
        None,
        200,
    )
    .await;
    // `second` is now the only enabled admin.
    assert_eq!(
        code(
            &second_client,
            "POST",
            &a.url(&format!("/api/users/{second}/disable")),
            None
        )
        .await,
        422
    );
    // M5-3: administrators come from an approved grant (helper).
    let third = new_user(&second_client, &a, "third@acme.test", "viewer").await;
    grant_admin(&url, third).await;
    let third_client = with_cookie(&sign_in(&a, "third@acme.test", PASSWORD).await);
    request(
        &third_client,
        "POST",
        &a.url(&format!("/api/users/{second}/disable")),
        None,
        200,
    )
    .await;
    assert_eq!(
        code(
            &third_client,
            "DELETE",
            &a.url(&format!("/api/users/{third}")),
            None
        )
        .await,
        422,
        "self"
    );
    // Deleting a disabled admin is allowed; the enabled one stays.
    request(
        &third_client,
        "DELETE",
        &a.url(&format!("/api/users/{second}")),
        None,
        204,
    )
    .await;
    // Refusals were not audited as successes.
    let disables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action = 'admin.user.disable' AND outcome = 'success'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(disables, 3, "ben, the first admin, second");
}

/// D-09: a token may create tokens, never more capable or longer-lived ones,
/// and revoking a token revokes everything it created, transitively.
#[tokio::test]
async fn token_families_cascade_and_never_escalate() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_tokens").await;
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&server).await;
    let projects = server.url("/api/projects");
    let ok = |t: String| {
        let projects = projects.clone();
        async move { code(&bearer_client(&t), "GET", &projects, None).await }
    };

    let (root, root_id) = mint(&admin, &server, rw("root")).await;
    let (c1, c1_id) = mint(&bearer_client(&root), &server, rw("c1")).await;
    let (g, _) = mint(
        &bearer_client(&c1),
        &server,
        json!({ "name": "g", "scope": "read_only" }),
    )
    .await;
    let (c2, _) = mint(
        &bearer_client(&root),
        &server,
        json!({ "name": "c2", "scope": "propose" }),
    )
    .await;
    let (other, _) = mint(&admin, &server, rw("unrelated")).await;
    let list = request(&admin, "GET", &server.url("/api/tokens"), None, 200).await;
    let parent = |name: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()["parent_token_id"]
            .clone()
    };
    assert_eq!(parent("root"), Value::Null, "created from a session");
    assert_eq!(parent("c1"), json!(root_id));
    assert_eq!(parent("g"), json!(c1_id));

    // Revoking the middle revokes below it, not beside or above.
    request(
        &admin,
        "DELETE",
        &server.url(&format!("/api/tokens/{c1_id}")),
        None,
        204,
    )
    .await;
    assert_eq!(ok(c1.clone()).await, 401);
    assert_eq!(ok(g.clone()).await, 401);
    assert_eq!(ok(root.clone()).await, 200);
    assert_eq!(ok(c2.clone()).await, 200);
    // A token revoking itself takes its family with it.
    request(
        &bearer_client(&root),
        "DELETE",
        &server.url(&format!("/api/tokens/{root_id}")),
        None,
        204,
    )
    .await;
    assert_eq!(ok(root).await, 401);
    assert_eq!(ok(c2).await, 401);
    assert_eq!(ok(other.clone()).await, 200);

    // No escalation of scope or lifetime.
    let (ro, _) = mint(
        &admin,
        &server,
        json!({ "name": "ro", "scope": "read_only" }),
    )
    .await;
    let (prop, _) = mint(&admin, &server, json!({ "name": "p", "scope": "propose" })).await;
    let (short, _) = mint(
        &admin,
        &server,
        json!({ "name": "s", "scope": "read_write", "expires_in_days": 1 }),
    )
    .await;
    let tokens = server.url("/api/tokens");
    for (t, body) in [
        (&ro, json!({ "name": "x", "scope": "read_write" })),
        (&ro, json!({ "name": "x", "scope": "propose" })),
        (&prop, json!({ "name": "x", "scope": "read_write" })),
        (&short, json!({ "name": "x", "scope": "read_only" })),
        (
            &short,
            json!({ "name": "x", "scope": "read_only", "expires_in_days": 30 }),
        ),
        // Created a moment later, a one-day child would outlive its parent.
        (
            &short,
            json!({ "name": "x", "scope": "read_only", "expires_in_days": 1 }),
        ),
    ] {
        assert_eq!(
            code(&bearer_client(t), "POST", &tokens, Some(body.clone())).await,
            403,
            "{body}"
        );
    }
    let (month, _) = mint(
        &admin,
        &server,
        json!({ "name": "m", "scope": "read_write", "expires_in_days": 30 }),
    )
    .await;
    assert_eq!(
        code(
            &bearer_client(&month),
            "POST",
            &tokens,
            Some(json!({ "name": "ok", "scope": "read_only", "expires_in_days": 29 }))
        )
        .await,
        200
    );
}

/// Creating tokens with a parent while the parent is being revoked never
/// leaves a working descendant.
#[tokio::test]
async fn concurrent_minting_and_parent_revocation_leave_no_survivor() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_token_race").await;
    let server = Server::spawn(
        &url,
        &env.redis_url,
        &[("RATE_LIMIT_API_PER_MINUTE", Some("0"))],
    )
    .await;
    let (admin, _, _) = complete_setup(&server).await;
    let db = db(&url).await;
    let mut created_total = 0;
    for round in 0..10 {
        let (root, root_id) = mint(&admin, &server, rw(&format!("root{round}"))).await;
        let mut tasks = Vec::new();
        for i in 0..8 {
            let client = bearer_client(&root);
            let url = server.url("/api/tokens");
            tasks.push(tokio::spawn(async move {
                let resp = client
                    .post(url)
                    .json(&json!({ "name": format!("kid{i}"), "scope": "read_write" }))
                    .send()
                    .await
                    .unwrap();
                let status = resp.status().as_u16();
                let body: Value = resp.json().await.unwrap_or(Value::Null);
                (status, body["token"].as_str().map(str::to_string))
            }));
            if i == 3 {
                let admin = admin.clone();
                let url = server.url(&format!("/api/tokens/{root_id}"));
                tasks.push(tokio::spawn(async move {
                    (code(&admin, "DELETE", &url, None).await, None)
                }));
            }
        }
        // Check only after every request has finished, the revocation
        // included: a token checked earlier may simply predate it.
        let mut minted = Vec::new();
        for task in tasks {
            let (status, token) = task.await.unwrap();
            assert!(matches!(status, 200 | 204 | 401), "unexpected {status}");
            minted.extend(token);
        }
        for token in minted {
            created_total += 1;
            assert_eq!(
                code(
                    &bearer_client(&token),
                    "GET",
                    &server.url("/api/projects"),
                    None
                )
                .await,
                401,
                "a descendant survived its parent's revocation"
            );
        }
        let survivors: i64 = sqlx::query_scalar(
            "WITH RECURSIVE fam AS (SELECT id FROM personal_access_tokens WHERE id = $1 \
             UNION ALL SELECT t.id FROM personal_access_tokens t JOIN fam ON t.parent_token_id = fam.id) \
             SELECT count(*) FROM fam",
        )
        .bind(root_id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(survivors, 0);
    }
    eprintln!(
        "tokens created before their parent's revocation, then revoked with it: {created_total}"
    );
}

/// The cookie is `__Host-` with every attribute it needs; a sign-in always
/// issues a new id and ends the session the browser presented (fixation).
#[tokio::test]
async fn cookie_attributes_and_session_fixation() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_fixation").await;
    let server = Server::spawn(&url, &env.redis_url, &[("COOKIE_SECURE", Some("true"))]).await;
    let key: Value = reqwest::Client::new()
        .get(server.url("/api/setup/key"))
        .header("X-Checkgate-Setup-Token", SETUP_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(key["key"].is_string());
    let resp = post_setup(
        &reqwest::Client::new(),
        &server.base,
        Some(SETUP_TOKEN),
        &setup_body(ADMIN_EMAIL, ADMIN_PASSWORD),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let set = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .find(|v| v.starts_with("__Host-cg_session="))
        .expect("__Host- cookie");
    for attr in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/"] {
        assert!(set.contains(attr), "{attr} missing: {set}");
    }
    assert!(!set.contains("Domain"), "{set}");
    let admin_cookie = set.split(';').next().unwrap().to_string();
    let admin = with_cookie(&admin_cookie);
    new_user(&admin, &server, "victim@acme.test", "viewer").await;
    new_user(&admin, &server, "attacker@acme.test", "viewer").await;

    // The attacker plants their own session in the victim's browser.
    let planted = sign_in(&server, "attacker@acme.test", PASSWORD).await;
    let resp = with_cookie(&planted)
        .post(server.url("/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": "victim@acme.test", "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let victim = session_cookie(&resp).unwrap();
    assert_ne!(victim, planted);
    assert_eq!(
        me(&server, &planted).await,
        401,
        "the presented session ended"
    );
    let who = request(
        &with_cookie(&victim),
        "GET",
        &server.url("/api/auth/me"),
        None,
        200,
    )
    .await;
    assert_eq!(who["email"], "victim@acme.test");

    // A made-up cookie value is never adopted.
    let forged = "__Host-cg_session=00000000000000000000000000000000";
    assert_eq!(me(&server, forged).await, 401);
}

/// D-01: a v0.2.x cookie maps to exactly one revocable session, keeps its own
/// expiry and issue time, and is refused once revoked, once its account
/// signed out everywhere or was disabled, when it claims a longer life, and
/// after the seven-day window.
#[tokio::test]
async fn legacy_cookies_convert_once_and_stay_revocable() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_legacy").await;
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&server).await;
    let db = db(&url).await;
    let dee = new_user(&admin, &server, "dee@acme.test", "viewer").await;

    // Issued a day ago: six days left.
    let issued = now() - 86_400;
    let l1 = legacy_cookie(dee, "dee@acme.test", issued + 7 * 86_400);
    let mut tasks = Vec::new();
    for _ in 0..12 {
        let (client, url) = (with_cookie(&l1), server.url("/api/auth/me"));
        tasks.push(tokio::spawn(async move {
            client.get(url).send().await.unwrap().status().as_u16()
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), 200);
    }
    let rows: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT auth_method, extract(epoch FROM created_at)::bigint, extract(epoch FROM expires_at)::bigint \
         FROM user_sessions WHERE user_id = $1",
    )
    .bind(dee)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![("legacy".to_string(), issued, issued + 7 * 86_400)],
        "one row, never extended"
    );
    // It shows up, and ends, like any session.
    let listed = request(
        &with_cookie(&l1),
        "GET",
        &server.url("/api/account/sessions"),
        None,
        200,
    )
    .await;
    assert_eq!(listed[0]["auth_method"], "legacy");
    assert_eq!(
        code(
            &with_cookie(&l1),
            "POST",
            &server.url("/api/auth/logout"),
            None
        )
        .await,
        204
    );
    assert_eq!(me(&server, &l1).await, 401, "replay after logout");

    // A cookie never seen before is refused once its account signed out
    // everywhere: it was issued before that.
    let l2 = legacy_cookie(dee, "dee@acme.test", issued + 7 * 86_400 + 1);
    let v2 = sign_in(&server, "dee@acme.test", PASSWORD).await;
    request(
        &with_cookie(&v2),
        "POST",
        &server.url("/api/account/sessions/revoke-all"),
        None,
        200,
    )
    .await;
    assert_eq!(me(&server, &l2).await, 401);
    // Cookies below are issued after that sign-out (by an older instance in a
    // rolling upgrade, say): a v0.2.x cookie is issued 7 days before it expires.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let issued_now = || now() + 7 * 86_400;

    // Longer than a v0.2.x cookie ever lived; expired; disabled; deleted.
    let fresh = now();
    assert_eq!(
        me(
            &server,
            &legacy_cookie(dee, "dee@acme.test", fresh + 8 * 86_400)
        )
        .await,
        401
    );
    assert_eq!(
        me(&server, &legacy_cookie(dee, "dee@acme.test", fresh - 1)).await,
        401
    );
    let l3 = legacy_cookie(dee, "dee@acme.test", issued_now());
    assert_eq!(me(&server, &l3).await, 200);
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/users/{dee}/disable")),
        None,
        200,
    )
    .await;
    assert_eq!(me(&server, &l3).await, 401);
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/users/{dee}/enable")),
        None,
        200,
    )
    .await;
    assert_eq!(
        me(&server, &l3).await,
        401,
        "revoked at disable, not revived"
    );
    let gone = new_user(&admin, &server, "gone@acme.test", "viewer").await;
    let lg = legacy_cookie(gone, "gone@acme.test", issued_now());
    assert_eq!(me(&server, &lg).await, 200);
    request(
        &admin,
        "DELETE",
        &server.url(&format!("/api/users/{gone}")),
        None,
        204,
    )
    .await;
    assert_eq!(me(&server, &lg).await, 401);

    // After the window, never again (the cutoff is read at startup).
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let l4 = legacy_cookie(dee, "dee@acme.test", issued_now());
    assert_eq!(me(&server, &l4).await, 200);
    sqlx::query(
        "UPDATE settings SET value = to_char((NOW() - interval '8 days') AT TIME ZONE 'UTC', \
         'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') WHERE key = 'sessions_v2_since'",
    )
    .execute(&db)
    .await
    .unwrap();
    let mut server = server;
    server = Server::restart(server, &url, &env.redis_url, &[]).await;
    let l5 = legacy_cookie(dee, "dee@acme.test", issued_now());
    assert_eq!(me(&server, &l5).await, 401);
    assert_eq!(
        me(&server, &l4).await,
        401,
        "converted rows are refused after the window too"
    );
}

/// The absolute limit and the optional idle limit, and that activity slides
/// the idle limit but never past the absolute one.
#[tokio::test]
async fn absolute_and_idle_expiry() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_expiry").await;
    let server = Server::spawn(
        &url,
        &env.redis_url,
        &[
            ("SESSION_IDLE_TIMEOUT_MINUTES", Some("5")),
            ("SESSION_MAX_AGE_HOURS", Some("1")),
        ],
    )
    .await;
    let (admin, _, _) = complete_setup(&server).await;
    let db = db(&url).await;
    new_user(&admin, &server, "eli@acme.test", "viewer").await;

    let session_row = |db: sqlx::PgPool| async move {
        sqlx::query_as::<_, (i64, i64, Option<i64>)>(
            "SELECT s.id, extract(epoch FROM s.expires_at - s.created_at)::bigint, \
                    extract(epoch FROM s.idle_expires_at - NOW())::bigint \
             FROM user_sessions s JOIN users u ON u.id = s.user_id \
             WHERE u.email = 'eli@acme.test' AND s.revoked_at IS NULL ORDER BY s.id DESC LIMIT 1",
        )
        .fetch_one(&db)
        .await
        .unwrap()
    };

    // Idle limit.
    let c = sign_in(&server, "eli@acme.test", PASSWORD).await;
    let (id, life, idle) = session_row(db.clone()).await;
    assert_eq!(life, 3600);
    assert!((290..=300).contains(&idle.unwrap()), "{idle:?}");
    sqlx::query(
        "UPDATE user_sessions SET idle_expires_at = NOW() - interval '1 second' WHERE id = $1",
    )
    .bind(id)
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(me(&server, &c).await, 401);

    // Activity slides it, capped by the absolute expiry.
    let c = sign_in(&server, "eli@acme.test", PASSWORD).await;
    let (id, _, _) = session_row(db.clone()).await;
    sqlx::query(
        "UPDATE user_sessions SET last_seen_at = NOW() - interval '2 minutes', \
         idle_expires_at = NOW() + interval '1 minute' WHERE id = $1",
    )
    .bind(id)
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(me(&server, &c).await, 200);
    let (_, _, idle) = session_row(db.clone()).await;
    assert!(idle.unwrap() >= 290, "slid to five minutes: {idle:?}");
    sqlx::query(
        "UPDATE user_sessions SET last_seen_at = NOW() - interval '2 minutes', \
         expires_at = NOW() + interval '2 minutes' WHERE id = $1",
    )
    .bind(id)
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(me(&server, &c).await, 200);
    let (_, _, idle) = session_row(db.clone()).await;
    assert!(
        idle.unwrap() <= 120,
        "never past the absolute expiry: {idle:?}"
    );

    // Absolute limit.
    sqlx::query("UPDATE user_sessions SET expires_at = NOW() - interval '1 second' WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(me(&server, &c).await, 401);
}

/// Changing the password ends every other session (and stolen copies of this
/// one), rotates this browser's session id, keeps tokens, and needs the
/// current password.
#[tokio::test]
async fn password_change_rotates_and_ends_other_sessions() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_password").await;
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&server).await;
    let db = db(&url).await;
    new_user(&admin, &server, "fay@acme.test", "viewer").await;
    let here = sign_in(&server, "fay@acme.test", PASSWORD).await;
    let elsewhere = sign_in(&server, "fay@acme.test", PASSWORD).await;
    let (pat, _) = mint(&with_cookie(&here), &server, rw("ci")).await;
    let change = server.url("/api/account/password");

    let body = |cur: &str, new: &str| json!({ "current_password": cur, "new_password": new });
    assert_eq!(
        code(
            &with_cookie(&here),
            "POST",
            &change,
            Some(body("wrong", "new-password-1"))
        )
        .await,
        401
    );
    assert_eq!(
        code(
            &with_cookie(&here),
            "POST",
            &change,
            Some(body(PASSWORD, "short"))
        )
        .await,
        422
    );
    assert_eq!(
        code(
            &bearer_client(&pat),
            "POST",
            &change,
            Some(body(PASSWORD, "new-password-1"))
        )
        .await,
        403
    );
    assert_eq!(
        me(&server, &elsewhere).await,
        200,
        "failed attempts change nothing"
    );

    let resp = with_cookie(&here)
        .post(&change)
        .header("X-Checkgate-Request", "true")
        .json(&body(PASSWORD, "new-password-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let rotated = session_cookie(&resp).expect("new session id");
    assert_ne!(rotated, here);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["other_sessions_ended"],
        1
    );
    assert_eq!(me(&server, &here).await, 401, "the old id of this browser");
    assert_eq!(me(&server, &elsewhere).await, 401);
    assert_eq!(me(&server, &rotated).await, 200);
    assert_eq!(
        code(
            &bearer_client(&pat),
            "GET",
            &server.url("/api/projects"),
            None
        )
        .await,
        200
    );
    assert_eq!(
        code(
            &reqwest::Client::new(),
            "POST",
            &server.url("/api/auth/login"),
            Some(json!({ "email": "fay@acme.test", "password": PASSWORD }))
        )
        .await,
        401
    );
    sign_in(&server, "fay@acme.test", "new-password-1").await;

    let actions = audit_actions(&db).await;
    assert!(actions.contains(&("auth.password.change".into(), "failure".into())));
    assert!(actions.contains(&("auth.password.change".into(), "success".into())));
}

/// Revocation does not depend on Redis: REST requests read the session row,
/// and a stream whose Redis link is down closes at its periodic recheck.
#[tokio::test]
async fn streams_close_on_revocation_with_and_without_redis() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_redis").await;
    let (proxy, proxied) = ChaosProxy::for_url(&env.redis_url).await;
    let a = Server::spawn(&url, &env.redis_url, &[]).await;
    let b = Server::spawn(&url, &proxied, &[("SSE_SESSION_RECHECK_SECS", Some("3"))]).await;
    let (admin, _, _) = complete_setup(&a).await;
    let project = project_of(&admin, &a).await;
    let gil = new_user(&admin, &a, "gil@acme.test", "viewer").await;
    let hal = new_user(&admin, &a, "hal@acme.test", "viewer").await;
    add_member(&admin, &a, &project, gil, "viewer").await;
    add_member(&admin, &a, &project, hal, "viewer").await;

    // Healthy Redis: the signal closes B's stream at once.
    let g1 = sign_in(&a, "gil@acme.test", PASSWORD).await;
    let stream = open_stream(&with_cookie(&g1), &b.url("/stream")).await;
    let end = tokio::spawn(ends_within(stream, Duration::from_secs(10)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    request(
        &admin,
        "DELETE",
        &a.url(&format!("/api/users/{gil}/sessions")),
        None,
        200,
    )
    .await;
    let took = end.await.unwrap().expect("closed");
    assert!(took < Duration::from_secs(3), "signal: {took:?}");

    // B's Redis link down: no signal reaches B.
    let g2 = sign_in(&a, "gil@acme.test", PASSWORD).await;
    let h = sign_in(&a, "hal@acme.test", PASSWORD).await;
    let stream = open_stream(&with_cookie(&g2), &b.url("/stream")).await;
    let control = open_stream(&with_cookie(&h), &b.url("/stream")).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    proxy.refuse();
    let end = tokio::spawn(ends_within(stream, Duration::from_secs(15)));
    let c_end = tokio::spawn(ends_within(control, Duration::from_secs(9)));
    request(
        &admin,
        "DELETE",
        &a.url(&format!("/api/users/{gil}/sessions")),
        None,
        200,
    )
    .await;
    assert_eq!(me(&b, &g2).await, 401, "REST never depends on Redis");
    let took = end.await.unwrap().expect("closed by the recheck");
    assert!(took < Duration::from_secs(12), "recheck: {took:?}");
    assert_eq!(
        c_end.await.unwrap(),
        None,
        "an unaffected stream stays open"
    );
    proxy.heal();
}

/// S-11: the CSRF exemption holds only when a bearer token is what
/// authenticated the request.
#[tokio::test]
async fn csrf_exemption_requires_the_bearer_to_authenticate() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_csrf").await;
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&server).await;
    new_user(&admin, &server, "ivy@acme.test", "viewer").await;
    let cookie = sign_in(&server, "ivy@acme.test", PASSWORD).await;
    let (pat, _) = mint(&with_cookie(&cookie), &server, rw("ci")).await;
    let tokens = server.url("/api/tokens");
    let post = |cookie: Option<&str>, bearer: Option<&str>, csrf: bool| {
        let mut req = reqwest::Client::new()
            .post(&tokens)
            .json(&json!({ "name": "x", "scope": "read_only" }));
        if let Some(c) = cookie {
            req = req.header("Cookie", c);
        }
        if let Some(b) = bearer {
            req = req.header("Authorization", format!("Bearer {b}"));
        }
        if csrf {
            req = req.header("X-Checkgate-Request", "true");
        }
        async move { req.send().await.unwrap().status().as_u16() }
    };
    // v0.2.1 accepted this one: the junk bearer skipped the CSRF check and
    // the cookie authenticated the request.
    assert_eq!(post(Some(&cookie), Some("junk"), false).await, 403);
    assert_eq!(
        post(Some(&cookie), Some(&pat), false).await,
        403,
        "the session authenticates"
    );
    assert_eq!(post(Some(&cookie), None, false).await, 403);
    assert_eq!(
        post(None, Some(&pat), false).await,
        200,
        "a token needs no CSRF header"
    );
    assert_eq!(post(Some(&cookie), None, true).await, 200);
    // Sign-in and logout act on the cookie: a bearer never exempts them.
    let logout = reqwest::Client::new()
        .post(server.url("/api/auth/logout"))
        .header("Cookie", &cookie)
        .header("Authorization", format!("Bearer {pat}"))
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), 403);
    assert_eq!(me(&server, &cookie).await, 200, "the session was not ended");
    // Reads need no header.
    assert_eq!(
        reqwest::Client::new()
            .get(server.url("/api/tokens"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

/// Every M1a action is audited with its outcome, and no audit row (or log
/// line) holds a password, a token or a session cookie.
#[tokio::test]
async fn audit_events_cover_m1a_and_hold_no_secrets() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_audit").await;
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&server).await;
    let db = db(&url).await;
    let jo = new_user(&admin, &server, "jo@acme.test", "viewer").await;
    let bad = reqwest::Client::new();
    code(
        &bad,
        "POST",
        &server.url("/api/auth/login"),
        Some(json!({ "email": "jo@acme.test", "password": "wrong-guess-1" })),
    )
    .await;
    code(
        &bad,
        "POST",
        &server.url("/api/auth/login"),
        Some(json!({ "email": "nobody@acme.test", "password": "wrong-guess-2" })),
    )
    .await;
    let cookie = sign_in(&server, "jo@acme.test", PASSWORD).await;
    let (pat, pat_id) = mint(&with_cookie(&cookie), &server, rw("ci")).await;
    let (child, _) = mint(
        &bearer_client(&pat),
        &server,
        json!({ "name": "c", "scope": "read_only" }),
    )
    .await;
    request(
        &with_cookie(&cookie),
        "DELETE",
        &server.url(&format!("/api/tokens/{pat_id}")),
        None,
        204,
    )
    .await;
    let resp = with_cookie(&cookie)
        .post(server.url("/api/account/password"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "current_password": PASSWORD, "new_password": "rotated-pass-2" }))
        .send()
        .await
        .unwrap();
    let rotated = session_cookie(&resp).unwrap();
    request(
        &admin,
        "DELETE",
        &server.url(&format!("/api/users/{jo}/sessions")),
        None,
        200,
    )
    .await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/users/{jo}/disable")),
        None,
        200,
    )
    .await;
    code(
        &bad,
        "POST",
        &server.url("/api/auth/login"),
        Some(json!({ "email": "jo@acme.test", "password": "rotated-pass-2" })),
    )
    .await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/users/{jo}/enable")),
        None,
        200,
    )
    .await;
    let again = sign_in(&server, "jo@acme.test", "rotated-pass-2").await;
    code(
        &with_cookie(&again),
        "POST",
        &server.url("/api/auth/logout"),
        None,
    )
    .await;
    request(
        &admin,
        "DELETE",
        &server.url(&format!("/api/users/{jo}")),
        None,
        204,
    )
    .await;

    let actions = audit_actions(&db).await;
    for (action, outcome) in [
        ("auth.setup", "success"),
        ("admin.user.create", "success"),
        ("auth.login", "failure"),
        ("auth.login", "success"),
        ("auth.login", "denied"),
        ("token.create", "success"),
        ("token.revoke", "success"),
        ("auth.password.change", "success"),
        ("admin.user.sessions.revoke", "success"),
        ("admin.user.disable", "success"),
        ("admin.user.enable", "success"),
        ("auth.logout", "success"),
        ("admin.user.delete", "success"),
    ] {
        assert!(
            actions.contains(&(action.to_string(), outcome.to_string())),
            "missing {action} {outcome}: {actions:?}"
        );
    }
    let revoke: Value =
        sqlx::query_scalar("SELECT details FROM audit_events WHERE action = 'token.revoke'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(revoke["descendants_revoked"], 1);
    let child_parent: Value = sqlx::query_scalar(
        "SELECT details FROM audit_events WHERE action = 'token.create' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(child_parent["parent_token_id"], json!(pat_id));
    // The attribution survives the account's deletion.
    let by_jo: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE actor_id = $1")
        .bind(jo)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(by_jo >= 5);

    let dump: Vec<String> = sqlx::query_scalar("SELECT row_to_json(a)::text FROM audit_events a")
        .fetch_all(&db)
        .await
        .unwrap();
    let dump = dump.join("\n");
    let log = server.log();
    let value = |c: &str| c.split_once('=').unwrap().1.to_string();
    // A typed sign-in address is never stored (people type passwords into
    // it): failed attempts name the account by id, or "unknown".
    assert!(!dump.contains("nobody@acme.test"));
    let unknown: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action = 'auth.login' \
           AND details->>'account' = 'unknown' AND target_id IS NULL",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(unknown, 1);
    for secret in [
        PASSWORD.to_string(),
        "rotated-pass-2".into(),
        "wrong-guess-1".into(),
        pat.clone(),
        child.clone(),
        value(&cookie),
        value(&rotated),
        value(&again),
    ] {
        assert!(!dump.contains(&secret), "audit holds a secret");
        assert!(!log.contains(&secret), "log holds a secret");
    }
    // Token hashes never leave the token table either.
    let pat_hash: Option<String> =
        sqlx::query_scalar("SELECT token_hash FROM personal_access_tokens LIMIT 1")
            .fetch_optional(&db)
            .await
            .unwrap();
    if let Some(h) = pat_hash {
        assert!(!dump.contains(&h));
    }
}

/// S-10: a short `SESSION_SECRET` stops the server with a message, not a panic.
#[tokio::test]
async fn short_session_secret_is_a_clear_startup_error() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_secret").await;
    let log = expect_startup_failure(
        &url,
        &env.redis_url,
        &[("SESSION_SECRET", Some("too-short"))],
    )
    .await;
    assert!(log.contains("SESSION_SECRET is too short"), "{log}");
    assert!(!log.contains("panicked"), "{log}");
    let log = expect_startup_failure(
        &url,
        &env.redis_url,
        &[("SESSION_IDLE_TIMEOUT_MINUTES", Some("1"))],
    )
    .await;
    assert!(log.contains("SESSION_IDLE_TIMEOUT_MINUTES"), "{log}");
}

/// Review finding M-1: the password is checked before the session is
/// created (Argon2 can wait in a queue). A password change or a disable that
/// commits in between must win: the sign-in gets no session.
#[tokio::test]
async fn sign_in_racing_a_password_change_or_disable_gets_no_session() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m1a_login_race").await;
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&server).await;
    let db = db(&url).await;
    let kai = new_user(&admin, &server, "kai@acme.test", "viewer").await;
    let kai_hash: String = sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
        .bind(kai)
        .fetch_one(&db)
        .await
        .unwrap();
    let other_hash: String = sqlx::query_scalar("SELECT password_hash FROM users WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .fetch_one(&db)
        .await
        .unwrap();

    for (change, expected) in [
        // A password change in flight (as `POST /api/account/password` does it).
        (
            "UPDATE users SET password_hash = $2, sessions_valid_after = NOW() WHERE id = $1",
            401,
        ),
        // A disable in flight.
        (
            "UPDATE users SET disabled_at = NOW(), sessions_valid_after = NOW() WHERE id = $1 AND $2 <> ''",
            403,
        ),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::query(change)
            .bind(kai)
            .bind(&other_hash)
            .execute(&mut *tx)
            .await
            .unwrap();
        // The sign-in reads the committed (old) state, verifies the old
        // password, then waits on the account row held by `tx`.
        let login = {
            let url = server.url("/api/auth/login");
            tokio::spawn(async move {
                let resp = reqwest::Client::new()
                    .post(url)
                    .header("X-Checkgate-Request", "true")
                    .json(&json!({ "email": "kai@acme.test", "password": PASSWORD }))
                    .send()
                    .await
                    .unwrap();
                (resp.status().as_u16(), session_cookie(&resp))
            })
        };
        tokio::time::sleep(Duration::from_millis(1500)).await;
        tx.commit().await.unwrap();
        let (status, cookie) = login.await.unwrap();
        assert_eq!(status, expected, "{change}");
        assert!(
            cookie.is_none(),
            "no session for a sign-in that lost the race"
        );
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM user_sessions WHERE user_id = $1 AND revoked_at IS NULL",
        )
        .bind(kai)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(live, 0);
        // Reset for the next case: Kai's own password, enabled.
        sqlx::query("UPDATE users SET disabled_at = NULL, password_hash = $2 WHERE id = $1")
            .bind(kai)
            .bind(&kai_hash)
            .execute(&db)
            .await
            .unwrap();
    }
}
