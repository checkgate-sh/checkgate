#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Permission-based authorization, custom roles and protected environments
//! (v0.3.0 M3), against a real server.
//!
//! - Custom roles grant exactly their permissions, route by route, and an
//!   edit applies to the next request (no cache).
//! - Protected environments: every write path (create, patch, delete,
//!   archive, promote, schedule, segments, approve, environment delete,
//!   project delete) needs `flag.write_protected`; schedules re-check their
//!   author when they run.
//! - Escalation: the grant ceiling, no self-change, no cross-project access,
//!   tokens never above their owner, policy changes that loosen a control
//!   need what it guards, project admins never reach workspace-admin
//!   surfaces (users, roles, webhooks, integrations, single sign-on).
//! - Workspace roles: recent sign-in, not for yourself, last emergency
//!   administrator kept.
//! - Commit-time checks: a demotion or protection change committed while a
//!   request waits on its lock decides that request.
//! - Every role, membership and environment-policy change is audited in the
//!   same transaction.

mod common;

use common::*;
use serde_json::{Value, json};
use std::time::Duration;

struct Fx {
    server: Server,
    db_url: String,
    redis_url: String,
    db: sqlx::PgPool,
    admin: reqwest::Client,
    /// Project "Web" (seeded).
    project: String,
    /// Unprotected environment of `project`.
    staging: String,
    /// Second environment of `project`, protected by the tests that need it.
    prod: String,
    /// Another project and its environment.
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

    async fn role(&self, name: &str, permissions: &[&str]) -> i64 {
        request(
            &self.admin,
            "POST",
            &self.url("/api/roles"),
            Some(json!({ "name": name, "permissions": permissions })),
            201,
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }

    async fn assign(&self, project: &str, user: i64, role_id: i64) {
        request(
            &self.admin,
            "POST",
            &self.url(&format!("/api/projects/{project}/members")),
            Some(json!({ "user_id": user, "role_id": role_id })),
            200,
        )
        .await;
    }

    async fn assign_builtin(&self, project: &str, user: i64, role: &str) {
        request(
            &self.admin,
            "POST",
            &self.url(&format!("/api/projects/{project}/members")),
            Some(json!({ "user_id": user, "role": role })),
            200,
        )
        .await;
    }

    async fn protect(&self, env: &str, on: bool) {
        request(
            &self.admin,
            "POST",
            &self.url(&format!(
                "/api/projects/{}/environments/{env}/protected",
                self.project
            )),
            Some(json!({ "protected": on })),
            200,
        )
        .await;
    }

    async fn flag(&self, env: &str, key: &str) {
        request(
            &self.admin,
            "POST",
            &self.url(&format!("/api/environments/{env}/flags")),
            Some(flag(key)),
            200,
        )
        .await;
    }
}

fn flag(key: &str) -> Value {
    json!({ "key": key, "is_enabled": false, "rollout_percentage": 0, "rules": [] })
}

async fn status(client: &reqwest::Client, method: &str, url: &str, body: Option<Value>) -> u16 {
    let mut req = client
        .request(method.parse().unwrap(), url)
        .header("X-Checkgate-Request", "true");
    if let Some(body) = body {
        req = req.json(&body);
    }
    req.send().await.unwrap().status().as_u16()
}

async fn error_code(
    client: &reqwest::Client,
    method: &str,
    url: &str,
    body: Option<Value>,
) -> (u16, String) {
    let mut req = client
        .request(method.parse().unwrap(), url)
        .header("X-Checkgate-Request", "true");
    if let Some(body) = body {
        req = req.json(&body);
    }
    let r = req.send().await.unwrap();
    let s = r.status().as_u16();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    (s, v["code"].as_str().unwrap_or_default().to_string())
}

async fn mint(client: &reqwest::Client, server: &Server, scope: &str) -> reqwest::Client {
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
    bearer_client(&token)
}

async fn fixture(name: &str) -> Option<Fx> {
    let env = test_env()?;
    let db_url = env.fresh_database(name).await;
    let server = Server::spawn(&db_url, &env.redis_url, &[]).await;
    let (admin, _, _) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut envs = Vec::new();
    for slug in ["rbac-staging", "rbac-prod"] {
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
    let other_env = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{other_project}/environments")),
        Some(json!({ "name": "Other", "slug": "rbac-other" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let db = sqlx::PgPool::connect(&db_url).await.unwrap();
    Some(Fx {
        server,
        db_url,
        redis_url: env.redis_url,
        db,
        admin,
        project,
        staging: envs[0].clone(),
        prod: envs[1].clone(),
        other_project,
        other_env,
    })
}

#[tokio::test]
async fn custom_roles_grant_exactly_their_permissions() {
    let Some(fx) = fixture("cg_m3_custom_roles").await else {
        return;
    };
    let role = fx.role("Developer", &["flag.write", "segment.write"]).await;
    let (dev_id, dev) = fx.user("dev@acme.test").await;
    fx.assign(&fx.project, dev_id, role).await;
    let s = &fx.staging;

    // Granted.
    assert_eq!(
        status(
            &dev,
            "POST",
            &fx.url(&format!("/api/environments/{s}/flags")),
            Some(flag("dev-1"))
        )
        .await,
        200
    );
    assert_eq!(
        status(
            &dev,
            "POST",
            &fx.url(&format!("/api/environments/{s}/segments")),
            Some(json!({ "name": "S", "key": "dev-seg", "rules": [] }))
        )
        .await,
        200
    );
    assert_eq!(
        status(
            &dev,
            "GET",
            &fx.url(&format!("/api/environments/{s}/flags")),
            None
        )
        .await,
        200
    );
    // Not granted: every other permission, route by route.
    let denied: Vec<(&str, String, Option<Value>)> = vec![
        ("GET", format!("/api/environments/{s}/audit"), None),
        (
            "POST",
            format!("/api/environments/{s}/experiments"),
            Some(json!({ "name": "E", "key": "e1", "flag_key": "dev-1", "goal_event_key": "g" })),
        ),
        (
            "POST",
            format!("/api/environments/{s}/impressions"),
            Some(json!([{ "flag_key": "dev-1", "user_id": "u1", "value": "true" }])),
        ),
        (
            "POST",
            format!("/api/projects/{}/environments", fx.project),
            Some(json!({ "name": "X", "slug": "rbac-x" })),
        ),
        (
            "POST",
            format!("/api/projects/{}/keys", fx.project),
            Some(json!({ "name": "k", "environment_id": s })),
        ),
        (
            "POST",
            format!("/api/projects/{}/members", fx.project),
            Some(json!({ "user_id": dev_id, "role": "viewer" })),
        ),
        (
            "PATCH",
            format!("/api/projects/{}", fx.project),
            Some(json!({ "name": "Renamed" })),
        ),
        (
            "POST",
            format!("/api/environments/{s}/webhooks"),
            Some(json!({ "name": "w", "url": "http://127.0.0.1:9/hook" })),
        ),
    ];
    for (method, path, body) in denied {
        assert_eq!(
            status(&dev, method, &fx.url(&path), body).await,
            403,
            "{method} {path}"
        );
    }

    // An edit applies to the next request, on this and every instance.
    request(
        &fx.admin,
        "PATCH",
        &fx.url(&format!("/api/roles/{role}")),
        Some(json!({ "permissions": ["segment.write", "audit.read"] })),
        200,
    )
    .await;
    assert_eq!(
        status(
            &dev,
            "GET",
            &fx.url(&format!("/api/environments/{s}/audit")),
            None
        )
        .await,
        200
    );
    assert_eq!(
        status(
            &dev,
            "POST",
            &fx.url(&format!("/api/environments/{s}/flags")),
            Some(flag("dev-2"))
        )
        .await,
        403
    );

    // Membership answers carry the role.
    let members = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/projects/{}/members", fx.project)),
        None,
        200,
    )
    .await;
    let me = members
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["user_id"] == dev_id)
        .unwrap();
    assert_eq!(me["role"], "custom");
    assert_eq!(me["role_id"], role);
    assert_eq!(me["role_name"], "Developer");
    // And the project list carries the caller's permissions.
    let projects = request(&dev, "GET", &fx.url("/api/projects"), None, 200).await;
    assert_eq!(
        projects[0]["permissions"],
        json!(["project.read", "audit.read", "segment.write"])
    );
}

#[tokio::test]
async fn protected_environments_guard_every_write_path() {
    let Some(fx) = fixture("cg_m3_protected").await else {
        return;
    };
    let p = &fx.prod;
    let s = &fx.staging;
    fx.flag(p, "existing").await;
    fx.flag(s, "promotable").await;
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/environments/{p}/segments")),
        Some(json!({ "name": "S", "key": "prod-seg", "rules": [] })),
        200,
    )
    .await;
    let change = request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/environments/{p}/flags/existing/scheduled-changes"
        )),
        Some(json!({ "scheduled_at": "2099-01-01T00:00:00Z", "patch": { "description": "x" } })),
        200,
    )
    .await;
    fx.protect(p, true).await;

    let writer = fx.role("Writer", &["flag.write", "segment.write"]).await;
    let (w_id, w) = fx.user("writer@acme.test").await;
    fx.assign(&fx.project, w_id, writer).await;
    let releaser = fx
        .role("Releaser", &["flag.write_protected", "segment.write"])
        .await;
    let (r_id, r) = fx.user("releaser@acme.test").await;
    fx.assign(&fx.project, r_id, releaser).await;
    let (e_id, editor) = fx.user("editor@acme.test").await;
    fx.assign_builtin(&fx.project, e_id, "editor").await;

    let writes: Vec<(&str, String, Option<Value>)> = vec![
        (
            "POST",
            format!("/api/environments/{p}/flags"),
            Some(flag("new-in-prod")),
        ),
        (
            "PATCH",
            format!("/api/environments/{p}/flags/existing"),
            Some(json!({ "description": "d" })),
        ),
        (
            "POST",
            format!("/api/environments/{p}/flags/existing/archive"),
            None,
        ),
        (
            "POST",
            format!("/api/environments/{p}/flags/existing/scheduled-changes"),
            Some(
                json!({ "scheduled_at": "2099-01-01T00:00:00Z", "patch": { "description": "y" } }),
            ),
        ),
        (
            "POST",
            format!("/api/environments/{p}/segments"),
            Some(json!({ "name": "S", "key": "seg2", "rules": [] })),
        ),
        (
            "PATCH",
            format!("/api/environments/{p}/segments/prod-seg"),
            Some(json!({ "name": "R" })),
        ),
        (
            "POST",
            format!("/api/environments/{s}/flags/promotable/promote"),
            Some(json!({ "target_env_id": p })),
        ),
        (
            "DELETE",
            format!(
                "/api/environments/{p}/scheduled-changes/{}",
                change["id"].as_str().unwrap()
            ),
            None,
        ),
    ];
    for (method, path, body) in &writes {
        assert_eq!(
            status(&w, method, &fx.url(path), body.clone()).await,
            403,
            "writer {method} {path}"
        );
    }
    // The same writer still writes the unprotected environment.
    assert_eq!(
        status(
            &w,
            "POST",
            &fx.url(&format!("/api/environments/{s}/flags")),
            Some(flag("ok"))
        )
        .await,
        200
    );
    // flag.write_protected, and the built-in Editor (unchanged from v0.2.1), pass.
    for (who, client) in [("releaser", &r), ("editor", &editor)] {
        for (i, (method, path, body)) in writes.iter().enumerate() {
            // Two callers: give each its own key where the write creates one.
            let body = body.clone().map(|mut b| {
                if b.get("key").is_some() && !path.ends_with("scheduled-changes") {
                    b["key"] = json!(format!("{who}-{i}"));
                }
                b
            });
            let path = if path.contains("/scheduled-changes/") {
                let c = request(&fx.admin, "POST",
                    &fx.url(&format!("/api/environments/{p}/flags/existing/scheduled-changes")),
                    Some(json!({ "scheduled_at": "2099-01-01T00:00:00Z", "patch": { "description": "z" } })), 200).await;
                format!(
                    "/api/environments/{p}/scheduled-changes/{}",
                    c["id"].as_str().unwrap()
                )
            } else {
                path.clone()
            };
            let got = status(client, method, &fx.url(&path), body).await;
            assert!((200..300).contains(&got), "{who} {method} {path}: {got}");
        }
    }
    // Deleting a protected environment, or a project with one, is a protected write.
    let env_manager = fx
        .role("Env manager", &["environment.manage", "project.manage"])
        .await;
    let (m_id, m) = fx.user("envmgr@acme.test").await;
    fx.assign(&fx.project, m_id, env_manager).await;
    assert_eq!(
        status(
            &m,
            "DELETE",
            &fx.url(&format!("/api/projects/{}/environments/{p}", fx.project)),
            None
        )
        .await,
        403
    );
    assert_eq!(
        status(
            &m,
            "DELETE",
            &fx.url(&format!("/api/projects/{}", fx.project)),
            None
        )
        .await,
        403
    );
    // Protection was not applied by the upgrade: a new environment is unprotected.
    let envs = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/projects/{}/environments", fx.project)),
        None,
        200,
    )
    .await;
    for e in envs.as_array().unwrap() {
        assert_eq!(e["protected"], json!(e["id"] == json!(p)), "{e}");
    }
}

#[tokio::test]
async fn approvals_need_the_review_permissions_and_another_person() {
    let Some(fx) = fixture("cg_m3_approvals").await else {
        return;
    };
    let p = &fx.prod;
    fx.flag(p, "gated").await;
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/projects/{}/environments/{p}/require-approval",
            fx.project
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    fx.protect(p, true).await;

    let both = fx
        .role(
            "Release manager",
            &["flag.write_protected", "change.approve"],
        )
        .await;
    let approve_only = fx.role("Approver", &["change.approve"]).await;
    let (a_id, requester) = fx.user("requester@acme.test").await;
    let (b_id, approver) = fx.user("approver@acme.test").await;
    let (c_id, release) = fx.user("release@acme.test").await;
    fx.assign(&fx.project, a_id, both).await;
    fx.assign(&fx.project, b_id, approve_only).await;
    fx.assign(&fx.project, c_id, both).await;

    let cr = request(
        &requester,
        "PATCH",
        &fx.url(&format!("/api/environments/{p}/flags/gated")),
        Some(json!({ "description": "please" })),
        202,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let approve = fx.url(&format!(
        "/api/environments/{p}/change-requests/{cr}/approve"
    ));
    // change.approve without flag.write_protected: not in a protected environment.
    assert_eq!(status(&approver, "POST", &approve, None).await, 403);
    // The requester holds both, but is the requester (verified user id).
    assert_eq!(status(&requester, "POST", &approve, None).await, 403);
    // Another holder of both approves.
    assert_eq!(status(&release, "POST", &approve, None).await, 200);
}

#[tokio::test]
async fn grant_ceiling_self_change_and_cross_project() {
    let Some(fx) = fixture("cg_m3_ceiling").await else {
        return;
    };
    let mm_role = fx
        .role("Member manager", &["project.members.manage", "audit.read"])
        .await;
    let (mm_id, mm) = fx.user("mm@acme.test").await;
    fx.assign(&fx.project, mm_id, mm_role).await;
    let (x_id, _) = fx.user("x@acme.test").await;
    let (y_id, _) = fx.user("y@acme.test").await;
    fx.assign_builtin(&fx.project, y_id, "editor").await;
    let members = fx.url(&format!("/api/projects/{}/members", fx.project));

    // Within the ceiling: Viewer (project.read + audit.read).
    assert_eq!(
        status(
            &mm,
            "POST",
            &members,
            Some(json!({ "user_id": x_id, "role": "viewer" }))
        )
        .await,
        200
    );
    // Above it: Editor, Project admin, and the member manager's own role is fine.
    for role in ["editor", "admin"] {
        assert_eq!(
            error_code(
                &mm,
                "POST",
                &members,
                Some(json!({ "user_id": x_id, "role": role }))
            )
            .await,
            (403, "grant_ceiling".into()),
            "{role}"
        );
    }
    // Taking away a role above the ceiling is refused too (demoting or removing the editor).
    assert_eq!(
        error_code(
            &mm,
            "PATCH",
            &format!("{members}/{y_id}"),
            Some(json!({ "role": "viewer" }))
        )
        .await,
        (403, "grant_ceiling".into())
    );
    assert_eq!(
        status(&mm, "DELETE", &format!("{members}/{y_id}"), None).await,
        403
    );
    // No self-change, even downwards.
    assert_eq!(
        error_code(
            &mm,
            "PATCH",
            &format!("{members}/{mm_id}"),
            Some(json!({ "role": "viewer" }))
        )
        .await,
        (403, "self_change".into())
    );
    assert_eq!(
        status(&mm, "DELETE", &format!("{members}/{mm_id}"), None).await,
        403
    );
    // No access to another project.
    assert_eq!(
        status(
            &mm,
            "POST",
            &fx.url(&format!("/api/projects/{}/members", fx.other_project)),
            Some(json!({ "user_id": x_id, "role": "viewer" }))
        )
        .await,
        403
    );
    // A role edit cannot be used by its holder: roles are workspace-admin only.
    assert_eq!(
        status(
            &mm,
            "PATCH",
            &fx.url(&format!("/api/roles/{mm_role}")),
            Some(json!({ "permissions": ["flag.write"] }))
        )
        .await,
        403
    );
    // Unknown roles and both/neither selectors are refused.
    assert_eq!(
        status(
            &fx.admin,
            "POST",
            &members,
            Some(json!({ "user_id": x_id, "role": "owner" }))
        )
        .await,
        422
    );
    assert_eq!(
        status(
            &fx.admin,
            "POST",
            &members,
            Some(json!({ "user_id": x_id, "role_id": 999_999 }))
        )
        .await,
        422
    );
    assert_eq!(
        status(
            &fx.admin,
            "POST",
            &members,
            Some(json!({ "user_id": x_id }))
        )
        .await,
        422
    );

    // A built-in Project admin: can grant up to Project admin in its project, not elsewhere.
    let (pa_id, pa) = fx.user("pa@acme.test").await;
    fx.assign_builtin(&fx.project, pa_id, "admin").await;
    assert_eq!(
        status(
            &pa,
            "PATCH",
            &format!("{members}/{x_id}"),
            Some(json!({ "role": "admin" }))
        )
        .await,
        204
    );
    // Cross-project promotion: the target project decides.
    let s = &fx.staging;
    fx.flag(s, "cross").await;
    assert_eq!(
        status(
            &pa,
            "POST",
            &fx.url(&format!("/api/environments/{s}/flags/cross/promote")),
            Some(json!({ "target_env_id": fx.other_env }))
        )
        .await,
        403
    );
    // The picker of a project admin: candidates, not the user directory.
    assert_eq!(status(&pa, "GET", &fx.url("/api/users"), None).await, 403);
    let candidates = request(
        &pa,
        "GET",
        &fx.url(&format!("/api/projects/{}/member-candidates", fx.project)),
        None,
        200,
    )
    .await;
    assert!(
        candidates
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["id"] != pa_id && c["id"] != x_id)
    );
    assert_eq!(
        status(
            &pa,
            "GET",
            &fx.url(&format!(
                "/api/projects/{}/member-candidates",
                fx.other_project
            )),
            None
        )
        .await,
        403
    );
}

#[tokio::test]
async fn project_admins_never_reach_workspace_admin_surfaces() {
    let Some(fx) = fixture("cg_m3_pa_surfaces").await else {
        return;
    };
    let (pa_id, pa) = fx.user("pa@acme.test").await;
    fx.assign_builtin(&fx.project, pa_id, "admin").await;
    let (other_id, _) = fx.user("other@acme.test").await;
    let s = &fx.staging;
    // Delegated: environments, keys, members, the project.
    assert_eq!(
        status(
            &pa,
            "POST",
            &fx.url(&format!("/api/projects/{}/environments", fx.project)),
            Some(json!({ "name": "PA", "slug": "rbac-pa" }))
        )
        .await,
        200
    );
    assert_eq!(
        status(
            &pa,
            "POST",
            &fx.url(&format!("/api/projects/{}/keys", fx.project)),
            Some(json!({ "name": "pa-key", "environment_id": s }))
        )
        .await,
        200
    );
    assert_eq!(
        status(
            &pa,
            "PATCH",
            &fx.url(&format!("/api/projects/{}", fx.project)),
            Some(json!({ "name": "Web 2" }))
        )
        .await,
        200
    );
    // Not delegated (D-11 and workspace scope).
    let refused: Vec<(&str, String, Option<Value>)> = vec![
        (
            "POST",
            "/api/users".into(),
            Some(
                json!({ "name": "n", "email": "n@acme.test", "role": "admin", "password": ADMIN_PASSWORD }),
            ),
        ),
        (
            "PATCH",
            format!("/api/users/{other_id}"),
            Some(json!({ "role": "admin" })),
        ),
        (
            "PATCH",
            format!("/api/users/{pa_id}"),
            Some(json!({ "role": "admin" })),
        ),
        (
            "POST",
            "/api/roles".into(),
            Some(json!({ "name": "Mine", "permissions": [] })),
        ),
        (
            "POST",
            "/api/projects".into(),
            Some(json!({ "name": "New" })),
        ),
        (
            "POST",
            format!("/api/environments/{s}/webhooks"),
            Some(json!({ "name": "w", "url": "http://127.0.0.1:9/hook" })),
        ),
        (
            "POST",
            format!("/api/environments/{s}/integrations"),
            Some(
                json!({ "name": "c", "kind": "slack", "webhook_url": "https://hooks.slack.com/services/T/B/x" }),
            ),
        ),
        (
            "PUT",
            format!("/api/users/{other_id}/emergency-access"),
            Some(json!({ "enabled": true })),
        ),
        (
            "POST",
            format!("/api/users/{other_id}/sso-invites"),
            Some(json!({})),
        ),
        (
            "PUT",
            "/api/sso/policy".into(),
            Some(json!({ "mode": "optional" })),
        ),
        ("GET", "/api/roles/1/assignments".to_string(), None),
    ];
    for (method, path, body) in refused {
        assert_eq!(
            status(&pa, method, &fx.url(&path), body).await,
            403,
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn tokens_never_exceed_their_owner() {
    let Some(fx) = fixture("cg_m3_tokens").await else {
        return;
    };
    let (pa_id, pa) = fx.user("pa@acme.test").await;
    fx.assign_builtin(&fx.project, pa_id, "admin").await;
    let (x_id, _) = fx.user("x@acme.test").await;
    let members = fx.url(&format!("/api/projects/{}/members", fx.project));
    let body = Some(json!({ "user_id": x_id, "role": "viewer" }));
    let ro = mint(&pa, &fx.server, "read_only").await;
    let prop = mint(&pa, &fx.server, "propose").await;
    let rw = mint(&pa, &fx.server, "read_write").await;
    assert_eq!(status(&ro, "POST", &members, body.clone()).await, 403);
    assert_eq!(status(&prop, "POST", &members, body.clone()).await, 403);
    assert_eq!(status(&rw, "POST", &members, body.clone()).await, 200);
    // Roles and workspace roles need a session.
    let admin_rw = mint(&fx.admin, &fx.server, "read_write").await;
    assert_eq!(
        error_code(
            &admin_rw,
            "POST",
            &fx.url("/api/roles"),
            Some(json!({ "name": "T", "permissions": [] }))
        )
        .await,
        (403, "session_required".into())
    );
    assert_eq!(
        error_code(
            &admin_rw,
            "PATCH",
            &fx.url(&format!("/api/users/{x_id}")),
            Some(json!({ "role": "admin" }))
        )
        .await,
        (403, "session_required".into())
    );
    // The owner's demotion applies to the token at once.
    request(
        &fx.admin,
        "PATCH",
        &format!("{members}/{pa_id}"),
        Some(json!({ "role": "viewer" })),
        204,
    )
    .await;
    assert_eq!(
        status(&rw, "DELETE", &format!("{members}/{x_id}"), None).await,
        403
    );
    // Writes in a protected environment follow the owner's role too.
    fx.protect(&fx.prod, true).await;
    let writer = fx.role("Writer", &["flag.write"]).await;
    fx.assign(&fx.project, pa_id, writer).await;
    assert_eq!(
        status(
            &rw,
            "POST",
            &fx.url(&format!("/api/environments/{}/flags", fx.staging)),
            Some(flag("t1"))
        )
        .await,
        200
    );
    assert_eq!(
        status(
            &rw,
            "POST",
            &fx.url(&format!("/api/environments/{}/flags", fx.prod)),
            Some(flag("t2"))
        )
        .await,
        403
    );
}

#[tokio::test]
async fn environment_policy_changes_respect_the_ceiling_and_are_audited() {
    let Some(fx) = fixture("cg_m3_policy").await else {
        return;
    };
    let manager = fx.role("Env manager", &["environment.manage"]).await;
    let (m_id, m) = fx.user("m@acme.test").await;
    fx.assign(&fx.project, m_id, manager).await;
    let base = format!("/api/projects/{}/environments/{}", fx.project, fx.staging);
    let protect = fx.url(&format!("{base}/protected"));
    let approval = fx.url(&format!("{base}/require-approval"));
    // Tightening: allowed.
    assert_eq!(
        status(
            &m,
            "POST",
            &approval,
            Some(json!({ "require_approval": true }))
        )
        .await,
        200
    );
    // Loosening approval needs change.approve.
    assert_eq!(
        status(
            &m,
            "POST",
            &approval,
            Some(json!({ "require_approval": false }))
        )
        .await,
        403
    );
    assert_eq!(
        status(&m, "POST", &protect, Some(json!({ "protected": true }))).await,
        200
    );
    // Loosening protection, or changing approval while protected, needs flag.write_protected.
    assert_eq!(
        status(&m, "POST", &protect, Some(json!({ "protected": false }))).await,
        403
    );
    assert_eq!(
        status(
            &m,
            "POST",
            &approval,
            Some(json!({ "require_approval": true }))
        )
        .await,
        403
    );
    // A workspace admin may.
    assert_eq!(
        status(
            &fx.admin,
            "POST",
            &protect,
            Some(json!({ "protected": false }))
        )
        .await,
        200
    );
    // Another project: no access.
    assert_eq!(
        status(
            &m,
            "POST",
            &fx.url(&format!(
                "/api/projects/{}/environments/{}/protected",
                fx.other_project, fx.other_env
            )),
            Some(json!({ "protected": true }))
        )
        .await,
        403
    );
    // Malformed environment ids: 404, not 500 (S-12).
    assert_eq!(
        status(
            &fx.admin,
            "POST",
            &fx.url(&format!(
                "/api/projects/{}/environments/not-a-uuid/protected",
                fx.project
            )),
            Some(json!({ "protected": true }))
        )
        .await,
        404
    );
    assert_eq!(
        status(
            &fx.admin,
            "GET",
            &fx.url("/api/environments/not-a-uuid/flags"),
            None
        )
        .await,
        404
    );
    assert_eq!(
        status(
            &m,
            "GET",
            &fx.url("/api/environments/not-a-uuid/flags"),
            None
        )
        .await,
        403
    );

    let events: Vec<(String, Option<String>, Value)> = sqlx::query_as(
        "SELECT action, project_id::text, details FROM audit_events \
         WHERE action = 'env.policy.update' ORDER BY id",
    )
    .fetch_all(&fx.db)
    .await
    .unwrap();
    let settings: Vec<(String, bool, bool)> = events
        .iter()
        .map(|(_, project, d)| {
            assert_eq!(project.as_deref(), Some(fx.project.as_str()));
            (
                d["setting"].as_str().unwrap().to_string(),
                d["before"].as_bool().unwrap(),
                d["after"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        settings,
        vec![
            ("require_approval".into(), false, true),
            ("protected".into(), false, true),
            ("protected".into(), true, false),
        ]
    );
}

#[tokio::test]
async fn role_management_rules() {
    let Some(fx) = fixture("cg_m3_roles").await else {
        return;
    };
    let roles = fx.url("/api/roles");
    // Validation.
    for (body, code) in [
        (
            json!({ "name": "Bad", "permissions": ["flag.delete_everything"] }),
            422,
        ),
        (
            json!({ "name": "Bad", "permissions": ["webhook.manage"] }),
            422,
        ),
        (
            json!({ "name": "Bad", "permissions": ["workspace.users.manage"] }),
            422,
        ),
        (json!({ "name": "", "permissions": [] }), 422),
        (json!({ "name": "x".repeat(65), "permissions": [] }), 422),
        (json!({ "name": "Editor", "permissions": [] }), 409),
    ] {
        assert_eq!(
            status(&fx.admin, "POST", &roles, Some(body.clone())).await,
            code,
            "{body}"
        );
    }
    // project.read is always included.
    let r = request(
        &fx.admin,
        "POST",
        &roles,
        Some(json!({ "name": "Readers", "permissions": [] })),
        201,
    )
    .await;
    assert_eq!(r["permissions"], json!(["project.read"]));
    // Built-ins are immutable; duplicates of them are custom roles with the same permissions.
    let list = request(&fx.admin, "GET", &roles, None, 200).await;
    let editor = list
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == "editor")
        .unwrap()
        .clone();
    let eid = editor["id"].as_i64().unwrap();
    assert_eq!(
        error_code(
            &fx.admin,
            "PATCH",
            &fx.url(&format!("/api/roles/{eid}")),
            Some(json!({ "name": "Mine" }))
        )
        .await,
        (409, "builtin_role".into())
    );
    assert_eq!(
        error_code(
            &fx.admin,
            "DELETE",
            &fx.url(&format!("/api/roles/{eid}")),
            None
        )
        .await,
        (409, "builtin_role".into())
    );
    let copy = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/roles/{eid}/duplicate")),
        Some(json!({})),
        201,
    )
    .await;
    assert_eq!(copy["name"], "Copy of Editor");
    assert_eq!(copy["builtin"], false);
    assert_eq!(copy["permissions"], editor["permissions"]);
    // In use: cannot be deleted; usage is visible.
    let (u_id, _) = fx.user("u@acme.test").await;
    let cid = copy["id"].as_i64().unwrap();
    fx.assign(&fx.project, u_id, cid).await;
    let (code, _) = error_code(
        &fx.admin,
        "DELETE",
        &fx.url(&format!("/api/roles/{cid}")),
        None,
    )
    .await;
    assert_eq!(code, 409);
    let usage = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/roles/{cid}/assignments")),
        None,
        200,
    )
    .await;
    assert_eq!(usage[0]["user_id"], u_id);
    assert_eq!(usage[0]["project_id"], json!(fx.project));
    // Non-admins see roles (to pick one) but not their usage.
    let (_, viewer) = fx.user("v@acme.test").await;
    let seen = request(&viewer, "GET", &roles, None, 200).await;
    assert!(seen[0].get("assignments").is_none());
    // Unassigned: deleted.
    request(
        &fx.admin,
        "PATCH",
        &fx.url(&format!("/api/projects/{}/members/{u_id}", fx.project)),
        Some(json!({ "role": "viewer" })),
        204,
    )
    .await;
    request(
        &fx.admin,
        "DELETE",
        &fx.url(&format!("/api/roles/{cid}")),
        None,
        204,
    )
    .await;
    // At most 50 custom roles (one exists: "Readers").
    for i in 1..50 {
        request(
            &fx.admin,
            "POST",
            &roles,
            Some(json!({ "name": format!("R{i}"), "permissions": [] })),
            201,
        )
        .await;
    }
    assert_eq!(
        error_code(
            &fx.admin,
            "POST",
            &roles,
            Some(json!({ "name": "R50", "permissions": [] }))
        )
        .await,
        (409, "role_limit".into())
    );
    // Audited.
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT action FROM audit_events WHERE action LIKE 'admin.role.%' OR action LIKE 'project.member.%' ORDER BY 1",
    )
    .fetch_all(&fx.db)
    .await
    .unwrap();
    assert_eq!(
        actions,
        vec![
            "admin.role.create",
            "admin.role.delete",
            "project.member.add",
            "project.member.update"
        ]
    );
}

#[tokio::test]
async fn workspace_role_changes_are_guarded() {
    let Some(fx) = fixture("cg_m3_ws_roles").await else {
        return;
    };
    let (u_id, u) = fx.user("u@acme.test").await;
    let set = |id: i64| fx.url(&format!("/api/users/{id}"));
    // Promote (M5-3: an approved grant, here through the test helper;
    // credential_lifecycle.rs covers the approval itself): the user has
    // workspace scope at its next request.
    assert_eq!(status(&u, "GET", &fx.url("/api/users"), None).await, 403);
    grant_admin(&fx.db_url, u_id).await;
    assert_eq!(status(&u, "GET", &fx.url("/api/users"), None).await, 200);
    // Not for yourself; unknown roles refused.
    let me: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert_eq!(
        error_code(
            &fx.admin,
            "PATCH",
            &set(me),
            Some(json!({ "role": "viewer" }))
        )
        .await,
        (422, "self_change".into())
    );
    assert_eq!(
        status(
            &fx.admin,
            "PATCH",
            &set(u_id),
            Some(json!({ "role": "owner" }))
        )
        .await,
        422
    );
    // A stale sign-in is refused (recent authentication).
    sqlx::query("UPDATE user_sessions SET created_at = NOW() - interval '1 hour', reauthenticated_at = NULL")
        .execute(&fx.db).await.unwrap();
    assert_eq!(
        error_code(
            &fx.admin,
            "PATCH",
            &set(u_id),
            Some(json!({ "role": "viewer" }))
        )
        .await,
        (403, "reauthentication_required".into())
    );
    let admin = login(&fx.server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    // The last usable emergency administrator stays while single sign-on is required.
    let mut tx = fx.db.begin().await.unwrap();
    sqlx::query("SELECT set_config('checkgate.admin_grant', 'approved', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET emergency_access = (id = $1)")
        .bind(u_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // The admin's own session is a password one; only the policy row matters here.
    sqlx::query("UPDATE sso_policy SET mode = 'required', enforced_since = NOW()")
        .execute(&fx.db)
        .await
        .unwrap();
    assert_eq!(
        error_code(
            &admin,
            "PATCH",
            &set(u_id),
            Some(json!({ "role": "viewer" }))
        )
        .await,
        (409, "last_emergency_admin".into())
    );
    sqlx::query("UPDATE sso_policy SET mode = 'optional'")
        .execute(&fx.db)
        .await
        .unwrap();
    // Demotion: emergency access goes with it; audited.
    request(
        &admin,
        "PATCH",
        &set(u_id),
        Some(json!({ "role": "editor" })),
        200,
    )
    .await;
    let (role, emergency): (String, bool) =
        sqlx::query_as("SELECT role, emergency_access FROM users WHERE id = $1")
            .bind(u_id)
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!((role.as_str(), emergency), ("editor", false));
    assert_eq!(status(&u, "GET", &fx.url("/api/users"), None).await, 403);
    let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action = 'admin.user.role.update' AND outcome = 'success' AND target_id = $1")
        .bind(u_id.to_string()).fetch_one(&fx.db).await.unwrap();
    // The demotion (the promotion was a direct grant here; refused attempts
    // are recorded as `denied` since M8).
    assert_eq!(audited, 1);
}

/// A change committed while the request waits on a lock decides the request:
/// authorization is checked again at commit time.
#[tokio::test]
async fn concurrent_changes_are_checked_at_commit() {
    let Some(fx) = fixture("cg_m3_commit_checks").await else {
        return;
    };
    let mm_role = fx
        .role("Member manager", &["project.members.manage", "audit.read"])
        .await;
    let (mm_id, mm) = fx.user("mm@acme.test").await;
    fx.assign(&fx.project, mm_id, mm_role).await;
    let (x_id, _) = fx.user("x@acme.test").await;
    let viewer_role: i64 = sqlx::query_scalar("SELECT id FROM roles WHERE builtin_key = 'viewer'")
        .fetch_one(&fx.db)
        .await
        .unwrap();

    // 1. A demotion of the member manager in flight: its membership row is locked.
    let mut tx = fx.db.begin().await.unwrap();
    sqlx::query("UPDATE project_members SET role = 'viewer', role_id = $1 WHERE user_id = $2 AND project_id = $3::uuid")
        .bind(viewer_role).bind(mm_id).bind(&fx.project).execute(&mut *tx).await.unwrap();
    let url = fx.url(&format!("/api/projects/{}/members", fx.project));
    let pending = tokio::spawn({
        let mm = mm.clone();
        async move {
            status(
                &mm,
                "POST",
                &url,
                Some(json!({ "user_id": x_id, "role": "viewer" })),
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    tx.commit().await.unwrap();
    assert_eq!(
        pending.await.unwrap(),
        403,
        "the demotion committed first decides"
    );

    // 2. Protection set while a write waits on the environment lock.
    let writer = fx.role("Writer", &["flag.write"]).await;
    let (w_id, w) = fx.user("w@acme.test").await;
    fx.assign(&fx.project, w_id, writer).await;
    let mut tx = fx.db.begin().await.unwrap();
    sqlx::query("UPDATE environments SET protected = true WHERE id = $1::uuid")
        .bind(&fx.staging)
        .execute(&mut *tx)
        .await
        .unwrap();
    let url = fx.url(&format!("/api/environments/{}/flags", fx.staging));
    let pending = tokio::spawn({
        let w = w.clone();
        async move { status(&w, "POST", &url, Some(flag("raced"))).await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    tx.commit().await.unwrap();
    assert_eq!(
        pending.await.unwrap(),
        403,
        "the protection committed first decides"
    );
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM flags WHERE key = 'raced'")
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert_eq!(stored, 0);
}

/// Scheduled changes run with their author's permissions at run time (the
/// scheduler runs once at startup, so a restart triggers it).
#[tokio::test]
async fn scheduled_changes_recheck_their_author() {
    let Some(fx) = fixture("cg_m3_schedules").await else {
        return;
    };
    let s = fx.staging.clone();
    fx.flag(&s, "sched").await;
    let writer = fx.role("Writer", &["flag.write"]).await;
    let (w_id, w) = fx.user("w@acme.test").await;
    fx.assign(&fx.project, w_id, writer).await;
    let soon = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let id = request(
        &w,
        "POST",
        &fx.url(&format!(
            "/api/environments/{s}/flags/sched/scheduled-changes"
        )),
        Some(json!({ "scheduled_at": soon, "patch": { "description": "by writer" } })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    // A change scheduled before 0.3.0 has no author.
    sqlx::query(
        "INSERT INTO scheduled_changes (environment_id, flag_key, scheduled_at, patch) \
                 VALUES ($1::uuid, 'sched', NOW(), '{\"description\":\"legacy\"}')",
    )
    .bind(&s)
    .execute(&fx.db)
    .await
    .unwrap();
    // The environment becomes protected before they run.
    sqlx::query("UPDATE environments SET protected = true WHERE id = $1::uuid")
        .bind(&s)
        .execute(&fx.db)
        .await
        .unwrap();

    let Fx {
        server,
        db_url,
        redis_url,
        db,
        ..
    } = fx;
    let server = server.restart(&db_url, &redis_url, &[]).await;
    let mut held = Vec::new();
    for _ in 0..40 {
        held = sqlx::query_as::<_, (Option<String>, bool)>(
            "SELECT last_error, executed_at IS NOT NULL FROM scheduled_changes WHERE flag_key = 'sched' ORDER BY created_at",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        if held.iter().all(|(e, _)| e.is_some()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(held.len(), 2);
    for (error, executed) in &held {
        assert!(!executed);
        assert!(
            error.as_deref().is_some_and(|e| e.starts_with("403")),
            "{error:?}"
        );
    }
    // Unprotected again: the author's change runs; the authorless one in an
    // unprotected environment runs too (as before 0.3.0).
    sqlx::query("UPDATE environments SET protected = false WHERE id = $1::uuid")
        .bind(&s)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE scheduled_changes SET last_attempt_at = NULL")
        .execute(&db)
        .await
        .unwrap();
    let _server = server.restart(&db_url, &redis_url, &[]).await;
    let mut done = 0;
    for _ in 0..40 {
        done = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM scheduled_changes WHERE executed_at IS NOT NULL",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        if done == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(done, 2, "{id}");
}

/// Review findings F1, F2, F3, F7: destroying an environment needs what
/// writing it needs; delegated administration is audited; tokens cannot hand
/// out administration roles; the member picker is for the dashboard.
#[tokio::test]
async fn delegated_administration_cannot_bypass_controls() {
    let Some(fx) = fixture("cg_m3_review").await else {
        return;
    };
    let s = &fx.staging;
    // An approval-gated environment.
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/projects/{}/environments/{s}/require-approval",
            fx.project
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    // F1: environment and project management alone cannot destroy flags.
    let manager = fx
        .role(
            "Manager",
            &["environment.manage", "project.manage", "flag.write"],
        )
        .await;
    let (m_id, m) = fx.user("m@acme.test").await;
    fx.assign(&fx.project, m_id, manager).await;
    let env_url = fx.url(&format!("/api/projects/{}/environments/{s}", fx.project));
    assert_eq!(
        status(&m, "DELETE", &env_url, None).await,
        403,
        "approval environment, no change.approve"
    );
    assert_eq!(
        status(
            &m,
            "DELETE",
            &fx.url(&format!("/api/projects/{}", fx.project)),
            None
        )
        .await,
        403
    );
    // With change.approve it may.
    request(&fx.admin, "PATCH", &fx.url(&format!("/api/roles/{manager}")),
        Some(json!({ "permissions": ["environment.manage", "project.manage", "flag.write", "change.approve"] })), 200).await;
    assert_eq!(status(&m, "DELETE", &env_url, None).await, 204);

    // F2: delegated administration is audited with its project.
    let created = request(
        &m,
        "POST",
        &fx.url(&format!("/api/projects/{}/environments", fx.project)),
        Some(json!({ "name": "New", "slug": "rbac-new" })),
        200,
    )
    .await;
    let (pa_id, pa) = fx.user("pa@acme.test").await;
    fx.assign_builtin(&fx.project, pa_id, "admin").await;
    let key = request(
        &pa,
        "POST",
        &fx.url(&format!("/api/projects/{}/keys", fx.project)),
        Some(json!({ "name": "k", "environment_id": created["id"] })),
        200,
    )
    .await;
    request(
        &pa,
        "DELETE",
        &fx.url(&format!("/api/projects/{}/keys/{}", fx.project, key["id"])),
        None,
        204,
    )
    .await;
    request(
        &pa,
        "PATCH",
        &fx.url(&format!("/api/projects/{}", fx.project)),
        Some(json!({ "name": "Renamed" })),
        200,
    )
    .await;
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_events WHERE project_id = $1::uuid \
           AND action IN ('env.create','env.delete','sdk_key.create','sdk_key.revoke','project.rename') \
         ORDER BY id",
    )
    .bind(&fx.project)
    .fetch_all(&fx.db)
    .await
    .unwrap();
    assert_eq!(
        actions,
        vec![
            // The fixture's two environments, then this test's changes.
            "env.create",
            "env.create",
            "env.delete",
            "env.create",
            "sdk_key.create",
            "sdk_key.revoke",
            "project.rename"
        ]
    );
    let secret_logged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE details::text LIKE '%' || $1 || '%'",
    )
    .bind(key["key"].as_str().unwrap())
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(secret_logged, 0, "the SDK key value is never audited");

    // F3: a token cannot give or take away an administration role.
    let (x_id, _) = fx.user("x@acme.test").await;
    let rw = mint(&pa, &fx.server, "read_write").await;
    let members = fx.url(&format!("/api/projects/{}/members", fx.project));
    assert_eq!(
        status(
            &rw,
            "POST",
            &members,
            Some(json!({ "user_id": x_id, "role": "viewer" }))
        )
        .await,
        200
    );
    assert_eq!(
        error_code(
            &rw,
            "PATCH",
            &format!("{members}/{x_id}"),
            Some(json!({ "role": "admin" }))
        )
        .await,
        (403, "session_required".into())
    );
    assert_eq!(
        status(
            &pa,
            "PATCH",
            &format!("{members}/{x_id}"),
            Some(json!({ "role": "admin" }))
        )
        .await,
        204
    );
    assert_eq!(
        error_code(&rw, "DELETE", &format!("{members}/{x_id}"), None).await,
        (403, "session_required".into())
    );
    // F7: the member picker is not for tokens.
    assert_eq!(
        status(
            &rw,
            "GET",
            &fx.url(&format!("/api/projects/{}/member-candidates", fx.project)),
            None
        )
        .await,
        403
    );
}

/// M3-F (review F12): the project list, streams and SDK health decide
/// readability the way every other read does (`project.read` of the
/// membership's role). A membership whose custom role lost `project.read`
/// (only possible by writing the database) lists, streams and shows nothing.
#[tokio::test]
async fn membership_reads_need_project_read_everywhere() {
    let Some(env) = test_env() else {
        return;
    };
    let db_url = env.fresh_database("cg_m3f_reads").await;
    let db = sqlx::PgPool::connect(&db_url).await.unwrap();
    let server = Server::spawn(&db_url, &env.redis_url, &[]).await;
    let (admin, sdk_key, prod) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let role = request(
        &admin,
        "POST",
        &server.url("/api/roles"),
        Some(json!({ "name": "Auditor", "permissions": ["audit.read"] })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let user = request(
        &admin,
        "POST",
        &server.url("/api/users"),
        Some(
            json!({ "name": "R", "email": "reader@acme.test", "role": "viewer",
                     "password": ADMIN_PASSWORD }),
        ),
        200,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/members")),
        Some(json!({ "user_id": user, "role_id": role })),
        200,
    )
    .await;
    let reader = login(&server, "reader@acme.test", ADMIN_PASSWORD).await;
    // An SDK stream gives the health view something to show.
    let sdk_stream = bearer_client(&sdk_key)
        .get(server.url("/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(sdk_stream.status(), 200);
    let health = || async {
        request(
            &reader,
            "GET",
            &server.url("/api/health/environments"),
            None,
            200,
        )
        .await
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while health().await.as_array().unwrap().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "SDK stream never registered"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(health().await[0]["environment_id"], prod.as_str());
    let projects = request(&reader, "GET", &server.url("/api/projects"), None, 200).await;
    assert_eq!(projects.as_array().unwrap().len(), 1);
    let stream = reader.get(server.url("/stream")).send().await.unwrap();
    assert_eq!(stream.status(), 200);
    drop(stream);

    sqlx::query("UPDATE roles SET permissions = ARRAY['audit.read'] WHERE id = $1")
        .bind(role)
        .execute(&db)
        .await
        .unwrap();

    let projects = request(&reader, "GET", &server.url("/api/projects"), None, 200).await;
    assert_eq!(
        projects,
        json!([]),
        "the project list agrees with env_access"
    );
    assert_eq!(
        reader
            .get(server.url("/stream"))
            .send()
            .await
            .unwrap()
            .status(),
        403,
        "no readable project: no stream"
    );
    assert_eq!(health().await, json!([]), "SDK health shows nothing");
    assert_eq!(
        status(
            &reader,
            "GET",
            &server.url(&format!("/api/environments/{prod}/flags")),
            None
        )
        .await,
        403
    );
    drop(sdk_stream);
}

/// M3-F (independent review): flag and segment writes, and custom-role
/// edits, re-read the caller's permissions under lock before they commit. A
/// demotion that commits while the write is in flight decides it; before,
/// these writes used permissions read before their transaction.
#[tokio::test]
async fn writes_in_flight_recheck_permissions_at_commit() {
    let Some(fx) = fixture("cg_m3f_inflight").await else {
        return;
    };
    let viewer_role: i64 = sqlx::query_scalar("SELECT id FROM roles WHERE builtin_key = 'viewer'")
        .fetch_one(&fx.db)
        .await
        .unwrap();
    let s = fx.staging.clone();
    fx.flag(&s, "inflight").await;

    // A demotion holds the membership row while each write is sent; it
    // commits after the write has passed its entry check.
    async fn race(
        fx: &Fx,
        lock_sql: &str,
        bind: i64,
        client: &reqwest::Client,
        method: &'static str,
        url: String,
        body: Value,
    ) -> u16 {
        let mut tx = fx.db.begin().await.unwrap();
        sqlx::query(lock_sql)
            .bind(bind)
            .execute(&mut *tx)
            .await
            .unwrap();
        let pending = tokio::spawn({
            let client = client.clone();
            async move { status(&client, method, &url, Some(body)).await }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        tx.commit().await.unwrap();
        pending.await.unwrap()
    }
    let demote = format!(
        "UPDATE project_members SET role = 'viewer', role_id = {viewer_role} \
         WHERE user_id = $1"
    );

    // 1. Flag patch by an editor being demoted.
    let (e_id, e) = fx.user("e@acme.test").await;
    fx.assign_builtin(&fx.project, e_id, "editor").await;
    let code = race(
        &fx,
        &demote,
        e_id,
        &e,
        "PATCH",
        fx.url(&format!("/api/environments/{s}/flags/inflight")),
        json!({ "description": "after demotion" }),
    )
    .await;
    assert_eq!(code, 403, "the demotion committed first decides the patch");
    let description: Option<String> = sqlx::query_scalar(
        "SELECT data->>'description' FROM flags WHERE key = 'inflight' AND environment_id = $1::uuid",
    )
    .bind(&s)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_ne!(description.as_deref(), Some("after demotion"));

    // 2. Segment create by a segment writer being demoted.
    let seg_role = fx.role("Segment writer", &["segment.write"]).await;
    let (g_id, g) = fx.user("g@acme.test").await;
    fx.assign(&fx.project, g_id, seg_role).await;
    let code = race(
        &fx,
        &demote,
        g_id,
        &g,
        "POST",
        fx.url(&format!("/api/environments/{s}/segments")),
        json!({ "key": "raced-segment", "name": "Raced", "rules": [] }),
    )
    .await;
    assert_eq!(
        code, 403,
        "the demotion committed first decides the segment write"
    );

    // 3. A custom-role edit by a workspace admin being demoted.
    let target = fx.role("Narrow", &["audit.read"]).await;
    // M5-3: a second administrator comes from an approved grant (helper).
    let a2 = request(
        &fx.admin,
        "POST",
        &fx.url("/api/users"),
        Some(
            json!({ "name": "A2", "email": "a2@acme.test", "role": "viewer",
                     "password": ADMIN_PASSWORD }),
        ),
        200,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    grant_admin(&fx.db_url, a2).await;
    let a2_client = login(&fx.server, "a2@acme.test", ADMIN_PASSWORD).await;
    let code = race(
        &fx,
        "UPDATE users SET role = 'editor' WHERE id = $1",
        a2,
        &a2_client,
        "PATCH",
        fx.url(&format!("/api/roles/{target}")),
        json!({ "permissions": ["audit.read", "flag.write", "project.manage"] }),
    )
    .await;
    assert_eq!(code, 403, "a demoted admin cannot widen a role");
    let stored: Vec<String> = sqlx::query_scalar("SELECT permissions FROM roles WHERE id = $1")
        .bind(target)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert!(!stored.iter().any(|p| p == "project.manage"), "{stored:?}");
}
