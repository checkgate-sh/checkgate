#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Identity by user id, not by email (v0.3.0 M1.0, finding S-02).
//!
//! Before M1.0 the server compared email strings to decide who owns a change
//! request, who may approve it, which tokens are yours and which projects you
//! see. These tests pin the new rule: the immutable `users.id` decides, and
//! an email address is only ever a display snapshot (or an extra refusal).
//!
//! v0.2.1 has no API that changes an email address; single sign-on (M1b)
//! will. The tests simulate that with SQL, the way an IdP-driven rename will
//! land in the `users` row.
//!
//! Run against v0.2.1 (`CHECKGATE_TEST_SERVER_BIN`), the tests marked
//! "v0.2.1:" fail: that is the S-02 behaviour they guard against.

mod common;

use common::*;
use serde_json::json;

const PASSWORD: &str = "identity-password-1";

struct Fx {
    server: Server,
    db: sqlx::PgPool,
    admin: reqwest::Client,
    project: String,
    /// Requires approval.
    prod: String,
    /// Does not.
    staging: String,
}

async fn fixture(name: &str) -> Option<Fx> {
    let env = test_env()?;
    let url = env.fresh_database(name).await;
    let server = Server::spawn(&url, &env.redis_url, &[]).await;
    let (admin, _key, prod) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let staging = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/environments")),
        Some(json!({ "name": "Staging", "slug": "staging-identity" })),
        200,
    )
    .await["id"]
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    Some(Fx {
        server,
        db,
        admin,
        project,
        prod,
        staging,
    })
}

impl Fx {
    fn url(&self, path: &str) -> String {
        self.server.url(path)
    }

    /// Creates a project editor and returns their id.
    async fn editor(&self, email: &str) -> i64 {
        let id = request(
            &self.admin,
            "POST",
            &self.url("/api/users"),
            Some(json!({ "name": email, "email": email, "role": "viewer", "password": PASSWORD })),
            200,
        )
        .await["id"]
            .as_i64()
            .unwrap();
        request(
            &self.admin,
            "POST",
            &self.url(&format!("/api/projects/{}/members", self.project)),
            Some(json!({ "user_id": id, "role": "editor" })),
            200,
        )
        .await;
        id
    }

    async fn login(&self, email: &str) -> reqwest::Client {
        login(&self.server, email, PASSWORD).await
    }

    async fn delete_user(&self, id: i64) {
        request(
            &self.admin,
            "DELETE",
            &self.url(&format!("/api/users/{id}")),
            None,
            204,
        )
        .await;
    }

    async fn flag(&self, env: &str, key: &str) {
        request(
            &self.admin,
            "POST",
            &self.url(&format!("/api/environments/{env}/flags")),
            Some(json!({ "key": key, "is_enabled": false, "rollout_percentage": 0, "rules": [] })),
            200,
        )
        .await;
    }

    /// `client` proposes a change to `key` in Production; returns the request id.
    async fn propose(&self, client: &reqwest::Client, key: &str) -> i64 {
        request(
            client,
            "PATCH",
            &self.url(&format!("/api/environments/{}/flags/{key}", self.prod)),
            Some(json!({ "description": "proposed" })),
            202,
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }

    fn cr_url(&self, id: i64, action: &str) -> String {
        self.url(&format!(
            "/api/environments/{}/change-requests/{id}{action}",
            self.prod
        ))
    }

    async fn status(&self, client: &reqwest::Client, method: &str, url: &str) -> u16 {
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

    async fn ids(&self, cr: i64) -> (Option<i64>, Option<i64>) {
        sqlx::query_as(
            "SELECT requested_by_user_id, reviewed_by_user_id FROM change_requests WHERE id = $1",
        )
        .bind(cr)
        .fetch_one(&self.db)
        .await
        .unwrap()
    }

    /// Makes accounts look an hour old, as the accounts of a running
    /// workspace are (migration 031 resolves an address only to an account at
    /// least five minutes older than the row).
    async fn backdate(&self, emails: &[&str]) {
        sqlx::query(
            "UPDATE users SET created_at = created_at - interval '1 hour' WHERE email = ANY($1)",
        )
        .bind(emails)
        .execute(&self.db)
        .await
        .unwrap();
    }

    /// What a single sign-on rename will do: the account keeps its id and
    /// gets a new address.
    async fn rename(&self, id: i64, email: &str) {
        sqlx::query("UPDATE users SET email = $1 WHERE id = $2")
            .bind(email)
            .bind(id)
            .execute(&self.db)
            .await
            .unwrap();
    }
}

/// v0.2.1: the new account inherited the old one's pending request — it could
/// withdraw it as its own.
#[tokio::test]
async fn recreated_account_does_not_inherit_requests() {
    let Some(fx) = fixture("cg_identity_recreated").await else {
        return;
    };
    let old_id = fx.editor("dana@acme.test").await;
    fx.flag(&fx.prod, "checkout").await;
    let old = fx.login("dana@acme.test").await;
    let cr = fx.propose(&old, "checkout").await;
    assert_eq!(fx.ids(cr).await, (Some(old_id), None));

    // The account is deleted and a new one gets the same address (before
    // 0.3.0 the only way to change a role; with SSO, address reassignment).
    fx.delete_user(old_id).await;
    let new_id = fx.editor("dana@acme.test").await;
    assert_ne!(new_id, old_id);
    let new = fx.login("dana@acme.test").await;

    // Not theirs to withdraw.
    assert_eq!(fx.status(&new, "DELETE", &fx.cr_url(cr, "")).await, 404);
    // Not theirs to approve either: deleting the account withdrew it (M8),
    // so it is no longer pending for anyone.
    assert_eq!(
        fx.status(&new, "POST", &fx.cr_url(cr, "/approve")).await,
        409
    );
    let status: String = sqlx::query_scalar("SELECT status FROM change_requests WHERE id = $1")
        .bind(cr)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert_eq!(status, "rejected");

    // History still names the original requester, by snapshot and by id;
    // the reviewer of record is the administrator whose deletion withdrew it.
    let list = request(
        &fx.admin,
        "GET",
        &fx.url(&format!(
            "/api/environments/{}/change-requests?status=rejected",
            fx.prod
        )),
        None,
        200,
    )
    .await;
    assert_eq!(list[0]["requested_by"], "dana@acme.test");
    let (requester, reviewer) = fx.ids(cr).await;
    assert_eq!(requester, Some(old_id));
    assert!(reviewer.is_some_and(|r| r != new_id && r != old_id));

    // Nobody can approve it any more, not even a different reviewer (M8:
    // a deleted account's pending work is withdrawn, as a disabled one's).
    fx.editor("rui@acme.test").await;
    let reviewer = fx.login("rui@acme.test").await;
    assert_eq!(
        fx.status(&reviewer, "POST", &fx.cr_url(cr, "/approve"))
            .await,
        409
    );
}

/// v0.2.1: after an address change the requester could approve their own
/// request (the stored address no longer matched), and could no longer
/// withdraw it.
#[tokio::test]
async fn address_change_does_not_bypass_self_approval() {
    let Some(fx) = fixture("cg_identity_rename").await else {
        return;
    };
    let id = fx.editor("ana@acme.test").await;
    fx.flag(&fx.prod, "pricing").await;
    fx.flag(&fx.prod, "banner").await;
    let ana = fx.login("ana@acme.test").await;
    let first = fx.propose(&ana, "pricing").await;
    let second = fx.propose(&ana, "banner").await;

    fx.rename(id, "ana.silva@acme.test").await;

    // The session re-reads the account by id: same person, new address.
    let me = request(&ana, "GET", &fx.url("/api/auth/me"), None, 200).await;
    assert_eq!(me["email"], "ana.silva@acme.test");
    assert_eq!(
        fx.status(&ana, "POST", &fx.cr_url(first, "/approve")).await,
        403
    );
    // A token of the same account is the same person too.
    let token = request(
        &ana,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "ci", "scope": "read_write" })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let ana_pat = bearer_client(&token);
    assert_eq!(
        fx.status(&ana_pat, "POST", &fx.cr_url(first, "/approve"))
            .await,
        403
    );
    // Still theirs to withdraw.
    assert_eq!(fx.status(&ana, "DELETE", &fx.cr_url(second, "")).await, 204);

    // Somebody who now holds the old address is refused too (fail closed),
    // though they are a different account.
    fx.editor("ana@acme.test").await;
    let holder = fx.login("ana@acme.test").await;
    assert_eq!(
        fx.status(&holder, "POST", &fx.cr_url(first, "/approve"))
            .await,
        403
    );
    assert_eq!(
        fx.status(&holder, "DELETE", &fx.cr_url(first, "")).await,
        404
    );
}

#[tokio::test]
async fn nobody_approves_their_own_request() {
    let Some(fx) = fixture("cg_identity_self_approval").await else {
        return;
    };
    let id = fx.editor("eli@acme.test").await;
    fx.flag(&fx.prod, "search").await;
    let eli = fx.login("eli@acme.test").await;
    let mut tokens = Vec::new();
    for scope in ["read_write", "propose"] {
        let token = request(
            &eli,
            "POST",
            &fx.url("/api/tokens"),
            Some(json!({ "name": scope, "scope": scope })),
            200,
        )
        .await["token"]
            .as_str()
            .unwrap()
            .to_string();
        tokens.push(bearer_client(&token));
    }
    // Proposed through the propose token, approved by the same person
    // through every credential they hold: always refused (the session and
    // the read_write token by the identity check; the propose token already
    // by its scope).
    let cr = fx.propose(&tokens[1], "search").await;
    assert_eq!(fx.ids(cr).await.0, Some(id));
    for client in [&eli, &tokens[0], &tokens[1]] {
        assert_eq!(
            fx.status(client, "POST", &fx.cr_url(cr, "/approve")).await,
            403
        );
    }
    // Workspace admins are not exempt: the setup admin proposes, then tries.
    fx.flag(&fx.prod, "admin-flag").await;
    let admin_cr = fx.propose(&fx.admin, "admin-flag").await;
    assert_eq!(
        fx.status(&fx.admin, "POST", &fx.cr_url(admin_cr, "/approve"))
            .await,
        403
    );
    // The request is still pending and applies once someone else approves.
    assert_eq!(
        fx.status(&eli, "POST", &fx.cr_url(admin_cr, "/approve"))
            .await,
        200
    );
    let (requested, reviewed) = fx.ids(admin_cr).await;
    assert_eq!(reviewed, Some(id));
    assert_ne!(requested, Some(id));
}

#[tokio::test]
async fn tokens_stay_bound_to_their_account() {
    let Some(fx) = fixture("cg_identity_tokens").await else {
        return;
    };
    let id = fx.editor("tom@acme.test").await;
    let tom = fx.login("tom@acme.test").await;
    let created = request(
        &tom,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "deploy", "scope": "read_only" })),
        200,
    )
    .await;
    let token_id = created["id"].as_i64().unwrap();
    let tom_pat = bearer_client(created["token"].as_str().unwrap());

    // Tom's address moves; a new account takes the old one.
    fx.rename(id, "thomas@acme.test").await;
    fx.editor("tom@acme.test").await;
    let newcomer = fx.login("tom@acme.test").await;

    let theirs = request(&newcomer, "GET", &fx.url("/api/tokens"), None, 200).await;
    assert_eq!(theirs, json!([]), "the newcomer sees none of Tom's tokens");
    assert_eq!(
        fx.status(
            &newcomer,
            "DELETE",
            &fx.url(&format!("/api/tokens/{token_id}"))
        )
        .await,
        404
    );
    // Tom's token still works, still lists as Tom's, and acts as Tom.
    let mine = request(&tom_pat, "GET", &fx.url("/api/tokens"), None, 200).await;
    assert_eq!(mine[0]["id"], token_id);
    let me = request(&tom_pat, "GET", &fx.url("/api/projects"), None, 200).await;
    assert_eq!(me.as_array().unwrap().len(), 1, "Tom's project");
    assert_eq!(
        fx.status(&tom, "DELETE", &fx.url(&format!("/api/tokens/{token_id}")))
            .await,
        204
    );

    // Deleting the account removes its tokens (unchanged since v0.2.0).
    let other = fx.editor("zoe@acme.test").await;
    let zoe = fx.login("zoe@acme.test").await;
    let zoe_token = request(
        &zoe,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "z", "scope": "read_only" })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    fx.delete_user(other).await;
    fx.editor("zoe@acme.test").await;
    assert_eq!(
        fx.status(&bearer_client(&zoe_token), "GET", &fx.url("/api/tokens"))
            .await,
        401
    );
}

/// Membership follows the account id: a renamed member keeps their projects,
/// and whoever takes their old address gets none of them.
#[tokio::test]
async fn project_access_follows_the_account() {
    let Some(fx) = fixture("cg_identity_membership").await else {
        return;
    };
    let id = fx.editor("max@acme.test").await;
    let max = fx.login("max@acme.test").await;
    fx.rename(id, "maxim@acme.test").await;
    fx.editor_without_membership("max@acme.test").await;
    let newcomer = fx.login("max@acme.test").await;

    let projects = request(&max, "GET", &fx.url("/api/projects"), None, 200).await;
    assert_eq!(projects.as_array().unwrap().len(), 1);
    assert_eq!(
        request(&newcomer, "GET", &fx.url("/api/projects"), None, 200).await,
        json!([])
    );
    for path in [
        format!("/api/projects/{}", fx.project),
        format!("/api/projects/{}/environments", fx.project),
        format!("/api/projects/{}/keys", fx.project),
        format!("/api/environments/{}/flags", fx.staging),
    ] {
        assert_eq!(fx.status(&max, "GET", &fx.url(&path)).await, 200, "{path}");
        assert_eq!(
            fx.status(&newcomer, "GET", &fx.url(&path)).await,
            403,
            "{path}"
        );
    }
}

impl Fx {
    async fn editor_without_membership(&self, email: &str) -> i64 {
        request(
            &self.admin,
            "POST",
            &self.url("/api/users"),
            Some(json!({ "name": email, "email": email, "role": "viewer", "password": PASSWORD })),
            200,
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }
}

#[tokio::test]
async fn self_delete_is_refused_by_id() {
    let Some(fx) = fixture("cg_identity_self_delete").await else {
        return;
    };
    let my_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    fx.rename(my_id, "renamed-admin@acme.test").await;
    assert_eq!(
        fx.status(&fx.admin, "DELETE", &fx.url(&format!("/api/users/{my_id}")))
            .await,
        422
    );
}

/// Audit rows keep naming their actor, by id and snapshot, after the account
/// is deleted — and never the next holder of the address.
#[tokio::test]
async fn audit_attribution_survives_deletion() {
    let Some(fx) = fixture("cg_identity_audit").await else {
        return;
    };
    let id = fx.editor("lee@acme.test").await;
    fx.flag(&fx.staging, "nav").await;
    let lee = fx.login("lee@acme.test").await;
    request(
        &lee,
        "PATCH",
        &fx.url(&format!("/api/environments/{}/flags/nav", fx.staging)),
        Some(json!({ "description": "by lee" })),
        200,
    )
    .await;
    fx.delete_user(id).await;
    let successor = fx.editor("lee@acme.test").await;
    let lee2 = fx.login("lee@acme.test").await;
    request(
        &lee2,
        "PATCH",
        &fx.url(&format!("/api/environments/{}/flags/nav", fx.staging)),
        Some(json!({ "description": "by the successor" })),
        200,
    )
    .await;

    let rows: Vec<(Option<String>, Option<i64>, String)> = sqlx::query_as(
        "SELECT actor_email, actor_user_id, action FROM flag_audit_log \
         WHERE flag_key = 'nav' ORDER BY id",
    )
    .fetch_all(&fx.db)
    .await
    .unwrap();
    let setup_admin: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (Some(ADMIN_EMAIL.into()), Some(setup_admin), "CREATE".into()),
            (Some("lee@acme.test".into()), Some(id), "UPDATE".into()),
            (
                Some("lee@acme.test".into()),
                Some(successor),
                "UPDATE".into()
            ),
        ]
    );
    // The audit API still shows the snapshot of the deleted account.
    let audit = request(
        &fx.admin,
        "GET",
        &fx.url(&format!(
            "/api/environments/{}/audit?flag_key=nav",
            fx.staging
        )),
        None,
        200,
    )
    .await;
    let actors: Vec<&str> = audit
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["actor_email"].as_str().unwrap())
        .collect();
    assert_eq!(actors, ["lee@acme.test", "lee@acme.test", ADMIN_EMAIL]);
}

/// Rows written by an older binary during a rolling upgrade carry only an
/// address; the migration's trigger names the account at write time, guarded
/// the same way as the backfill (the account must be at least five minutes
/// older than the row), and never re-resolves the requester later.
#[tokio::test]
async fn rows_written_by_older_binaries_get_ids_at_write_time() {
    let Some(fx) = fixture("cg_identity_trigger").await else {
        return;
    };
    let id = fx.editor("old@acme.test").await;
    let reviewer = fx.editor("rev@acme.test").await;
    fx.backdate(&["old@acme.test", "rev@acme.test"]).await;
    let insert = |by: &'static str, created_at: Option<&'static str>| {
        let prod = fx.prod.clone();
        let db = fx.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO change_requests (environment_id, flag_key, patch, requested_by, created_at) \
                 VALUES ($1::uuid, 'k', '{}', $2, COALESCE($3::timestamptz, NOW())) RETURNING id",
            )
            .bind(prod)
            .bind(by)
            .bind(created_at)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    // What 0.2.1 writes: the address only.
    let cr = insert("old@acme.test", None).await;
    assert_eq!(fx.ids(cr).await, (Some(id), None));
    // A request older than the account holding its address is never theirs.
    let stale = insert("old@acme.test", Some("2001-01-01T00:00:00Z")).await;
    assert_eq!(fx.ids(stale).await, (None, None));
    // Unknown address.
    let ghost = insert("ghost@acme.test", None).await;
    assert_eq!(fx.ids(ghost).await, (None, None));
    // An account younger than the margin: left unresolved (fails closed).
    fx.editor("fresh@acme.test").await;
    let fresh = insert("fresh@acme.test", None).await;
    assert_eq!(fx.ids(fresh).await, (None, None));

    // What 0.2.1 writes on approval: the reviewer's address only.
    sqlx::query(
        "UPDATE change_requests SET status = 'approved', reviewed_by = 'rev@acme.test', \
         reviewed_at = NOW() WHERE id = $1",
    )
    .bind(cr)
    .execute(&fx.db)
    .await
    .unwrap();
    assert_eq!(fx.ids(cr).await, (Some(id), Some(reviewer)));

    // The address moves to a new account. A later review fires the trigger:
    // the reviewer is resolved (they acted just now), the requester never is.
    fx.delete_user(id).await;
    let newcomer = fx.editor("old@acme.test").await;
    fx.backdate(&["old@acme.test"]).await;
    sqlx::query(
        "UPDATE change_requests SET status = 'rejected', reviewed_by = 'old@acme.test', \
         reviewed_at = NOW() WHERE id = $1",
    )
    .bind(stale)
    .execute(&fx.db)
    .await
    .unwrap();
    assert_eq!(fx.ids(stale).await, (None, Some(newcomer)));
    // The approved row keeps naming the deleted account.
    assert_eq!(fx.ids(cr).await, (Some(id), Some(reviewer)));

    // What the current binary writes is never touched by the trigger.
    fx.flag(&fx.prod, "own").await;
    let rev = fx.login("rev@acme.test").await;
    let own = fx.propose(&rev, "own").await;
    assert_eq!(fx.ids(own).await, (Some(reviewer), None));
}

/// A request whose requester is unknown cannot be approved by anyone (the
/// requester could be the reviewer); it can be rejected or cancelled.
#[tokio::test]
async fn ownerless_requests_cannot_be_approved() {
    let Some(fx) = fixture("cg_identity_ownerless").await else {
        return;
    };
    fx.editor("rui@acme.test").await;
    fx.flag(&fx.prod, "legacy").await;
    // As migration 031 leaves a request of a deleted account: no id.
    let insert = |key: &'static str| {
        let prod = fx.prod.clone();
        let db = fx.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO change_requests (environment_id, flag_key, patch, requested_by) \
                 VALUES ($1::uuid, $2, '{\"description\":\"x\"}', 'gone@acme.test') RETURNING id",
            )
            .bind(prod)
            .bind(key)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    let first = insert("legacy").await;
    let second = insert("legacy").await;
    assert_eq!(fx.ids(first).await, (None, None));
    let rui = fx.login("rui@acme.test").await;
    for client in [&rui, &fx.admin] {
        assert_eq!(
            fx.status(client, "POST", &fx.cr_url(first, "/approve"))
                .await,
            403
        );
    }
    assert_eq!(fx.status(&rui, "DELETE", &fx.cr_url(first, "")).await, 404);
    assert_eq!(
        fx.status(&rui, "POST", &fx.cr_url(first, "/reject")).await,
        204
    );
    assert_eq!(
        fx.status(&fx.admin, "DELETE", &fx.cr_url(second, "")).await,
        204
    );
}
