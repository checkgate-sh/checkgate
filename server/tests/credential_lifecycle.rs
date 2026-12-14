#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Human credential lifecycle and administrator grants (v0.3.0 M5), against
//! a real server.
//!
//! - Two-person administrator grants (M5-3): creating or promoting an
//!   administrator, granting emergency access and reactivating an
//!   administrator need a second, tenured administrator; the single-admin
//!   bootstrap path works only when the operator allows it; the database
//!   refuses every unapproved write; tenure never depends on the audit log.
//! - Administrators revoke another person's personal access tokens for good
//!   (with the tokens they created).
//! - Single sign-on token rules (D-10 reconciled, M5-2): freshness and
//!   inactivity both apply, emergency administrators and service accounts
//!   are exempt from freshness, and a refused token never works again after
//!   a policy change.

mod common;

use common::*;
use serde_json::{Value, json};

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

async fn user(admin: &reqwest::Client, server: &Server, email: &str) -> i64 {
    request(
        admin,
        "POST",
        &server.url("/api/users"),
        Some(json!({ "name": email, "email": email, "role": "viewer",
                     "password": ADMIN_PASSWORD })),
        200,
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

async fn pat(client: &reqwest::Client, server: &Server, scope: &str) -> String {
    request(
        client,
        "POST",
        &server.url("/api/tokens"),
        Some(json!({ "name": format!("{scope}-pat"), "scope": scope })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn role_of(db: &sqlx::PgPool, id: i64) -> (String, bool, bool) {
    sqlx::query_as("SELECT role, emergency_access, disabled_at IS NULL FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn age(db: &sqlx::PgPool, id: i64) {
    sqlx::query("UPDATE users SET privileged_since = NOW() - interval '2 days' WHERE id = $1")
        .bind(id)
        .execute(db)
        .await
        .unwrap();
}

async fn actions(db: &sqlx::PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM audit_events ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn administrator_grants_need_a_second_administrator() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m5_admin_grants").await;
    let a = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&a).await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let admin_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .fetch_one(&db)
        .await
        .unwrap();

    // A single administrator, no operator bootstrap: refused, nothing made.
    let (s, out) = send(
        &admin,
        "POST",
        &a.url("/api/users"),
        Some(
            json!({ "name": "Ann", "email": "ann@acme.test", "role": "admin",
                     "password": ADMIN_PASSWORD }),
        ),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("approver_required")),
        "{out}"
    );
    assert!(
        out["error"]
            .as_str()
            .unwrap()
            .contains("CHECKGATE_ADMIN_BOOTSTRAP")
    );
    let made: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE email = 'ann@acme.test'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(made, 0);
    let ann = user(&admin, &a, "ann@acme.test").await;
    let (s, out) = send(
        &admin,
        "PATCH",
        &a.url(&format!("/api/users/{ann}")),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("approver_required")),
        "{out}"
    );

    // The operator's bootstrap path (another instance, same database): one
    // administrator may add one, from a recent dashboard session, audited.
    let b = Server::spawn(
        &url,
        &env.redis_url,
        &[("CHECKGATE_ADMIN_BOOTSTRAP", Some("allow"))],
    )
    .await;
    let admin_b = login(&b, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let admin_b_pat = bearer_client(&pat(&admin_b, &b, "read_write").await);
    let (s, out) = send(
        &admin_b_pat,
        "PATCH",
        &b.url(&format!("/api/users/{ann}")),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (403, Some("session_required")),
        "{out}"
    );
    let (s, out) = send(
        &admin_b,
        "PATCH",
        &b.url(&format!("/api/users/{ann}")),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(s, 200, "{out}");
    assert_eq!(out["bootstrap"], true);
    assert_eq!(role_of(&db, ann).await.0, "admin");
    assert!(
        actions(&db)
            .await
            .iter()
            .any(|x| x == "admin.admin_grant.bootstrap")
    );

    // Two administrators now: the bootstrap path is over. Emergency access
    // for the other administrator has nobody to approve it (not the
    // requester, not the account): refused, never applied (review M1).
    let (s, out) = send(
        &admin_b,
        "PUT",
        &b.url(&format!("/api/users/{ann}/emergency-access")),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("approver_required")),
        "{out}"
    );
    assert!(!role_of(&db, ann).await.1);

    // Two administrators now: even the bootstrap instance files a request.
    let (s, out) = send(
        &admin_b,
        "POST",
        &b.url("/api/users"),
        Some(
            json!({ "name": "Cy", "email": "cy@acme.test", "role": "admin",
                     "password": ADMIN_PASSWORD }),
        ),
    )
    .await;
    assert_eq!(s, 202, "{out}");
    assert_eq!(out["role"], "viewer", "created as a member until approved");
    let cy = out["id"].as_i64().unwrap();
    let request_id = out["admin_grant_request"]["id"].as_i64().unwrap();
    assert_eq!(role_of(&db, cy).await.0, "viewer");
    let approve = a.url(&format!("/api/admin-grant-requests/{request_id}/approve"));
    let ann_client = login(&a, "ann@acme.test", ADMIN_PASSWORD).await;
    let cy_client = login(&a, "cy@acme.test", ADMIN_PASSWORD).await;
    // Not the requester, not the account itself, not a new administrator.
    for client in [&admin, &cy_client, &ann_client] {
        let (s, out) = send(client, "POST", &approve, None).await;
        assert_eq!(s, 403, "{out}");
    }
    // Not with a token.
    let ann_pat = bearer_client(&pat(&ann_client, &a, "read_write").await);
    let (s, out) = send(&ann_pat, "POST", &approve, None).await;
    assert_eq!(
        (s, out["code"].as_str()),
        (403, Some("session_required")),
        "{out}"
    );
    // Tenure comes from users.privileged_since, never the audit log: an
    // empty audit log does not make Ann tenured.
    sqlx::query("DELETE FROM audit_events")
        .execute(&db)
        .await
        .unwrap();
    let (s, out) = send(&ann_client, "POST", &approve, None).await;
    assert_eq!(
        (s, out["code"].as_str()),
        (403, Some("independent_approver_required")),
        "{out}"
    );
    age(&db, ann).await;
    let (s, out) = send(&ann_client, "POST", &approve, None).await;
    assert_eq!(s, 204, "{out}");
    assert_eq!(role_of(&db, cy).await.0, "admin");
    let (s, out) = send(&ann_client, "POST", &approve, None).await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("already_decided")),
        "{out}"
    );

    // Reactivating a disabled administrator: a request too.
    request(
        &admin,
        "POST",
        &a.url(&format!("/api/users/{cy}/disable")),
        None,
        200,
    )
    .await;
    let (s, out) = send(
        &admin,
        "POST",
        &a.url(&format!("/api/users/{cy}/enable")),
        None,
    )
    .await;
    assert_eq!(s, 202, "{out}");
    assert!(!role_of(&db, cy).await.2, "still disabled");
    let reactivate = out["admin_grant_request"]["id"].as_i64().unwrap();
    request(
        &ann_client,
        "POST",
        &a.url(&format!("/api/admin-grant-requests/{reactivate}/approve")),
        None,
        204,
    )
    .await;
    assert!(role_of(&db, cy).await.2, "reactivated");

    // Emergency access: a request; Ann asks, the setup admin (aged) approves.
    let (s, out) = send(
        &ann_client,
        "PUT",
        &a.url(&format!("/api/users/{cy}/emergency-access")),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(s, 202, "{out}");
    let emergency = out["admin_grant_request"]["id"].as_i64().unwrap();
    age(&db, admin_id).await;
    request(
        &admin,
        "POST",
        &a.url(&format!("/api/admin-grant-requests/{emergency}/approve")),
        None,
        204,
    )
    .await;
    assert!(role_of(&db, cy).await.1);

    // Rejected and cancelled requests change nothing.
    let dee = user(&admin, &a, "dee@acme.test").await;
    let dee_url = a.url(&format!("/api/users/{dee}"));
    let promote_dee = || send(&admin, "PATCH", &dee_url, Some(json!({ "role": "admin" })));
    let (_, out) = promote_dee().await;
    let first = out["admin_grant_request"]["id"].as_i64().unwrap();
    // Asking again reuses the pending request.
    let (_, out) = promote_dee().await;
    assert_eq!(out["admin_grant_request"]["id"].as_i64(), Some(first));
    request(
        &ann_client,
        "POST",
        &a.url(&format!("/api/admin-grant-requests/{first}/reject")),
        None,
        204,
    )
    .await;
    let (_, out) = promote_dee().await;
    let second = out["admin_grant_request"]["id"].as_i64().unwrap();
    // A request whose requester is no longer an administrator is void
    // (review I3): demote the setup admin for a moment, through SQL.
    sqlx::query("UPDATE users SET role = 'viewer' WHERE id = $1")
        .bind(admin_id)
        .execute(&db)
        .await
        .unwrap();
    let (s, out) = send(
        &ann_client,
        "POST",
        &a.url(&format!("/api/admin-grant-requests/{second}/approve")),
        None,
    )
    .await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("requester_not_admin")),
        "{out}"
    );
    // The refusal closed it (M8 review M1): nothing is left to reject, and
    // it cannot be approved once the requester is an administrator again.
    let outcome: Option<String> =
        sqlx::query_scalar("SELECT outcome FROM admin_grant_requests WHERE id = $1")
            .bind(second)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(outcome.as_deref(), Some("cancelled"));
    grant_admin(&url, admin_id).await;
    let admin = login(&a, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    assert_eq!(role_of(&db, dee).await.0, "viewer");
    let listed = request(
        &admin,
        "GET",
        &a.url("/api/admin-grant-requests"),
        None,
        200,
    )
    .await;
    let statuses: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["user_id"] == json!(dee))
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses.len(), 2, "{listed}");
    assert!(statuses.contains(&"rejected") && statuses.contains(&"cancelled"));
    // Not for members.
    let dee_client = login(&a, "dee@acme.test", ADMIN_PASSWORD).await;
    assert_eq!(
        status(
            &dee_client,
            "GET",
            &a.url("/api/admin-grant-requests"),
            None
        )
        .await,
        403
    );

    // The database refuses every unapproved grant, whatever the code path.
    for sql in [
        format!("UPDATE users SET role = 'admin' WHERE id = {dee}"),
        format!("UPDATE users SET emergency_access = true WHERE id = {ann}"),
        "INSERT INTO users (name, email, role) VALUES ('x', 'x@acme.test', 'admin')".to_string(),
    ] {
        let err = sqlx::query(&sql).execute(&db).await.unwrap_err();
        assert!(
            err.to_string().contains("second administrator"),
            "{sql}: {err}"
        );
    }
    sqlx::query("UPDATE users SET disabled_at = NOW() WHERE id = $1")
        .bind(cy)
        .execute(&db)
        .await
        .unwrap();
    let err = sqlx::query("UPDATE users SET disabled_at = NULL WHERE id = $1")
        .bind(cy)
        .execute(&db)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("second administrator"), "{err}");

    // privileged_since follows the account: cleared on demotion.
    let (s, _) = send(
        &admin,
        "PATCH",
        &a.url(&format!("/api/users/{ann}")),
        Some(json!({ "role": "viewer" })),
    )
    .await;
    assert_eq!(s, 200);
    let since: Option<time::OffsetDateTime> =
        sqlx::query_scalar("SELECT privileged_since FROM users WHERE id = $1")
            .bind(ann)
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(since.is_none());

    let all = actions(&db).await;
    for a in [
        "admin.admin_grant.request",
        "admin.admin_grant.approve",
        "admin.admin_grant.reject",
        "admin.user.role.update",
        "admin.user.enable",
        "admin.user.emergency_access",
    ] {
        assert!(all.iter().any(|x| x == a), "{a}: {all:?}");
    }
}

#[tokio::test]
async fn administrators_revoke_another_persons_tokens_for_good() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m5_admin_pat").await;
    let a = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&a).await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let ben = user(&admin, &a, "ben@acme.test").await;
    let cy = user(&admin, &a, "cy@acme.test").await;
    let ben_client = login(&a, "ben@acme.test", ADMIN_PASSWORD).await;
    let cy_client = login(&a, "cy@acme.test", ADMIN_PASSWORD).await;
    let parent = pat(&ben_client, &a, "read_only").await;
    let child = pat(&bearer_client(&parent), &a, "read_only").await;
    let other = pat(&ben_client, &a, "read_only").await;
    let me = a.url("/api/projects");
    for t in [&parent, &child, &other] {
        assert_eq!(status(&bearer_client(t), "GET", &me, None).await, 200);
    }

    // Inventory: metadata only.
    let list = a.url(&format!("/api/users/{ben}/tokens"));
    let listed = request(&admin, "GET", &list, None, 200).await;
    assert_eq!(listed.as_array().unwrap().len(), 3, "{listed}");
    assert!(!listed.to_string().contains(&parent[12..]));
    // The child names its parent.
    let parent_id = listed
        .as_array()
        .unwrap()
        .iter()
        .find_map(|t| t["parent_token_id"].as_i64())
        .unwrap();
    // Not for members, not for someone else's account.
    assert_eq!(status(&cy_client, "GET", &list, None).await, 403);
    assert_eq!(
        status(
            &cy_client,
            "DELETE",
            &a.url(&format!("/api/users/{ben}/tokens/{parent_id}")),
            None
        )
        .await,
        403
    );
    assert_eq!(
        status(
            &admin,
            "DELETE",
            &a.url(&format!("/api/users/{cy}/tokens/{parent_id}")),
            None
        )
        .await,
        404
    );

    // Revoking the parent revokes what it created.
    request(
        &admin,
        "DELETE",
        &a.url(&format!("/api/users/{ben}/tokens/{parent_id}")),
        None,
        204,
    )
    .await;
    assert_eq!(status(&bearer_client(&parent), "GET", &me, None).await, 401);
    assert_eq!(status(&bearer_client(&child), "GET", &me, None).await, 401);
    assert_eq!(status(&bearer_client(&other), "GET", &me, None).await, 200);
    let details: Value = sqlx::query_scalar(
        "SELECT details FROM audit_events WHERE action = 'admin.user.token.revoke' ORDER BY id LIMIT 1",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(details["descendants_revoked"], 1, "{details}");

    // Revoke all; disabling and reactivating brings nothing back.
    request(
        &admin,
        "DELETE",
        &a.url(&format!("/api/users/{ben}/tokens")),
        None,
        204,
    )
    .await;
    request(
        &admin,
        "POST",
        &a.url(&format!("/api/users/{ben}/disable")),
        None,
        200,
    )
    .await;
    request(
        &admin,
        "POST",
        &a.url(&format!("/api/users/{ben}/enable")),
        None,
        200,
    )
    .await;
    for t in [&parent, &child, &other] {
        assert_eq!(status(&bearer_client(t), "GET", &me, None).await, 401);
    }
    assert_eq!(
        request(&admin, "GET", &list, None, 200)
            .await
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn single_sign_on_token_rules_and_refused_tokens_stay_refused() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m5_d10").await;
    let a = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&a).await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let me = a.url("/api/projects");
    let provider: i64 = sqlx::query_scalar(
        "INSERT INTO identity_providers (slug, display_name, issuer, client_id) \
         VALUES ('ext', 'External', 'https://idp.example/ext', 'cg') RETURNING id",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    let mut tokens = Vec::new();
    for (email, last_sso) in [
        ("never@acme.test", None),
        ("stale@acme.test", Some("40 days")),
        ("fresh@acme.test", Some("1 day")),
        ("idle@acme.test", Some("1 day")),
    ] {
        let id = user(&admin, &a, email).await;
        let client = login(&a, email, ADMIN_PASSWORD).await;
        let token = pat(&client, &a, "read_only").await;
        if let Some(ago) = last_sso {
            sqlx::query(&format!(
                "INSERT INTO user_identities (user_id, provider_id, issuer, subject, last_login_at) \
                 VALUES ($1, $2, 'https://idp.example/ext', $3, NOW() - interval '{ago}')"
            ))
            .bind(id)
            .bind(provider)
            .bind(email)
            .execute(&db)
            .await
            .unwrap();
        }
        tokens.push((email, token));
    }
    // idle@: unused for 40 days.
    sqlx::query(
        "UPDATE personal_access_tokens SET last_used_at = NOW() - interval '40 days', \
                created_at = NOW() - interval '41 days' \
          WHERE user_id = (SELECT id FROM users WHERE email = 'idle@acme.test')",
    )
    .execute(&db)
    .await
    .unwrap();
    // The administrator: emergency access (approved write), no SSO sign-in.
    let admin_token = pat(&admin, &a, "read_only").await;
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT set_config('checkgate.admin_grant', 'approved', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET emergency_access = true WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // A service account: never subject to single sign-on rules.
    let sa = request(
        &admin,
        "POST",
        &a.url("/api/service-accounts"),
        Some(json!({ "name": "ci" })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let sa_token = request(
        &admin,
        "POST",
        &a.url(&format!("/api/service-accounts/{sa}/tokens")),
        Some(json!({ "name": "t", "scope": "read_only", "expires_in_days": 30 })),
        201,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Enforcement has been on for 60 days (written directly: turning it on
    // through the API needs a verified provider). The freshness rule started
    // with it.
    sqlx::query(
        "UPDATE sso_policy SET mode = 'required', enforced_since = NOW() - interval '60 days', \
                fresh_rule_since = NOW() - interval '60 days'",
    )
    .execute(&db)
    .await
    .unwrap();
    let expect = [
        ("never@acme.test", 401), // no SSO sign-in in 30 days (counted from the rule)
        ("stale@acme.test", 401), // last SSO sign-in 40 days ago
        ("fresh@acme.test", 200),
        ("idle@acme.test", 401), // unused for 40 days
    ];
    // Present only never@ and fresh@ now; stale@ and idle@ are not seen
    // before the policy changes.
    for (email, token) in &tokens {
        let want = expect.iter().find(|(e, _)| e == email).unwrap().1;
        if ["never@acme.test", "fresh@acme.test"].contains(email) {
            assert_eq!(
                status(&bearer_client(token), "GET", &me, None).await,
                want,
                "{email}"
            );
        }
    }
    assert_eq!(
        status(&bearer_client(&admin_token), "GET", &me, None).await,
        200
    );
    assert_eq!(
        status(&bearer_client(&sa_token), "GET", &me, None).await,
        200
    );
    // The refused one was ended for good, at once.
    let ended: bool = sqlx::query_scalar(
        "SELECT expires_at <= NOW() FROM personal_access_tokens \
          WHERE user_id = (SELECT id FROM users WHERE email = 'never@acme.test')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(ended);

    // Turning enforcement off ends every token the policy refused, first:
    // none of them works afterwards.
    let out = request(
        &admin,
        "PUT",
        &a.url("/api/sso/policy"),
        Some(json!({ "mode": "optional" })),
        200,
    )
    .await;
    assert_eq!(out["tokens_ended"], 2, "stale@ and idle@: {out}");
    for (email, token) in &tokens {
        let want = expect.iter().find(|(e, _)| e == email).unwrap().1;
        assert_eq!(
            status(&bearer_client(token), "GET", &me, None).await,
            want,
            "{email}"
        );
    }
    // The freshness setting is validated and reported.
    let (s, _) = send(
        &admin,
        "PUT",
        &a.url("/api/sso/policy"),
        Some(json!({ "sso_fresh_days": 91 })),
    )
    .await;
    assert_eq!(s, 422);
    let out = request(
        &admin,
        "PUT",
        &a.url("/api/sso/policy"),
        Some(json!({ "sso_fresh_days": 14 })),
        200,
    )
    .await;
    assert_eq!(out["sso_fresh_days"], 14);
    let policy = request(&admin, "GET", &a.url("/api/sso/policy"), None, 200).await;
    assert_eq!(policy["sso_fresh_days"], 14);
}

/// A stream opened with a personal access token closes once the single
/// sign-on policy refuses that token (periodic recheck), not only when the
/// token is revoked or expires.
#[tokio::test]
async fn streams_close_when_the_policy_refuses_their_token() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m5_d10_stream").await;
    let a = Server::spawn(
        &url,
        &env.redis_url,
        &[("SSE_SESSION_RECHECK_SECS", Some("1"))],
    )
    .await;
    let (admin, _, _) = complete_setup(&a).await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let ben = user(&admin, &a, "ben@acme.test").await;
    let project = request(&admin, "GET", &a.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    request(
        &admin,
        "POST",
        &a.url(&format!("/api/projects/{project}/members")),
        Some(json!({ "user_id": ben, "role": "viewer" })),
        200,
    )
    .await;
    let ben_client = login(&a, "ben@acme.test", ADMIN_PASSWORD).await;
    let token = pat(&ben_client, &a, "read_only").await;
    let mut stream = bearer_client(&token)
        .get(a.url("/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), 200);
    // Ben never signed in through single sign-on; enforcement has been on for
    // 60 days.
    sqlx::query(
        "UPDATE sso_policy SET mode = 'required', enforced_since = NOW() - interval '60 days', \
                fresh_rule_since = NOW() - interval '60 days'",
    )
    .execute(&db)
    .await
    .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let ended = loop {
        match tokio::time::timeout_at(deadline, stream.chunk()).await {
            Err(_) => break false,
            Ok(Ok(Some(_))) => {}
            Ok(Ok(None) | Err(_)) => break true,
        }
    };
    assert!(ended, "the stream outlived a token the policy refuses");
    assert_eq!(
        status(&bearer_client(&token), "GET", &a.url("/api/projects"), None).await,
        401
    );
}

/// Granting emergency access (exempt from the single sign-on freshness rule)
/// never revives a token that rule refused, even one never presented since
/// (review M2).
#[tokio::test]
async fn emergency_access_does_not_revive_refused_tokens() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m5_d10_emergency").await;
    let a = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&a).await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let ann = user(&admin, &a, "ann@acme.test").await;
    grant_admin(&url, ann).await;
    let ann_client = login(&a, "ann@acme.test", ADMIN_PASSWORD).await;
    let token = pat(&ann_client, &a, "read_only").await;
    // The setup admin asks; Ann cannot approve her own: a third, tenured
    // administrator approves.
    let cy = user(&admin, &a, "cy@acme.test").await;
    grant_admin(&url, cy).await;
    let cy_client = login(&a, "cy@acme.test", ADMIN_PASSWORD).await;
    // Enforcement on for 60 days; Ann never signed in through single sign-on.
    sqlx::query(
        "UPDATE sso_policy SET mode = 'required', enforced_since = NOW() - interval '60 days', \
                fresh_rule_since = NOW() - interval '60 days'",
    )
    .execute(&db)
    .await
    .unwrap();
    let (s, out) = send(
        &admin,
        "PUT",
        &a.url(&format!("/api/users/{ann}/emergency-access")),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(s, 202, "{out}");
    let request_id = out["admin_grant_request"]["id"].as_i64().unwrap();
    request(
        &cy_client,
        "POST",
        &a.url(&format!("/api/admin-grant-requests/{request_id}/approve")),
        None,
        204,
    )
    .await;
    assert!(role_of(&db, ann).await.1, "emergency access granted");
    assert_eq!(
        status(&bearer_client(&token), "GET", &a.url("/api/projects"), None).await,
        401,
        "the refused token stays refused"
    );
}

/// v0.3.0 M9: a pending administrator grant does not come back to life
/// across a rollback to 0.2.1 and a re-upgrade. 0.2.1 cannot see or close
/// the request, so it stays pending in the database; after the re-upgrade
/// it is decided against the state as it is then. Here the requester was
/// demoted while 0.2.1 ran: the approval is refused and the request closed
/// for good. The one-time bootstrap marker stays consumed throughout.
#[tokio::test]
async fn a_pending_grant_does_not_revive_after_rollback_and_reupgrade() {
    let Some(env) = test_env() else {
        return;
    };
    let url = env.fresh_database("cg_m9_grant_rollback").await;
    let db = sqlx::PgPool::connect(&url).await.unwrap();

    // 1. 0.3.0: two administrators (bootstrap over), one pending grant.
    let a = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&a).await;
    let admin_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .fetch_one(&db)
        .await
        .unwrap();
    let ann = user(&admin, &a, "ann@acme.test").await;
    grant_admin(&url, ann).await;
    let cy = user(&admin, &a, "cy@acme.test").await;
    let (s, out) = send(
        &admin,
        "PATCH",
        &a.url(&format!("/api/users/{cy}")),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(s, 202, "{out}");
    let request_id = out["admin_grant_request"]["id"].as_i64().unwrap();
    let consumed = || async {
        sqlx::query_scalar::<_, bool>("SELECT consumed_at IS NOT NULL FROM admin_bootstrap")
            .fetch_one(&db)
            .await
            .unwrap()
    };
    assert!(consumed().await, "two administrators consume the bootstrap");
    drop(a);

    // 2. Roll back to 0.2.1 (SESSION_SECRET rotated, as the script demands).
    let mut conn = db.acquire().await.unwrap();
    sqlx::raw_sql("SET checkgate.session_secret_rotated = 'yes'")
        .execute(&mut *conn)
        .await
        .unwrap();
    let script = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scripts/rollback/v0.3.0-to-v0.2.1.sql"),
    )
    .unwrap();
    sqlx::raw_sql(&script).execute(&mut *conn).await.unwrap();
    drop(conn);
    let pending: Option<String> =
        sqlx::query_scalar("SELECT outcome FROM admin_grant_requests WHERE id = $1")
            .bind(request_id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(pending, None, "0.2.1 neither reads nor closes the request");

    // 3. What 0.2.1 may do meanwhile: demote the requester (no approvals,
    //    no audit there).
    sqlx::query("UPDATE users SET role = 'editor' WHERE id = $1")
        .bind(admin_id)
        .execute(&db)
        .await
        .unwrap();

    // 4. Re-upgrade. The tenured administrator who did not ask approves:
    //    refused, because whoever asked is no longer an administrator, and
    //    the request is closed, not left to be approved later.
    let b = Server::spawn(&url, &env.redis_url, &[]).await;
    assert!(
        consumed().await,
        "a re-upgrade keeps the bootstrap consumed"
    );
    let ann_client = login(&b, "ann@acme.test", ADMIN_PASSWORD).await;
    let approve = b.url(&format!("/api/admin-grant-requests/{request_id}/approve"));
    let (s, out) = send(&ann_client, "POST", &approve, None).await;
    assert_eq!(
        (s, out["code"].as_str()),
        (409, Some("requester_not_admin")),
        "{out}"
    );
    assert_eq!(role_of(&db, cy).await.0, "viewer", "never promoted");
    let outcome: Option<String> =
        sqlx::query_scalar("SELECT outcome FROM admin_grant_requests WHERE id = $1")
            .bind(request_id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(outcome.as_deref(), Some("cancelled"));
    let (s, out) = send(&ann_client, "POST", &approve, None).await;
    assert_eq!(s, 409, "{out}");
    assert_ne!(out["code"].as_str(), Some("requester_not_admin"), "{out}");
    assert_eq!(role_of(&db, cy).await.0, "viewer");
}
