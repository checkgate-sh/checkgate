#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Service accounts and their credentials (v0.3.0 M5), against a real
//! server.
//!
//! - A service account is not a person: its token never reaches people-only
//!   routes (own tokens, My account), administration, approvals or reviews,
//!   whatever its role; its permissions are capped (no approving, no
//!   members, SDK keys, environments or project management).
//! - Project isolation, protected environments and approval requirements
//!   hold for it like for anyone.
//! - Token rules: mandatory expiry, bounded count, scopes, created only from
//!   an administrator's recent dashboard session (no token mints one).
//! - Rotation (immediate or with a grace period, never twice, safe under
//!   concurrency), revocation, revoke-all, disabling (revokes every token;
//!   reactivating restores none), deleting; all on every instance at once.
//! - Token confusion: a `cgs_` value is never an SDK key or a personal
//!   access token, and a service account id is never a person's.
//! - Throttled last-used updates; audit events for every change and the
//!   `service` actor type for the account's own writes.
//! - Rollback to the real v0.2.1 binary refuses service tokens, and a
//!   re-upgrade restores neither tokens nor roles.

mod common;

use common::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

struct Fx {
    server: Server,
    db: sqlx::PgPool,
    db_url: String,
    redis_url: String,
    admin: reqwest::Client,
    project: String,
    production: String,
    staging: String,
    other_project: String,
    other_env: String,
}

impl Fx {
    fn url(&self, path: &str) -> String {
        self.server.url(path)
    }

    async fn account(&self, name: &str) -> i64 {
        request(
            &self.admin,
            "POST",
            &self.url("/api/service-accounts"),
            Some(json!({ "name": name, "description": "CI deploys" })),
            201,
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }

    async fn grant(&self, id: i64, project: &str, role: Value) -> Value {
        request(
            &self.admin,
            "PUT",
            &self.url(&format!("/api/service-accounts/{id}/projects/{project}")),
            Some(role),
            200,
        )
        .await
    }

    async fn token(&self, id: i64, scope: &str) -> (i64, String, reqwest::Client) {
        let body = request(
            &self.admin,
            "POST",
            &self.url(&format!("/api/service-accounts/{id}/tokens")),
            Some(json!({ "name": format!("{scope}-ci"), "scope": scope, "expires_in_days": 30 })),
            201,
        )
        .await;
        let token = body["token"].as_str().unwrap().to_string();
        (
            body["id"].as_i64().unwrap(),
            token.clone(),
            bearer_client(&token),
        )
    }

    fn flags(&self, env: &str) -> String {
        self.url(&format!("/api/environments/{env}/flags"))
    }

    async fn flag(&self, env: &str, key: &str) {
        request(&self.admin, "POST", &self.flags(env), Some(flag(key)), 200).await;
    }
}

fn flag(key: &str) -> Value {
    json!({ "key": key, "is_enabled": false, "rollout_percentage": 0, "rules": [] })
}

async fn send(
    client: &reqwest::Client,
    method: &str,
    url: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut req = client
        .request(method.parse().unwrap(), url)
        .header("X-Checkgate-Request", "true");
    if let Some(body) = body {
        req = req.json(&body);
    }
    let r = req.send().await.unwrap();
    let s = r.status().as_u16();
    (s, r.json().await.unwrap_or(Value::Null))
}

async fn status(client: &reqwest::Client, method: &str, url: &str, body: Option<Value>) -> u16 {
    send(client, method, url, body).await.0
}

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

async fn env_of(admin: &reqwest::Client, server: &Server, project: &str, slug: &str) -> String {
    request(
        admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/environments")),
        Some(json!({ "name": slug, "slug": slug })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn fixture(name: &str) -> Option<Fx> {
    let env = test_env()?;
    let db_url = env.fresh_database(name).await;
    let server = Server::spawn(&db_url, &env.redis_url, &[]).await;
    let (admin, _, production) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let staging = env_of(&admin, &server, &project, "sa-staging").await;
    let other_project = request(
        &admin,
        "POST",
        &server.url("/api/projects"),
        Some(json!({ "name": "Other" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let other_env = env_of(&admin, &server, &other_project, "sa-other").await;
    let db = sqlx::PgPool::connect(&db_url).await.unwrap();
    Some(Fx {
        server,
        db,
        db_url,
        redis_url: env.redis_url,
        admin,
        project,
        production,
        staging,
        other_project,
        other_env,
    })
}

async fn audit_rows(db: &sqlx::PgPool) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as("SELECT action, actor_type, auth_method FROM audit_events ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap()
}

// ── Tests ───────────────────────────────────────────────────────────────────

/// What a service account can and cannot do with an Editor role, and with
/// the most powerful role there is (Project admin).
#[tokio::test]
async fn a_service_account_is_capped_and_never_acts_as_a_person() {
    let Some(fx) = fixture("cg_m5_sa_caps").await else {
        return;
    };
    fx.flag(&fx.staging, "checkout").await;
    fx.flag(&fx.other_env, "elsewhere").await;
    let id = fx.account("deployer").await;
    // The id is never a person's (one sequence for both).
    let clash: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
        .bind(id)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert!(!clash);
    let grant = fx.grant(id, &fx.project, json!({ "role": "admin" })).await;
    for withheld in [
        "change.approve",
        "project.members.manage",
        "sdk_key.manage",
        "environment.manage",
        "project.manage",
    ] {
        assert!(
            grant["withheld"]
                .as_array()
                .unwrap()
                .contains(&json!(withheld)),
            "{withheld}: {grant}"
        );
        assert!(
            !grant["permissions"]
                .as_array()
                .unwrap()
                .contains(&json!(withheld)),
            "{grant}"
        );
    }
    let (_, _, sa) = fx.token(id, "read_write").await;

    // Reads and writes its project.
    let (s, flags) = send(&sa, "GET", &fx.flags(&fx.staging), None).await;
    assert_eq!(s, 200, "{flags}");
    assert_eq!(
        status(
            &sa,
            "PATCH",
            &fx.url(&format!("/api/environments/{}/flags/checkout", fx.staging)),
            Some(json!({ "description": "by automation" }))
        )
        .await,
        200
    );
    assert_eq!(
        status(&sa, "POST", &fx.flags(&fx.staging), Some(flag("new-one"))).await,
        200
    );
    // Project isolation.
    let projects = request(&sa, "GET", &fx.url("/api/projects"), None, 200).await;
    assert_eq!(projects.as_array().unwrap().len(), 1, "{projects}");
    assert_eq!(projects[0]["id"], json!(fx.project));
    // The project list reports its capped permissions (review L3).
    let listed = projects[0].to_string();
    assert!(listed.contains("flag.write"), "{listed}");
    for withheld in ["change.approve", "sdk_key.manage", "project.members.manage"] {
        assert!(!listed.contains(withheld), "{withheld}: {listed}");
    }
    // "Who has access" lists it, marked as a service account, capped
    // (review I1).
    let access = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/projects/{}/access", fx.project)),
        None,
        200,
    )
    .await;
    let entry = access
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["user_id"] == json!(id))
        .unwrap_or_else(|| panic!("service account missing: {access}"))
        .clone();
    assert_eq!(entry["service"], true, "{entry}");
    assert_eq!(entry["name"], "deployer");
    assert!(
        !entry["permissions"].to_string().contains("change.approve"),
        "{entry}"
    );
    assert_eq!(
        status(&sa, "GET", &fx.flags(&fx.other_env), None).await,
        403
    );
    assert_eq!(
        status(&sa, "POST", &fx.flags(&fx.other_env), Some(flag("x"))).await,
        403
    );

    // Never: credentials, members, environments, the project, people-only
    // routes, administration.
    let p = &fx.project;
    for (method, path, body) in [
        (
            "POST",
            format!("/api/projects/{p}/keys"),
            Some(json!({ "name": "k", "environment_id": fx.staging })),
        ),
        (
            "POST",
            format!("/api/projects/{p}/members"),
            Some(json!({ "user_id": 1, "role": "viewer" })),
        ),
        (
            "POST",
            format!("/api/projects/{p}/environments"),
            Some(json!({ "name": "X", "slug": "sa-x" })),
        ),
        (
            "POST",
            format!(
                "/api/projects/{p}/environments/{}/require-approval",
                fx.staging
            ),
            Some(json!({ "require_approval": false })),
        ),
        (
            "POST",
            format!("/api/projects/{p}/environments/{}/protected", fx.staging),
            Some(json!({ "protected": false })),
        ),
        ("DELETE", format!("/api/projects/{p}"), None),
        (
            "POST",
            "/api/tokens".into(),
            Some(json!({ "name": "t", "scope": "read_only", "expires_in_days": 1 })),
        ),
        ("GET", "/api/account/sessions".into(), None),
        ("GET", "/api/users".into(), None),
        ("GET", "/api/service-accounts".into(), None),
        (
            "POST",
            "/api/service-accounts".into(),
            Some(json!({ "name": "child" })),
        ),
        (
            "POST",
            format!("/api/service-accounts/{id}/tokens"),
            Some(json!({ "name": "t", "scope": "read_write", "expires_in_days": 1 })),
        ),
        (
            "PUT",
            format!("/api/service-accounts/{id}/projects/{}", fx.other_project),
            Some(json!({ "role": "admin" })),
        ),
        ("POST", "/api/groups".into(), Some(json!({ "name": "g" }))),
        (
            "POST",
            format!("/api/environments/{}/webhooks", fx.staging),
            Some(json!({ "url": "https://example.com/h", "events": ["flag.updated"] })),
        ),
    ] {
        let (s, body) = send(&sa, method, &fx.url(&path), body).await;
        assert_eq!(s, 403, "{method} {path}: {body}");
    }
    // Its own token list holds the token it called with only (the MCP
    // server reads its scope there).
    let own = request(&sa, "GET", &fx.url("/api/tokens"), None, 200).await;
    assert_eq!(own.as_array().unwrap().len(), 1, "{own}");
    assert_eq!(own[0]["scope"], "read_write");
    // The workspace-admin read the dashboard uses: refused, nothing leaks.
    assert_eq!(
        status(
            &sa,
            "GET",
            &fx.url(&format!("/api/service-accounts/{id}")),
            None
        )
        .await,
        403
    );

    // Its own writes are attributed to it (never to a person): the flag
    // audit log names its id and reserved display address.
    let (actor_id, actor): (Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT actor_user_id, actor_email FROM flag_audit_log \
          WHERE flag_key = 'new-one' AND action = 'CREATE'",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(actor_id, Some(id));
    assert_eq!(
        actor.as_deref(),
        Some(format!("svc-{id}@service.checkgate.invalid").as_str())
    );
}

/// Approval requirements and protected environments apply to automation:
/// its change to an approval environment is a request a person decides, it
/// can never approve or reject, and a role without the protected-write
/// permission cannot write a protected environment.
#[tokio::test]
async fn approvals_and_protected_environments_hold_for_service_accounts() {
    let Some(fx) = fixture("cg_m5_sa_approval").await else {
        return;
    };
    let p = &fx.project;
    fx.flag(&fx.staging, "gated").await;
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/projects/{p}/environments/{}/require-approval",
            fx.staging
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    let id = fx.account("pipeline").await;
    fx.grant(id, p, json!({ "role": "editor" })).await;
    let (_, _, sa) = fx.token(id, "read_write").await;
    let (s, cr) = send(
        &sa,
        "PATCH",
        &fx.url(&format!("/api/environments/{}/flags/gated", fx.staging)),
        Some(json!({ "description": "please" })),
    )
    .await;
    assert_eq!(s, 202, "{cr}");
    let cr = cr["id"].as_i64().unwrap();
    // A second service account, in the same project, still cannot review.
    let other = fx.account("reviewer-bot").await;
    fx.grant(other, p, json!({ "role": "admin" })).await;
    let (_, _, bot) = fx.token(other, "read_write").await;
    for client in [&sa, &bot] {
        for action in ["approve", "reject"] {
            let url = fx.url(&format!(
                "/api/environments/{}/change-requests/{cr}/{action}",
                fx.staging
            ));
            assert_eq!(
                status(client, "POST", &url, Some(json!({ "comment": "no" }))).await,
                403,
                "{action}"
            );
        }
    }
    // A person approves it.
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/environments/{}/change-requests/{cr}/approve",
            fx.staging
        )),
        None,
        200,
    )
    .await;

    // Protected environment: a custom role with flag.write only is refused
    // there and allowed elsewhere.
    fx.flag(&fx.production, "prod-flag").await;
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/projects/{p}/environments/{}/protected",
            fx.production
        )),
        Some(json!({ "protected": true })),
        200,
    )
    .await;
    let writer = request(
        &fx.admin,
        "POST",
        &fx.url("/api/roles"),
        Some(json!({ "name": "Writer", "permissions": ["project.read", "flag.write"] })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let w = fx.account("writer-bot").await;
    fx.grant(w, p, json!({ "role_id": writer })).await;
    let (_, _, wc) = fx.token(w, "read_write").await;
    assert_eq!(
        status(
            &wc,
            "PATCH",
            &fx.url(&format!(
                "/api/environments/{}/flags/prod-flag",
                fx.production
            )),
            Some(json!({ "description": "x" }))
        )
        .await,
        403
    );
    // The role in use cannot be deleted (it counts service-account grants).
    let roles = request(&fx.admin, "GET", &fx.url("/api/roles"), None, 200).await;
    let mine = roles
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == json!(writer))
        .unwrap()
        .clone();
    assert_eq!(mine["assignments"], 1, "{mine}");
    assert_eq!(
        status(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/roles/{writer}")),
            None
        )
        .await,
        409
    );
    let listed = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/roles/{writer}/assignments")),
        None,
        200,
    )
    .await;
    assert_eq!(listed[0]["service_account_id"], json!(w), "{listed}");

    // Scopes apply: a propose token only proposes, a read_only token reads.
    let (_, _, ro) = fx.token(id, "read_only").await;
    assert_eq!(status(&ro, "GET", &fx.flags(&fx.staging), None).await, 200);
    assert_eq!(
        status(
            &ro,
            "PATCH",
            &fx.url(&format!("/api/environments/{}/flags/gated", fx.staging)),
            Some(json!({ "description": "x" }))
        )
        .await,
        403
    );
}

/// Credential rules: mandatory expiry, limits, scopes, and only an
/// administrator's recent dashboard session creates or rotates a token.
#[tokio::test]
async fn token_creation_rules() {
    let Some(fx) = fixture("cg_m5_sa_tokens").await else {
        return;
    };
    let id = fx.account("ci").await;
    let tokens = fx.url(&format!("/api/service-accounts/{id}/tokens"));
    for (body, code) in [
        (
            json!({ "name": "t", "scope": "read_write" }),
            "expiry_required",
        ),
        (
            json!({ "name": "t", "scope": "read_write", "expires_in_days": 366 }),
            "invalid_expiry",
        ),
        (
            json!({ "name": "t", "scope": "read_write", "expires_in_days": 0 }),
            "invalid_expiry",
        ),
        (
            json!({ "name": "t", "scope": "admin", "expires_in_days": 1 }),
            "invalid_scope",
        ),
        (
            json!({ "name": "", "scope": "read_only", "expires_in_days": 1 }),
            "invalid_name",
        ),
    ] {
        let (s, out) = send(&fx.admin, "POST", &tokens, Some(body)).await;
        assert_eq!((s, out["code"].as_str()), (422, Some(code)), "{out}");
    }
    // The value is shown once, starts with cgs_, and only its hash is kept.
    let (_, value, sa) = fx.token(id, "read_only").await;
    assert!(value.starts_with("cgs_") && value.len() == 68, "{value}");
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM service_account_tokens \
         WHERE token_hash = sha256(convert_to($1, 'UTF8')) AND prefix = left($1, 12) || '…'",
    )
    .bind(&value)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(stored, 1);
    let detail = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/service-accounts/{id}")),
        None,
        200,
    )
    .await;
    assert!(!detail.to_string().contains(&value[12..]), "{detail}");
    // Last used: written on first use, not on every request.
    assert_eq!(
        status(&sa, "GET", &fx.url("/api/projects"), None).await,
        200
    );
    let first: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "SELECT last_used_at FROM service_account_tokens WHERE service_account_id = $1",
    )
    .bind(id)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert!(first.is_some());
    for _ in 0..3 {
        status(&sa, "GET", &fx.url("/api/projects"), None).await;
    }
    let again: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "SELECT last_used_at FROM service_account_tokens WHERE service_account_id = $1",
    )
    .bind(id)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(first, again);

    // At most 10 live tokens.
    for i in 1..10 {
        request(
            &fx.admin,
            "POST",
            &tokens,
            Some(json!({ "name": format!("t{i}"), "scope": "read_only", "expires_in_days": 1 })),
            201,
        )
        .await;
    }
    let (s, out) = send(
        &fx.admin,
        "POST",
        &tokens,
        Some(json!({ "name": "t11", "scope": "read_only", "expires_in_days": 1 })),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("token_limit")),
        "{out}"
    );
    // Rotation cannot exceed the limit either: with a grace period both
    // tokens would live (review L1); without one, it replaces.
    let some: i64 = sqlx::query_scalar(
        "SELECT max(id) FROM service_account_tokens WHERE service_account_id = $1",
    )
    .bind(id)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    let rotate = fx.url(&format!("/api/service-accounts/{id}/tokens/{some}/rotate"));
    let (s, out) = send(
        &fx.admin,
        "POST",
        &rotate,
        Some(json!({ "grace_minutes": 60 })),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("token_limit")),
        "{out}"
    );
    let (s, out) = send(&fx.admin, "POST", &rotate, Some(json!({}))).await;
    assert_eq!(s, 201, "{out}");

    // No token mints one: an administrator's own PAT is refused, and so is an
    // administrator session without a recent sign-in.
    let pat = request(
        &fx.admin,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "admin-pat", "scope": "read_write" })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let admin_pat = bearer_client(&pat);
    let other = fx.account("other").await;
    let other_tokens = fx.url(&format!("/api/service-accounts/{other}/tokens"));
    let body = json!({ "name": "t", "scope": "read_write", "expires_in_days": 1 });
    let (s, out) = send(&admin_pat, "POST", &other_tokens, Some(body.clone())).await;
    assert_eq!(
        (s, out["code"].as_str()),
        (403, Some("session_required")),
        "{out}"
    );
    let (s, out) = send(
        &admin_pat,
        "PUT",
        &fx.url(&format!(
            "/api/service-accounts/{other}/projects/{}",
            fx.project
        )),
        Some(json!({ "role": "editor" })),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (403, Some("session_required")),
        "{out}"
    );
    sqlx::query(
        "UPDATE user_sessions SET created_at = NOW() - interval '1 hour', reauthenticated_at = NULL",
    )
    .execute(&fx.db)
    .await
    .unwrap();
    let (s, out) = send(&fx.admin, "POST", &other_tokens, Some(body)).await;
    assert_eq!(
        (s, out["code"].as_str()),
        (403, Some("reauthentication_required")),
        "{out}"
    );
    // Revoking needs no recent sign-in, and a token can do it.
    assert_eq!(
        status(
            &admin_pat,
            "DELETE",
            &fx.url(&format!("/api/service-accounts/{id}/tokens")),
            None
        )
        .await,
        204
    );
    assert_eq!(
        status(&sa, "GET", &fx.url("/api/projects"), None).await,
        401
    );
    // Names are unique (case-insensitive).
    let (s, out) = send(
        &fx.admin,
        "POST",
        &fx.url("/api/service-accounts"),
        Some(json!({ "name": "CI" })),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("name_taken")),
        "{out}"
    );
}

/// Rotation, revocation, disabling, enabling and deleting.
#[tokio::test]
async fn rotation_revocation_and_disabling() {
    let Some(fx) = fixture("cg_m5_sa_lifecycle").await else {
        return;
    };
    let id = fx.account("rotator").await;
    fx.grant(id, &fx.project, json!({ "role": "viewer" })).await;
    let projects = fx.url("/api/projects");
    let (t1, _, c1) = fx.token(id, "read_only").await;
    assert_eq!(status(&c1, "GET", &projects, None).await, 200);

    // Rotation without grace: the old token ends now.
    let rotate = |t: i64| fx.url(&format!("/api/service-accounts/{id}/tokens/{t}/rotate"));
    let r = request(&fx.admin, "POST", &rotate(t1), Some(json!({})), 201).await;
    assert_eq!(r["rotated_from"], json!(t1));
    let t2 = r["id"].as_i64().unwrap();
    let c2 = bearer_client(r["token"].as_str().unwrap());
    assert_eq!(status(&c1, "GET", &projects, None).await, 401);
    assert_eq!(status(&c2, "GET", &projects, None).await, 200);

    // With a grace period both work, until the old one's end; a token is
    // rotated once only.
    let r = request(
        &fx.admin,
        "POST",
        &rotate(t2),
        Some(json!({ "grace_minutes": 30, "expires_in_days": 7 })),
        201,
    )
    .await;
    let t3 = r["id"].as_i64().unwrap();
    let c3 = bearer_client(r["token"].as_str().unwrap());
    assert_eq!(status(&c2, "GET", &projects, None).await, 200);
    assert_eq!(status(&c3, "GET", &projects, None).await, 200);
    let (s, out) = send(&fx.admin, "POST", &rotate(t2), Some(json!({}))).await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("token_not_rotatable")),
        "{out}"
    );
    let (s, out) = send(
        &fx.admin,
        "POST",
        &rotate(t3),
        Some(json!({ "grace_minutes": 1441 })),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (422, Some("invalid_grace")),
        "{out}"
    );

    // Concurrent rotations of one token: exactly one wins.
    let attempts = (0..4).map(|_| {
        let admin = fx.admin.clone();
        let url = rotate(t3);
        async move { send(&admin, "POST", &url, Some(json!({}))).await.0 }
    });
    let mut outcomes = futures_util::future::join_all(attempts).await;
    outcomes.sort_unstable();
    assert_eq!(
        outcomes.iter().filter(|s| **s == 201).count(),
        1,
        "{outcomes:?}"
    );
    assert!(
        outcomes.iter().all(|s| [201, 404, 409].contains(s)),
        "{outcomes:?}"
    );
    assert_eq!(status(&c3, "GET", &projects, None).await, 401);

    // Revoking one token: refused at once. Revoking an unknown one: 404.
    let live: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM service_account_tokens WHERE service_account_id = $1 \
         AND replaced_at IS NULL",
    )
    .bind(id)
    .fetch_all(&fx.db)
    .await
    .unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(
        status(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/service-accounts/{id}/tokens/{}", live[0])),
            None
        )
        .await,
        204
    );
    assert_eq!(
        status(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/service-accounts/{id}/tokens/{}", live[0])),
            None
        )
        .await,
        404
    );

    // Disabling revokes every token (the grace-period one too); enabling
    // brings none back; the role stays.
    let (_, _, c4) = fx.token(id, "read_only").await;
    assert_eq!(status(&c2, "GET", &projects, None).await, 200);
    let out = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{id}/disable")),
        None,
        200,
    )
    .await;
    assert_eq!(out["tokens_revoked"], 2, "{out}");
    for c in [&c2, &c4] {
        assert_eq!(status(c, "GET", &projects, None).await, 401);
    }
    let (s, out) = send(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{id}/tokens")),
        Some(json!({ "name": "t", "scope": "read_only", "expires_in_days": 1 })),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("service_account_disabled")),
        "{out}"
    );
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{id}/enable")),
        None,
        200,
    )
    .await;
    for c in [&c2, &c4] {
        assert_eq!(status(c, "GET", &projects, None).await, 401);
    }
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM service_account_tokens WHERE service_account_id = $1",
    )
    .bind(id)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(left, 0);
    let detail = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/service-accounts/{id}")),
        None,
        200,
    )
    .await;
    assert_eq!(detail["status"], "active");
    assert_eq!(detail["grants"].as_array().unwrap().len(), 1, "{detail}");

    // Deleting takes tokens and roles with it.
    let (_, _, c5) = fx.token(id, "read_only").await;
    assert_eq!(
        status(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/service-accounts/{id}")),
            None
        )
        .await,
        204
    );
    assert_eq!(status(&c5, "GET", &projects, None).await, 401);
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM service_account_project_roles WHERE service_account_id = $1",
    )
    .bind(id)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(grants, 0);

    // Every change was audited.
    let actions: Vec<String> = audit_rows(&fx.db).await.into_iter().map(|r| r.0).collect();
    for a in [
        "admin.service_account.create",
        "admin.service_account.grant.set",
        "admin.service_account.token.create",
        "admin.service_account.token.rotate",
        "admin.service_account.token.revoke",
        "admin.service_account.disable",
        "admin.service_account.enable",
        "admin.service_account.delete",
    ] {
        assert!(actions.iter().any(|x| x == a), "{a}: {actions:?}");
    }
}

/// Disabling, revoking and losing a role close the account's open streams on
/// every instance at once (two instances, one database).
#[tokio::test]
async fn streams_close_on_every_instance() {
    let Some(fx) = fixture("cg_m5_sa_streams").await else {
        return;
    };
    let b = Server::spawn(&fx.db_url, &fx.redis_url, &[]).await;
    let id = fx.account("streamer").await;
    fx.grant(id, &fx.project, json!({ "role": "viewer" })).await;
    let (_, token, _) = fx.token(id, "read_only").await;
    let sa = bearer_client(&token);

    // Removing the role.
    let stream = sa.get(b.url("/stream")).send().await.unwrap();
    assert_eq!(stream.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    request(
        &fx.admin,
        "DELETE",
        &fx.url(&format!(
            "/api/service-accounts/{id}/projects/{}",
            fx.project
        )),
        None,
        204,
    )
    .await;
    let ended = ends_within(stream, Duration::from_secs(10)).await;
    assert!(
        ended.is_some_and(|d| d < Duration::from_secs(5)),
        "{ended:?}"
    );

    // Disabling.
    fx.grant(id, &fx.project, json!({ "role": "viewer" })).await;
    let stream = sa.get(b.url("/stream")).send().await.unwrap();
    assert_eq!(stream.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{id}/disable")),
        None,
        200,
    )
    .await;
    let ended = ends_within(stream, Duration::from_secs(10)).await;
    assert!(
        ended.is_some_and(|d| d < Duration::from_secs(5)),
        "{ended:?}"
    );
    assert_eq!(sa.get(b.url("/stream")).send().await.unwrap().status(), 401);
}

/// A service token is never anything else, and nothing else is a service
/// token.
#[tokio::test]
async fn service_tokens_cannot_be_confused_with_other_credentials() {
    let Some(fx) = fixture("cg_m5_sa_confusion").await else {
        return;
    };
    let id = fx.account("confused").await;
    fx.grant(id, &fx.project, json!({ "role": "viewer" })).await;
    let (_, token, sa) = fx.token(id, "read_only").await;
    assert_eq!(
        status(&sa, "GET", &fx.url("/api/projects"), None).await,
        200
    );
    let plain = reqwest::Client::new();
    // Not an SDK key: not in the query, not as a bearer on SDK routes
    // (it is a service token there, with its own permissions).
    let (s, _) = send(
        &plain,
        "GET",
        &fx.url(&format!("/flags/snapshot?sdk_key={token}")),
        None,
    )
    .await;
    assert_eq!(s, 401);
    // Not a personal access token, under either prefix.
    let suffix = token.strip_prefix("cgs_").unwrap();
    for fake in [
        format!("pat_{suffix}"),
        format!("cgs_{}", &suffix[..suffix.len() - 1]),
        "cgs_".to_string(),
        token.to_uppercase(),
    ] {
        assert_eq!(
            status(&bearer_client(&fake), "GET", &fx.url("/api/projects"), None).await,
            401,
            "{fake}"
        );
    }
    // A person's token with a service prefix is not a service token.
    let pat = request(
        &fx.admin,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "p", "scope": "read_only" })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let as_service = format!("cgs_{}", pat.strip_prefix("pat_").unwrap());
    assert_eq!(
        status(
            &bearer_client(&as_service),
            "GET",
            &fx.url("/api/projects"),
            None
        )
        .await,
        401
    );
    // The operator's legacy SDK_KEY never matches a cgs_ value either.
    let server = Server::spawn(&fx.db_url, &fx.redis_url, &[("SDK_KEY", Some(&token))]).await;
    let (s, _) = send(
        &plain,
        "GET",
        &server.url(&format!("/flags/snapshot?sdk_key={token}")),
        None,
    )
    .await;
    assert_eq!(s, 401, "a cgs_ value is never the operator's SDK key");
}

/// Rollback to the real v0.2.1 binary: service tokens are refused there,
/// and a re-upgrade brings back neither tokens nor roles. Without the
/// binary the v0.2.1 step skips (or fails under CHECKGATE_REQUIRE_BASELINE).
#[tokio::test]
async fn rollback_and_reupgrade_restore_no_service_credentials() {
    let Some(fx) = fixture("cg_m5_sa_rollback").await else {
        return;
    };
    let id = fx.account("legacy-ci").await;
    fx.grant(id, &fx.project, json!({ "role": "editor" })).await;
    let (_, token, sa) = fx.token(id, "read_write").await;
    assert_eq!(status(&sa, "GET", &fx.flags(&fx.staging), None).await, 200);
    let Some(old_bin) = baseline_server_bin() else {
        return;
    };
    drop(fx.server);

    let script = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scripts/rollback/v0.3.0-to-v0.2.1.sql"),
    )
    .unwrap();
    let mut conn = fx.db.acquire().await.unwrap();
    sqlx::raw_sql("SET checkgate.session_secret_rotated = 'yes'")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::raw_sql(&script).execute(&mut *conn).await.unwrap();
    drop(conn);
    let parked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM rollback_parked_service_account_grants")
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!(parked, 1);
    let guard: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_trigger WHERE tgname = 'users_admin_grant_guard')",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert!(!guard, "0.2.1 has no approvals: the guard is dropped");

    let old = Server::spawn(
        &fx.db_url,
        &fx.redis_url,
        &[(SERVER_BIN, Some(old_bin.as_str()))],
    )
    .await;
    let c = bearer_client(&token);
    for path in [
        format!("/api/environments/{}/flags", fx.staging),
        "/api/projects".to_string(),
        format!("/flags/snapshot?sdk_key={token}"),
    ] {
        assert_eq!(
            status(&c, "GET", &old.url(&path), None).await,
            401,
            "{path}"
        );
    }
    drop(old);

    // Re-upgrade.
    let new = Server::spawn(&fx.db_url, &fx.redis_url, &[]).await;
    assert_eq!(
        status(
            &sa,
            "GET",
            &new.url(&format!("/api/environments/{}/flags", fx.staging)),
            None
        )
        .await,
        401
    );
    let (tokens, grants): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM service_account_tokens), \
                (SELECT count(*) FROM service_account_project_roles)",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!((tokens, grants), (0, 0));
    let guard: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_trigger WHERE tgname = 'users_admin_grant_guard')",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert!(guard, "the re-upgrade puts the guard back");
    let account: Option<String> =
        sqlx::query_scalar("SELECT name FROM service_accounts WHERE id = $1")
            .bind(id)
            .fetch_optional(&fx.db)
            .await
            .unwrap();
    assert_eq!(account.as_deref(), Some("legacy-ci"));
}
