#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Groups, group grants, effective permissions and administrator recovery
//! (v0.3.0 M4), against a real server.
//!
//! - Effective permissions are the union of the direct role and every group
//!   role, in every read and write path (routes, project list, streams, SDK
//!   health), and never cross projects.
//! - Group changes apply to the next request, and streams on every instance
//!   close at once when someone leaves a group, a group loses its role, or
//!   a group is deleted.
//! - Group grants obey the membership rules: grant ceiling (given and taken
//!   away), no change to a group one is in, recent sign-in (not a token)
//!   for administering roles, commit-time re-check.
//! - External (identity provider) memberships grant only until they expire,
//!   to sessions and personal access tokens alike, and end when the account
//!   is disabled.
//! - Role usage counts group grants; a role a group holds cannot be deleted.
//! - Recovering an administrator's sign-in needs a second administrator.
//! - Every change is audited in its transaction.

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
    staging: String,
    other_project: String,
    other_env: String,
}

impl Fx {
    fn url(&self, path: &str) -> String {
        self.server.url(path)
    }

    async fn user(&self, email: &str) -> (i64, reqwest::Client) {
        let id = request(
            &self.admin,
            "POST",
            &self.url("/api/users"),
            Some(json!({ "name": email, "email": email, "role": "viewer",
                         "password": ADMIN_PASSWORD })),
            200,
        )
        .await["id"]
            .as_i64()
            .unwrap();
        (id, login(&self.server, email, ADMIN_PASSWORD).await)
    }

    async fn group(&self, name: &str) -> i64 {
        request(
            &self.admin,
            "POST",
            &self.url("/api/groups"),
            Some(json!({ "name": name })),
            201,
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }

    async fn add(&self, group: i64, user: i64) {
        assert_eq!(
            status(
                &self.admin,
                "POST",
                &self.url(&format!("/api/groups/{group}/members")),
                Some(json!({ "user_id": user }))
            )
            .await,
            204
        );
    }

    async fn grant(&self, project: &str, group: i64, role: &str) {
        assert_eq!(
            status(
                &self.admin,
                "PUT",
                &self.url(&format!("/api/projects/{project}/groups/{group}")),
                Some(json!({ "role": role }))
            )
            .await,
            204
        );
    }

    async fn assign(&self, project: &str, user: i64, role: &str) {
        request(
            &self.admin,
            "POST",
            &self.url(&format!("/api/projects/{project}/members")),
            Some(json!({ "user_id": user, "role": role })),
            200,
        )
        .await;
    }

    fn flags(&self, env: &str) -> String {
        self.url(&format!("/api/environments/{env}/flags"))
    }
}

fn flag(key: &str) -> Value {
    json!({ "key": key, "is_enabled": false, "rollout_percentage": 0, "rules": [] })
}

async fn status(client: &reqwest::Client, method: &str, url: &str, body: Option<Value>) -> u16 {
    send(client, method, url, body).await.0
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

async fn code(client: &reqwest::Client, method: &str, url: &str, body: Option<Value>) -> String {
    send(client, method, url, body).await.1["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

async fn mint(client: &reqwest::Client, server: &Server, scope: &str) -> (String, reqwest::Client) {
    let token = request(
        client,
        "POST",
        &server.url("/api/tokens"),
        Some(json!({ "name": format!("{scope}-token"), "scope": scope })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let c = bearer_client(&token);
    (token, c)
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

async fn audit_actions(db: &sqlx::PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM audit_events ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap()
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

async fn fixture_with(name: &str, extra: &[(&str, Option<&str>)]) -> Option<Fx> {
    let env = test_env()?;
    let db_url = env.fresh_database(name).await;
    let server = Server::spawn(&db_url, &env.redis_url, extra).await;
    let (admin, _, _) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let staging = env_of(&admin, &server, &project, "grp-staging").await;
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
    let other_env = env_of(&admin, &server, &other_project, "grp-other").await;
    let db = sqlx::PgPool::connect(&db_url).await.unwrap();
    Some(Fx {
        server,
        db,
        db_url,
        redis_url: env.redis_url,
        admin,
        project,
        staging,
        other_project,
        other_env,
    })
}

async fn fixture(name: &str) -> Option<Fx> {
    fixture_with(name, &[]).await
}

/// An identity provider row for external memberships (no sign-in needed).
async fn provider_row(db: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO identity_providers (slug, display_name, issuer, client_id) \
         VALUES ('ext', 'External', 'https://idp.example/ext', 'cg') RETURNING id",
    )
    .fetch_one(db)
    .await
    .unwrap()
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn effective_permissions_are_the_union_of_direct_and_group_roles() {
    let Some(fx) = fixture("cg_m4_union").await else {
        return;
    };
    let (ana_id, ana) = fx.user("ana@acme.test").await;
    fx.assign(&fx.project, ana_id, "viewer").await;
    // Viewer alone: reads, cannot write.
    assert_eq!(status(&ana, "GET", &fx.flags(&fx.staging), None).await, 200);
    assert_eq!(
        status(&ana, "POST", &fx.flags(&fx.staging), Some(flag("a1"))).await,
        403
    );

    let eng = fx.group("Engineering").await;
    fx.add(eng, ana_id).await;
    // In a group without a role: nothing more.
    assert_eq!(
        status(&ana, "POST", &fx.flags(&fx.staging), Some(flag("a1"))).await,
        403
    );
    fx.grant(&fx.project, eng, "editor").await;
    // Next request: the group's Editor role is OR-ed in.
    assert_eq!(
        status(&ana, "POST", &fx.flags(&fx.staging), Some(flag("a1"))).await,
        200
    );
    let projects = request(&ana, "GET", &fx.url("/api/projects"), None, 200).await;
    let projects = projects.as_array().unwrap();
    assert_eq!(projects.len(), 1, "one entry per project: {projects:?}");
    let perms: Vec<&str> = projects[0]["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert!(perms.contains(&"flag.write") && perms.contains(&"audit.read"));
    assert!(!perms.contains(&"project.members.manage"));

    // Never another project.
    assert_eq!(
        status(&ana, "GET", &fx.flags(&fx.other_env), None).await,
        403
    );

    // Group-only access (no direct membership) works too, for tokens as well.
    let (bo_id, bo) = fx.user("bo@acme.test").await;
    assert_eq!(status(&bo, "GET", &fx.flags(&fx.staging), None).await, 403);
    assert!(
        request(&bo, "GET", &fx.url("/api/projects"), None, 200)
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );
    fx.add(eng, bo_id).await;
    let (_, bo_pat) = mint(&bo, &fx.server, "read_write").await;
    assert_eq!(
        status(&bo_pat, "POST", &fx.flags(&fx.staging), Some(flag("b1"))).await,
        200
    );
    // Stream and SDK health see the group's project.
    let stream = bo_pat.get(fx.url("/stream")).send().await.unwrap();
    assert_eq!(stream.status(), 200);
    drop(stream);
    assert_eq!(
        status(&bo, "GET", &fx.url("/api/health/environments"), None).await,
        200
    );

    // Two groups: the larger role wins, and losing one keeps the other.
    let ops = fx.group("Ops").await;
    fx.add(ops, bo_id).await;
    fx.grant(&fx.project, ops, "viewer").await;
    assert_eq!(
        status(&bo, "POST", &fx.flags(&fx.staging), Some(flag("b2"))).await,
        200
    );
    assert_eq!(
        status(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/projects/{}/groups/{eng}", fx.project)),
            None
        )
        .await,
        204
    );
    assert_eq!(
        status(&bo, "POST", &fx.flags(&fx.staging), Some(flag("b3"))).await,
        403
    );
    assert_eq!(status(&bo, "GET", &fx.flags(&fx.staging), None).await, 200);
    assert_eq!(
        status(&ana, "POST", &fx.flags(&fx.staging), Some(flag("a2"))).await,
        403,
        "Ana is back to her direct Viewer role"
    );

    // Who has access, and why.
    let access = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/projects/{}/access", fx.project)),
        None,
        200,
    )
    .await;
    let bo_row = access
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["user_id"] == bo_id)
        .unwrap()
        .clone();
    assert!(bo_row["direct"].is_null());
    assert_eq!(bo_row["groups"][0]["group_name"], "Ops");
    let user_access = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/users/{ana_id}/access")),
        None,
        200,
    )
    .await;
    assert_eq!(user_access["projects"][0]["direct"]["role_name"], "Viewer");
    assert_eq!(user_access["groups"].as_array().unwrap().len(), 1);
    // Members of a project cannot read who else is in which group.
    assert_eq!(
        status(
            &ana,
            "GET",
            &fx.url(&format!("/api/projects/{}/access", fx.project)),
            None
        )
        .await,
        403
    );
    assert_eq!(status(&ana, "GET", &fx.url("/api/groups"), None).await, 403);
}

#[tokio::test]
async fn leaving_a_group_closes_streams_on_every_instance() {
    let Some(fx) = fixture_with(
        "cg_m4_streams",
        &[("SSE_SESSION_RECHECK_SECS", Some("120"))],
    )
    .await
    else {
        return;
    };
    let b = Server::spawn(
        &fx.db_url,
        &fx.redis_url,
        &[("SSE_SESSION_RECHECK_SECS", Some("120"))],
    )
    .await;
    let eng = fx.group("Engineering").await;
    fx.grant(&fx.project, eng, "viewer").await;
    let (cy_id, cy) = fx.user("cy@acme.test").await;
    let (dee_id, dee) = fx.user("dee@acme.test").await;
    let (eve_id, eve) = fx.user("eve@acme.test").await;
    for id in [cy_id, dee_id, eve_id] {
        fx.add(eng, id).await;
    }
    let (_, cy_pat) = mint(&cy, &fx.server, "read_only").await;
    let (_, dee_pat) = mint(&dee, &fx.server, "read_only").await;
    let (_, eve_pat) = mint(&eve, &fx.server, "read_only").await;
    // SDK isolation: an SDK-key stream of the same environment on B stays
    // open through every group change below (they re-check people only).
    let sdk_key = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/projects/{}/keys", fx.project)),
        Some(json!({ "name": "isolation", "environment_id": fx.staging })),
        200,
    )
    .await["key"]
        .as_str()
        .unwrap()
        .to_string();
    let sdk_stream = bearer_client(&sdk_key)
        .get(b.url("/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(sdk_stream.status().as_u16(), 200);
    let sdk_end = tokio::spawn(ends_within(sdk_stream, Duration::from_secs(20)));

    // 1. Removed from the group on A: Cy's token stream on B closes now;
    //    Dee's stays (control).
    let s_cy = cy_pat.get(b.url("/stream")).send().await.unwrap();
    let s_dee = dee_pat.get(b.url("/stream")).send().await.unwrap();
    assert_eq!(
        (s_cy.status().as_u16(), s_dee.status().as_u16()),
        (200, 200)
    );
    let cy_end = tokio::spawn(ends_within(s_cy, Duration::from_secs(10)));
    let dee_end = tokio::spawn(ends_within(s_dee, Duration::from_secs(4)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        status(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/groups/{eng}/members/{cy_id}")),
            None
        )
        .await,
        204
    );
    let took = cy_end.await.unwrap().expect("Cy's stream closed");
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert!(dee_end.await.unwrap().is_none(), "Dee's stream stays open");
    assert_eq!(
        status(&cy_pat, "GET", &fx.flags(&fx.staging), None).await,
        403
    );
    assert_eq!(status(&cy_pat, "GET", &b.url("/stream"), None).await, 403);

    // 2. The group loses its role: every member's stream closes.
    let s_dee = dee_pat.get(b.url("/stream")).send().await.unwrap();
    let s_eve = eve_pat.get(b.url("/stream")).send().await.unwrap();
    let dee_end = tokio::spawn(ends_within(s_dee, Duration::from_secs(10)));
    let eve_end = tokio::spawn(ends_within(s_eve, Duration::from_secs(10)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        status(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/projects/{}/groups/{eng}", fx.project)),
            None
        )
        .await,
        204
    );
    for end in [dee_end, eve_end] {
        let took = end.await.unwrap().expect("stream closed");
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    // 3. Group deleted: the same.
    fx.grant(&fx.project, eng, "viewer").await;
    let s_eve = eve_pat.get(b.url("/stream")).send().await.unwrap();
    assert_eq!(s_eve.status(), 200);
    let eve_end = tokio::spawn(ends_within(s_eve, Duration::from_secs(10)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        status(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/groups/{eng}")),
            None
        )
        .await,
        204
    );
    let took = eve_end.await.unwrap().expect("stream closed");
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert!(
        sdk_end.await.unwrap().is_none(),
        "the SDK stream stayed open through every group change"
    );
    assert_eq!(
        status(&eve, "GET", &b.url("/api/projects"), None).await,
        200
    );
    assert_eq!(status(&eve, "GET", &fx.flags(&fx.staging), None).await, 403);
}

#[tokio::test]
async fn group_grants_follow_the_membership_rules() {
    let Some(fx) = fixture("cg_m4_rules").await else {
        return;
    };
    let eng = fx.group("Engineering").await;
    let qa = fx.group("QA").await;
    // A delegated project admin (built-in Project admin, direct).
    let (pa_id, pa) = fx.user("pa@acme.test").await;
    fx.assign(&fx.project, pa_id, "admin").await;
    // Project admins pick from groups (dashboard session) and give roles.
    let candidates = request(
        &pa,
        "GET",
        &fx.url(&format!("/api/projects/{}/group-candidates", fx.project)),
        None,
        200,
    )
    .await;
    assert_eq!(candidates.as_array().unwrap().len(), 2);
    assert_eq!(
        status(
            &pa,
            "PUT",
            &fx.url(&format!("/api/projects/{}/groups/{eng}", fx.project)),
            Some(json!({ "role": "editor" }))
        )
        .await,
        204
    );
    // …but only in their project.
    assert_eq!(
        status(
            &pa,
            "PUT",
            &fx.url(&format!("/api/projects/{}/groups/{eng}", fx.other_project)),
            Some(json!({ "role": "viewer" }))
        )
        .await,
        403
    );
    // Groups themselves are workspace-admin only.
    for (method, path, body) in [
        (
            "POST",
            "/api/groups".to_string(),
            Some(json!({ "name": "Mine" })),
        ),
        (
            "POST",
            format!("/api/groups/{qa}/members"),
            Some(json!({ "user_id": pa_id })),
        ),
        ("DELETE", format!("/api/groups/{eng}"), None),
        ("GET", "/api/groups".to_string(), None),
    ] {
        assert_eq!(
            status(&pa, method, &fx.url(&path), body).await,
            403,
            "{method} {path}"
        );
    }
    // A token may not give or take away an administering role.
    let (_, pa_pat) = mint(&pa, &fx.server, "read_write").await;
    assert_eq!(
        code(
            &pa_pat,
            "PUT",
            &fx.url(&format!("/api/projects/{}/groups/{qa}", fx.project)),
            Some(json!({ "role": "admin" }))
        )
        .await,
        "session_required"
    );
    assert_eq!(
        status(
            &pa_pat,
            "PUT",
            &fx.url(&format!("/api/projects/{}/groups/{qa}", fx.project)),
            Some(json!({ "role": "viewer" }))
        )
        .await,
        204
    );

    // Grant ceiling: a members-only custom role cannot give Editor to a group,
    // nor take Editor away from one.
    let mm = request(
        &fx.admin,
        "POST",
        &fx.url("/api/roles"),
        Some(json!({ "name": "Membership", "permissions": ["project.members.manage"] })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let (mm_id, mm_user) = fx.user("mm@acme.test").await;
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/projects/{}/members", fx.project)),
        Some(json!({ "user_id": mm_id, "role_id": mm })),
        200,
    )
    .await;
    assert_eq!(
        code(
            &mm_user,
            "PUT",
            &fx.url(&format!("/api/projects/{}/groups/{qa}", fx.project)),
            Some(json!({ "role": "editor" }))
        )
        .await,
        "grant_ceiling"
    );
    assert_eq!(
        code(
            &mm_user,
            "DELETE",
            &fx.url(&format!("/api/projects/{}/groups/{eng}", fx.project)),
            None
        )
        .await,
        "grant_ceiling"
    );
    // The ceiling counts group-derived permissions too: in a group with
    // Editor, the same person may now hand out Editor (never Project admin).
    let editors = fx.group("Editors").await;
    fx.add(editors, mm_id).await;
    fx.grant(&fx.project, editors, "editor").await;
    assert_eq!(
        status(
            &mm_user,
            "PUT",
            &fx.url(&format!("/api/projects/{}/groups/{qa}", fx.project)),
            Some(json!({ "role": "editor" }))
        )
        .await,
        204
    );
    assert_eq!(
        code(
            &mm_user,
            "PUT",
            &fx.url(&format!("/api/projects/{}/groups/{qa}", fx.project)),
            Some(json!({ "role": "admin" }))
        )
        .await,
        "grant_ceiling"
    );
    // No change to a group one is in (it would change one's own access).
    assert_eq!(
        code(
            &mm_user,
            "PUT",
            &fx.url(&format!("/api/projects/{}/groups/{editors}", fx.project)),
            Some(json!({ "role": "viewer" }))
        )
        .await,
        "self_change"
    );
    assert_eq!(
        code(
            &mm_user,
            "DELETE",
            &fx.url(&format!("/api/projects/{}/groups/{editors}", fx.project)),
            None
        )
        .await,
        "self_change"
    );

    // A workspace admin with an old sign-in: changing members of a group
    // that holds an administering role needs a fresh one.
    fx.grant(&fx.project, qa, "admin").await;
    sqlx::query(
        "UPDATE user_sessions SET created_at = NOW() - interval '1 hour', reauthenticated_at = NULL",
    )
    .execute(&fx.db)
    .await
    .unwrap();
    let (x_id, _) = fx.user("x@acme.test").await;
    assert_eq!(
        code(
            &fx.admin,
            "POST",
            &fx.url(&format!("/api/groups/{qa}/members")),
            Some(json!({ "user_id": x_id }))
        )
        .await,
        "reauthentication_required"
    );
    // A group without such a role: no fresh sign-in needed.
    assert_eq!(
        status(
            &fx.admin,
            "POST",
            &fx.url(&format!("/api/groups/{eng}/members")),
            Some(json!({ "user_id": x_id }))
        )
        .await,
        204
    );

    let actions = audit_actions(&fx.db).await;
    for a in [
        "admin.group.create",
        "admin.group.member.add",
        "project.group_grant.set",
    ] {
        assert!(actions.iter().any(|x| x == a), "{a} audited: {actions:?}");
    }
}

#[tokio::test]
async fn external_memberships_lapse_and_end_with_the_account() {
    let Some(fx) = fixture("cg_m4_expiry").await else {
        return;
    };
    let provider = provider_row(&fx.db).await;
    let eng = fx.group("Engineering").await;
    fx.grant(&fx.project, eng, "editor").await;
    let (fay_id, fay) = fx.user("fay@acme.test").await;
    let (_, fay_pat) = mint(&fay, &fx.server, "read_write").await;
    // An external membership, valid for an hour.
    sqlx::query(
        "INSERT INTO group_members (group_id, user_id, provider_id, expires_at) \
         VALUES ($1, $2, $3, NOW() + interval '1 hour')",
    )
    .bind(eng)
    .bind(fay_id)
    .bind(provider)
    .execute(&fx.db)
    .await
    .unwrap();
    assert_eq!(
        status(&fay_pat, "POST", &fx.flags(&fx.staging), Some(flag("f1"))).await,
        200
    );
    // Lapsed (no new sign-in): nothing, for the token too.
    sqlx::query(
        "UPDATE group_members SET expires_at = NOW() - interval '1 second' WHERE user_id = $1",
    )
    .bind(fay_id)
    .execute(&fx.db)
    .await
    .unwrap();
    assert_eq!(
        status(&fay_pat, "GET", &fx.flags(&fx.staging), None).await,
        403
    );
    assert!(
        request(&fay, "GET", &fx.url("/api/projects"), None, 200)
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );
    // A manual membership in the same group is independent of it.
    fx.add(eng, fay_id).await;
    assert_eq!(
        status(&fay_pat, "GET", &fx.flags(&fx.staging), None).await,
        200
    );
    // Removing the manual one by hand leaves the external one (and vice versa).
    let detail = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/groups/{eng}")),
        None,
        200,
    )
    .await;
    let rows: Vec<&Value> = detail["members"].as_array().unwrap().iter().collect();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|r| r["source"] == "provider" && r["expired"] == true)
    );

    // Disabling the account removes its external memberships and blocks
    // older tokens from restoring them.
    sqlx::query(
        "UPDATE group_members SET expires_at = NOW() + interval '1 hour' WHERE provider_id = $1",
    )
    .bind(provider)
    .execute(&fx.db)
    .await
    .unwrap();
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/users/{fay_id}/disable")),
        None,
        200,
    )
    .await;
    let external: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM group_members WHERE user_id = $1 AND provider_id IS NOT NULL",
    )
    .bind(fay_id)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(external, 0);
    let not_before: Option<time::OffsetDateTime> =
        sqlx::query_scalar("SELECT group_sync_not_before FROM users WHERE id = $1")
            .bind(fay_id)
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert!(not_before.is_some());

    // The administrator's "remove external memberships" does the same.
    let (gus_id, _) = fx.user("gus@acme.test").await;
    sqlx::query(
        "INSERT INTO group_members (group_id, user_id, provider_id, expires_at) \
         VALUES ($1, $2, $3, NOW() + interval '1 hour')",
    )
    .bind(eng)
    .bind(gus_id)
    .bind(provider)
    .execute(&fx.db)
    .await
    .unwrap();
    let out = request(
        &fx.admin,
        "DELETE",
        &fx.url(&format!("/api/users/{gus_id}/external-groups")),
        None,
        200,
    )
    .await;
    assert_eq!(out["memberships_removed"], 1);
    assert!(
        audit_actions(&fx.db)
            .await
            .iter()
            .any(|a| a == "admin.user.external_groups.clear")
    );
}

#[tokio::test]
async fn role_usage_counts_group_grants() {
    let Some(fx) = fixture("cg_m4_role_usage").await else {
        return;
    };
    let role = request(
        &fx.admin,
        "POST",
        &fx.url("/api/roles"),
        Some(json!({ "name": "Release", "permissions": ["flag.write"] })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let eng = fx.group("Engineering").await;
    assert_eq!(
        status(
            &fx.admin,
            "PUT",
            &fx.url(&format!("/api/projects/{}/groups/{eng}", fx.project)),
            Some(json!({ "role_id": role }))
        )
        .await,
        204
    );
    let roles = request(&fx.admin, "GET", &fx.url("/api/roles"), None, 200).await;
    let release = roles
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == role)
        .unwrap()
        .clone();
    assert_eq!(release["assignments"], 1);
    let who = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/roles/{role}/assignments")),
        None,
        200,
    )
    .await;
    assert_eq!(who[0]["group_name"], "Engineering");
    assert!(who[0]["user_id"].is_null());
    assert_eq!(
        code(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/roles/{role}")),
            None
        )
        .await,
        "role_in_use"
    );
    // A custom role edit applies to the group's members at the next request.
    let (hal_id, hal) = fx.user("hal@acme.test").await;
    fx.add(eng, hal_id).await;
    assert_eq!(
        status(&hal, "POST", &fx.flags(&fx.staging), Some(flag("h1"))).await,
        200
    );
    request(
        &fx.admin,
        "PATCH",
        &fx.url(&format!("/api/roles/{role}")),
        Some(json!({ "permissions": ["project.read"] })),
        200,
    )
    .await;
    assert_eq!(
        status(&hal, "POST", &fx.flags(&fx.staging), Some(flag("h2"))).await,
        403
    );
}

/// A write already in flight re-reads group-derived permissions under lock:
/// a group removal committed while it waits decides it.
#[tokio::test]
async fn group_removal_decides_writes_in_flight() {
    let Some(fx) = fixture("cg_m4_commit").await else {
        return;
    };
    let eng = fx.group("Engineering").await;
    fx.grant(&fx.project, eng, "editor").await;
    let (ida_id, ida) = fx.user("ida@acme.test").await;
    fx.add(eng, ida_id).await;
    // Hold the environment lock (what flag writes take first).
    let mut hold = fx.db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM environments WHERE id = $1::uuid FOR UPDATE")
        .bind(&fx.staging)
        .execute(&mut *hold)
        .await
        .unwrap();
    let url = fx.flags(&fx.staging);
    let write = tokio::spawn(async move { status(&ida, "POST", &url, Some(flag("i1"))).await });
    tokio::time::sleep(Duration::from_millis(700)).await;
    sqlx::query("DELETE FROM group_members WHERE group_id = $1 AND user_id = $2")
        .bind(eng)
        .bind(ida_id)
        .execute(&fx.db)
        .await
        .unwrap();
    hold.commit().await.unwrap();
    assert_eq!(write.await.unwrap(), 403);
    let created: i64 = sqlx::query_scalar("SELECT count(*) FROM flags WHERE key = 'i1'")
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert_eq!(created, 0);
}

#[tokio::test]
async fn administrator_recovery_needs_a_second_administrator() {
    let Some(fx) = fixture_with(
        "cg_m4_recovery",
        &[
            ("CHECKGATE_PUBLIC_URL", Some("http://checkgate.test")),
            ("OIDC_ALLOW_INSECURE_HTTP", Some("true")),
        ],
    )
    .await
    else {
        return;
    };
    let (ann_id, ann) = fx.user("ann@acme.test").await;
    let (ben_id, ben) = fx.user("ben@acme.test").await;
    let (cal_id, _) = fx.user("cal@acme.test").await;
    // M5-3: administrators come from approved grants; a fresh one is not
    // tenured (it cannot approve until aged).
    let promote = |id: i64| {
        let db_url = fx.db_url.clone();
        async move { grant_admin_with(&db_url, id, false).await }
    };
    // `code` of a link, and starting a sign-in with it (the provider is
    // unknown here, so a valid invite answers 404 without `invite_invalid`).
    let code_of = |url: &str| url.split('#').nth(1).unwrap().to_string();
    let start = |code: String| {
        let url = fx.url("/api/auth/sso-invite/start");
        async move {
            send(
                &reqwest::Client::new(),
                "POST",
                &url,
                Some(json!({ "code": code, "provider": "none" })),
            )
            .await
        }
    };
    // Administrator accounts made just now are not independent approvers:
    // age the history of the accounts created so far by two days.
    let age = || async {
        sqlx::query("UPDATE audit_events SET occurred_at = occurred_at - interval '2 days'")
            .execute(&fx.db)
            .await
            .unwrap();
        // Since M5 tenure is users.privileged_since.
        sqlx::query(
            "UPDATE users SET privileged_since = privileged_since - interval '2 days' \
              WHERE privileged_since IS NOT NULL",
        )
        .execute(&fx.db)
        .await
        .unwrap();
    };

    // A non-administrator's invite is direct, as before.
    let (s, body) = send(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/users/{cal_id}/sso-invites")),
        None,
    )
    .await;
    assert_eq!(s, 201, "{body}");
    let old_code = code_of(body["url"].as_str().unwrap());
    let (s, body) = start(old_code.clone()).await;
    assert_eq!(s, 404);
    assert_ne!(body["code"], "invite_invalid", "{body}");

    // Ann becomes an administrator. With the setup admin as the only other
    // one, nobody could approve: refused, with the operator path.
    promote(ann_id).await;
    let (s, body) = send(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/users/{ann_id}/sso-invites")),
        None,
    )
    .await;
    assert_eq!(
        (s, body["code"].as_str()),
        (409, Some("approver_required")),
        "{body}"
    );
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("CHECKGATE_SSO_RECOVERY")
    );

    // With Ben an administrator too: a request. The requester holds the
    // link, but it does not work before an approval.
    promote(ben_id).await;
    let (s, body) = send(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/users/{ann_id}/sso-invites")),
        None,
    )
    .await;
    assert_eq!(s, 202, "{body}");
    assert_eq!(body["status"], "approval_required");
    let request_id = body["request_id"].as_i64().unwrap();
    let recovery_code = code_of(body["url"].as_str().unwrap());
    let (s, body) = start(recovery_code.clone()).await;
    assert_eq!(
        (s, body["code"].as_str()),
        (404, Some("invite_invalid")),
        "{body}"
    );

    let approve = fx.url(&format!("/api/sso-recovery-requests/{request_id}/approve"));
    // Not the requester, not the account itself.
    assert_eq!(
        code(&fx.admin, "POST", &approve, None).await,
        "independent_approver_required"
    );
    assert_eq!(
        code(&ann, "POST", &approve, None).await,
        "independent_approver_required"
    );
    // Not an administrator made in the day before the request (a puppet
    // the requester could create).
    assert_eq!(
        code(&ben, "POST", &approve, None).await,
        "independent_approver_required"
    );
    // A token cannot approve.
    let (_, ben_pat) = mint(&ben, &fx.server, "read_write").await;
    assert_eq!(
        code(&ben_pat, "POST", &approve, None).await,
        "session_required"
    );

    // Ben has been an administrator long enough (history aged): approves.
    // He never sees the link; the requester's link now starts a sign-in.
    age().await;
    let (s, body) = send(&ben, "POST", &approve, None).await;
    assert_eq!(s, 204, "{body}");
    assert!(body.is_null());
    let (s, body) = start(recovery_code).await;
    assert_eq!(s, 404);
    assert_ne!(
        body["code"], "invite_invalid",
        "approved: only the provider is unknown"
    );
    // Decided once.
    assert_eq!(code(&ben, "POST", &approve, None).await, "not_pending");

    // Cal's ordinary invite stops working once Cal is an administrator, and
    // an identity linked by such an invite is unlinked by the promotion.
    let provider: i64 = sqlx::query_scalar(
        "INSERT INTO identity_providers (slug, display_name, issuer, client_id) \
         VALUES ('ext', 'External', 'https://idp.example/ext', 'cg') RETURNING id",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO user_identities (user_id, provider_id, issuer, subject, via_invite) \
         VALUES ($1, $2, 'https://idp.example/ext', 'someone-else', true)",
    )
    .bind(cal_id)
    .bind(provider)
    .execute(&fx.db)
    .await
    .unwrap();
    // The promotion is a two-person grant (M5-3): requested by the setup
    // administrator, approved by Ben; the approval unlinks.
    let (s, out) = send(
        &fx.admin,
        "PATCH",
        &fx.url(&format!("/api/users/{cal_id}")),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(s, 202, "{out}");
    let grant = out["admin_grant_request"]["id"].as_i64().unwrap();
    let (s, out) = send(
        &ben,
        "POST",
        &fx.url(&format!("/api/admin-grant-requests/{grant}/approve")),
        None,
    )
    .await;
    assert_eq!(s, 204, "{out}");
    let linked: i64 = sqlx::query_scalar("SELECT count(*) FROM user_identities WHERE user_id = $1")
        .bind(cal_id)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert_eq!(linked, 0, "the invite-linked identity was unlinked");
    let (s, body) = start(old_code).await;
    assert_eq!(
        (s, body["code"].as_str()),
        (404, Some("invite_invalid")),
        "{body}"
    );

    let listed = request(
        &ben,
        "GET",
        &fx.url("/api/sso-recovery-requests"),
        None,
        200,
    )
    .await;
    assert_eq!(listed[0]["status"], "approved");
    let actions = audit_actions(&fx.db).await;
    for a in ["admin.sso_recovery.request", "admin.sso_recovery.approve"] {
        assert!(actions.iter().any(|x| x == a), "{a}: {actions:?}");
    }
}

#[tokio::test]
async fn group_names_and_limits() {
    let Some(fx) = fixture("cg_m4_names").await else {
        return;
    };
    fx.group("Engineering").await;
    assert_eq!(
        code(
            &fx.admin,
            "POST",
            &fx.url("/api/groups"),
            Some(json!({ "name": "engineering" }))
        )
        .await,
        "name_taken"
    );
    assert_eq!(
        code(
            &fx.admin,
            "POST",
            &fx.url("/api/groups"),
            Some(json!({ "name": "  " }))
        )
        .await,
        "invalid_name"
    );
    assert_eq!(
        status(
            &fx.admin,
            "POST",
            &fx.url("/api/groups"),
            Some(json!({ "name": "X", "role": "admin" }))
        )
        .await,
        422,
        "unknown fields are refused (no workspace role on a group)"
    );
    sqlx::query("INSERT INTO groups (name) SELECT 'g' || n FROM generate_series(1, 499) n")
        .execute(&fx.db)
        .await
        .unwrap();
    assert_eq!(
        code(
            &fx.admin,
            "POST",
            &fx.url("/api/groups"),
            Some(json!({ "name": "one too many" }))
        )
        .await,
        "group_limit"
    );
    let list = request(&fx.admin, "GET", &fx.url("/api/groups"), None, 200).await;
    assert_eq!(list.as_array().unwrap().len(), 500);
}

/// M7: the user list and group members page on request (with a total), and
/// answer as before without paging parameters.
#[tokio::test]
async fn admin_listings_page_and_report_totals() {
    let Some(fx) = fixture("cg_groups_listing_pages").await else {
        return;
    };
    let group = request(
        &fx.admin,
        "POST",
        &fx.url("/api/groups"),
        Some(json!({ "name": "Paged" })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let mut viewer = None;
    for n in 1..=12 {
        let (id, client) = fx.user(&format!("page-{n:02}@acme.test")).await;
        request(
            &fx.admin,
            "POST",
            &fx.url(&format!("/api/groups/{group}/members")),
            Some(json!({ "user_id": id })),
            204,
        )
        .await;
        viewer = Some(client);
    }
    let get = |path: String| {
        let c = fx.admin.clone();
        let url = fx.url(&path);
        async move {
            let r = c.get(url).send().await.unwrap();
            let status = r.status().as_u16();
            let total = r
                .headers()
                .get("x-total-count")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<i64>().ok());
            (
                status,
                total,
                r.json::<Value>().await.unwrap_or(Value::Null),
            )
        }
    };

    // Unchanged without parameters: every account, no total.
    let (s, total, all) = get("/api/users".into()).await;
    assert_eq!((s, total), (200, None));
    let everyone = all.as_array().unwrap().len();
    assert!(everyone >= 13, "{everyone}");

    let (s, total, page) = get("/api/users?limit=5".into()).await;
    assert_eq!(
        (s, total, page.as_array().unwrap().len()),
        (200, Some(i64::try_from(everyone).unwrap()), 5)
    );
    let (_, total, page) = get("/api/users?q=PAGE-&limit=5&offset=10".into()).await;
    assert_eq!(total, Some(12), "case-insensitive name or email");
    let emails: Vec<&str> = page
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|u| u["email"].as_str())
        .collect();
    assert_eq!(emails, ["page-11@acme.test", "page-12@acme.test"]);
    let (_, total, _) = get("/api/users?q=page_&limit=5".into()).await;
    assert_eq!(total, Some(0), "wildcards are literal");
    for bad in ["limit=0", "limit=501", "offset=1000001"] {
        let (s, _, body) = get(format!("/api/users?{bad}")).await;
        assert_eq!(
            (s, body["code"].as_str()),
            (400, Some("invalid_page")),
            "{bad}"
        );
    }
    let viewer = viewer.unwrap();
    assert_eq!(
        status(&viewer, "GET", &fx.url("/api/users?limit=5"), None).await,
        403
    );

    // Group members.
    let (_, _, detail) = get(format!("/api/groups/{group}")).await;
    assert_eq!(
        (
            detail["members"].as_array().unwrap().len(),
            detail["member_count"].as_i64()
        ),
        (12, Some(12))
    );
    let (_, _, detail) = get(format!(
        "/api/groups/{group}?member_limit=5&member_offset=5"
    ))
    .await;
    let names: Vec<&str> = detail["members"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["email"].as_str())
        .collect();
    assert_eq!(names.len(), 5);
    assert_eq!(names[0], "page-06@acme.test");
    assert_eq!(detail["member_count"], 12);
    let (_, _, detail) = get(format!(
        "/api/groups/{group}?member_q=page-1&member_limit=50"
    ))
    .await;
    assert_eq!(detail["member_count"], 3);
    let (s, _, _) = get(format!("/api/groups/{group}?member_limit=0")).await;
    assert_eq!(s, 400);

    // Project access: complete here, so no truncation marker.
    let r = fx
        .admin
        .get(fx.url(&format!("/api/projects/{}/access", fx.project)))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("x-checkgate-truncated").is_none());
}

/// M8 (review F1/F2): a recovery code or a link invite is only as good as
/// the administrators who vouched for it. Disabling (or deleting, or
/// demoting) the requester or issuer voids it, even after approval, and the
/// disable itself withdraws what they left in flight.
#[tokio::test]
async fn recovery_and_invites_end_with_their_administrators() {
    let Some(fx) = fixture_with(
        "cg_m8_recovery_vouch",
        &[
            ("CHECKGATE_PUBLIC_URL", Some("http://checkgate.test")),
            ("OIDC_ALLOW_INSECURE_HTTP", Some("true")),
        ],
    )
    .await
    else {
        return;
    };
    let (ann_id, _ann) = fx.user("ann@acme.test").await;
    let (ben_id, ben) = fx.user("ben@acme.test").await;
    let (cal_id, cal) = fx.user("cal@acme.test").await;
    let (dee_id, _dee) = fx.user("dee@acme.test").await;
    for id in [ann_id, ben_id, cal_id] {
        grant_admin_with(&fx.db_url, id, true).await;
    }
    let code_of = |url: &str| url.split('#').nth(1).unwrap().to_string();
    let start = |code: String| {
        let url = fx.url("/api/auth/sso-invite/start");
        async move {
            let (s, body) = send(
                &reqwest::Client::new(),
                "POST",
                &url,
                Some(json!({ "code": code, "provider": "none" })),
            )
            .await;
            // A valid invite gets past the invite check and fails only on
            // the unknown provider (404 without `invite_invalid`).
            (s, body["code"].as_str() == Some("invite_invalid"))
        }
    };
    let set_disabled = |id: i64, disabled: bool| {
        let db = fx.db.clone();
        async move {
            // Directly, bypassing the disable route's cleanup (as a race or
            // an older binary would); reactivating an administrator needs
            // the database guard's approval marker.
            let mut tx = db.begin().await.unwrap();
            sqlx::query("SELECT set_config('checkgate.admin_grant', 'approved', true)")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("UPDATE users SET disabled_at = CASE WHEN $2 THEN NOW() END WHERE id = $1")
                .bind(id)
                .bind(disabled)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
    };

    // F2: Cal's ordinary invite for Dee works while Cal is an enabled
    // administrator, and is void while Cal is disabled (checked at
    // redemption, independent of the cleanup on disable).
    let (s, body) = send(
        &cal,
        "POST",
        &fx.url(&format!("/api/users/{dee_id}/sso-invites")),
        None,
    )
    .await;
    assert_eq!(s, 201, "{body}");
    let invite = code_of(body["url"].as_str().unwrap());
    assert_eq!(start(invite.clone()).await, (404, false));
    set_disabled(cal_id, true).await;
    assert_eq!(start(invite.clone()).await, (404, true), "issuer disabled");
    set_disabled(cal_id, false).await;
    assert_eq!(start(invite.clone()).await, (404, false));

    // F1: Cal asks to recover Ann. Disabled before the approval: refused
    // at approval, and the refusal is audited.
    let (s, body) = send(
        &cal,
        "POST",
        &fx.url(&format!("/api/users/{ann_id}/sso-invites")),
        None,
    )
    .await;
    assert_eq!(s, 202, "{body}");
    let request_id = body["request_id"].as_i64().unwrap();
    let recovery = code_of(body["url"].as_str().unwrap());
    let approve = fx.url(&format!("/api/sso-recovery-requests/{request_id}/approve"));
    set_disabled(cal_id, true).await;
    assert_eq!(
        code(&ben, "POST", &approve, None).await,
        "requester_not_admin"
    );
    let denied: Value = sqlx::query_scalar(
        "SELECT details FROM audit_events WHERE action = 'admin.sso_recovery.approve' \
         AND outcome = 'denied' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(denied["code"], "requester_not_admin");
    // The refusal cancelled the request (M8 review M1): its code stays void
    // with Cal enabled again. Cal asks again; Ben approves; the code works.
    set_disabled(cal_id, false).await;
    assert_eq!(
        start(recovery.clone()).await,
        (404, true),
        "cancelled request"
    );
    let (s, body) = send(
        &cal,
        "POST",
        &fx.url(&format!("/api/users/{ann_id}/sso-invites")),
        None,
    )
    .await;
    assert_eq!(s, 202, "{body}");
    let request_id = body["request_id"].as_i64().unwrap();
    let recovery = code_of(body["url"].as_str().unwrap());
    let approve = fx.url(&format!("/api/sso-recovery-requests/{request_id}/approve"));
    let (s, body) = send(&ben, "POST", &approve, None).await;
    assert_eq!(s, 204, "{body}");
    assert_eq!(start(recovery.clone()).await, (404, false));
    // Approved, then the requester is disabled: the code is void.
    set_disabled(cal_id, true).await;
    assert_eq!(
        start(recovery.clone()).await,
        (404, true),
        "requester disabled"
    );
    set_disabled(cal_id, false).await;
    // ...and if the approver is disabled.
    set_disabled(ben_id, true).await;
    assert_eq!(
        start(recovery.clone()).await,
        (404, true),
        "approver disabled"
    );
    set_disabled(ben_id, false).await;
    assert_eq!(start(recovery.clone()).await, (404, false));

    // Disabling Cal through the API withdraws what Cal left in flight:
    // unused invites are deleted (and stay gone on reactivation).
    let out = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/users/{cal_id}/disable")),
        Some(json!({})),
        200,
    )
    .await;
    assert_eq!(out["disabled"], true);
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sso_link_invites WHERE created_by = $1 AND used_at IS NULL",
    )
    .bind(cal_id)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(left, 0);
    let details: Value = sqlx::query_scalar(
        "SELECT details FROM audit_events WHERE action = 'admin.user.disable' \
         AND target_id = $1",
    )
    .bind(cal_id.to_string())
    .fetch_one(&fx.db)
    .await
    .unwrap();
    // Dee's invite and the current recovery link (asking again replaced the
    // cancelled request's link).
    assert_eq!(details["sso_invites_deleted"], 2, "{details}");
    set_disabled(cal_id, false).await;
    assert_eq!(start(invite).await, (404, true));
    assert_eq!(start(recovery).await, (404, true));
}
