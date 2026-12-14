#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Identity provider group mapping and just-in-time provisioning (v0.3.0
//! M4), the real server against the in-process mock provider.
//!
//! - Mapped claim values put a person in Checkgate groups at sign-in, and
//!   every sign-in replaces those memberships (removals included). Manual
//!   memberships and direct roles are never touched.
//! - Missing, invalid, incomplete (overage) claims: no external membership
//!   at all (fail closed).
//! - An ID token older than one already applied, or issued before an
//!   administrator removed memberships, changes nothing.
//! - External memberships expire without a new sign-in, for personal access
//!   tokens too.
//! - Mappings are per provider (no collision between providers); deleting
//!   one, disabling the provider or changing its claims removes what it
//!   gave at once.
//! - Emergency administrators are never synchronized.
//! - Just-in-time accounts: off by default; admitted by claim value only;
//!   never linked to an existing account by email; one account under
//!   concurrent first sign-ins; a disabled account is not recreated.
//! - Mapping and provisioning changes need a recent sign-in, and are
//!   audited with every synchronization that changed something.

mod common;
#[path = "common/mock_idp.rs"]
mod mock_idp;

use common::{ADMIN_EMAIL, ADMIN_PASSWORD, Server, complete_setup, request, test_env};
use mock_idp::{CLIENT_ID, CLIENT_SECRET, MockIdp, PUBLIC_URL, browser, sign_in};
use serde_json::{Value, json};

const SECRET_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

fn sso_env() -> Vec<(&'static str, Option<&'static str>)> {
    vec![
        ("OIDC_ALLOW_INSECURE_HTTP", Some("true")),
        ("CHECKGATE_PUBLIC_URL", Some(PUBLIC_URL)),
        ("CHECKGATE_SECRET_KEY", Some(SECRET_KEY)),
        ("RATE_LIMIT_AUTH_PER_MINUTE", Some("10000")),
        ("RATE_LIMIT_API_PER_MINUTE", Some("100000")),
    ]
}

struct World {
    server: Server,
    admin: reqwest::Client,
    idp: MockIdp,
    provider_id: i64,
    db: sqlx::PgPool,
    project: String,
    env: String,
    /// Group "Engineering", Editor in `project`, mapped from `groups` =
    /// "/eng".
    eng: i64,
}

impl World {
    fn url(&self, path: &str) -> String {
        self.server.url(path)
    }

    fn flags(&self) -> String {
        self.url(&format!("/api/environments/{}/flags", self.env))
    }

    async fn provisioning(&self, body: Value) -> (u16, Value) {
        send(
            &self.admin,
            "PUT",
            &self.url(&format!(
                "/api/identity-providers/{}/provisioning",
                self.provider_id
            )),
            Some(body),
        )
        .await
    }

    async fn map(&self, provider: i64, claim: &str, value: &str, group: i64) -> (u16, Value) {
        send(
            &self.admin,
            "POST",
            &self.url(&format!(
                "/api/identity-providers/{provider}/group-mappings"
            )),
            Some(json!({ "claim": claim, "value": value, "group_id": group })),
        )
        .await
    }

    /// Signs the mock's current subject in, with `groups` in the ID token
    /// (`Value::Null` removes the claim).
    async fn sign_in_with(&self, groups: Value) -> (reqwest::Client, Option<String>) {
        self.idp.set(|k| {
            k.claims.insert("groups".into(), groups);
        });
        let b = browser();
        let landing = sign_in(&b, &self.server.base, "mock").await;
        (b, landing.error())
    }

    async fn user_id(&self, email: &str) -> Option<i64> {
        sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
            .bind(email)
            .fetch_optional(&self.db)
            .await
            .unwrap()
    }

    async fn external(&self, user: i64) -> Vec<i64> {
        sqlx::query_scalar(
            "SELECT group_id FROM group_members WHERE user_id = $1 AND provider_id IS NOT NULL \
             AND expires_at > NOW() ORDER BY group_id",
        )
        .bind(user)
        .fetch_all(&self.db)
        .await
        .unwrap()
    }

    async fn sync_status(&self, user: i64) -> String {
        sqlx::query_scalar(
            "SELECT status FROM idp_group_sync WHERE user_id = $1 AND provider_id = $2",
        )
        .bind(user)
        .bind(self.provider_id)
        .fetch_one(&self.db)
        .await
        .unwrap()
    }
}

async fn send(b: &reqwest::Client, method: &str, url: &str, body: Option<Value>) -> (u16, Value) {
    let mut req = b
        .request(method.parse().unwrap(), url)
        .header("X-Checkgate-Request", "true");
    if let Some(body) = body {
        req = req.json(&body);
    }
    let r = req.send().await.unwrap();
    let s = r.status().as_u16();
    (s, r.json().await.unwrap_or(Value::Null))
}

async fn status(b: &reqwest::Client, method: &str, url: &str, body: Option<Value>) -> u16 {
    send(b, method, url, body).await.0
}

fn flag(key: &str) -> Value {
    json!({ "key": key, "is_enabled": false, "rollout_percentage": 0, "rules": [] })
}

async fn password_browser(server: &Server, email: &str, password: &str) -> reqwest::Client {
    let b = browser();
    request(
        &b,
        "POST",
        &server.url("/api/auth/login"),
        Some(json!({ "email": email, "password": password })),
        200,
    )
    .await;
    b
}

/// A workspace with a generic provider reading `groups`, a project
/// environment, and group "Engineering" (Editor there) mapped from "/eng".
/// Just-in-time accounts are on, admitted by "/checkgate".
async fn world(name: &str) -> Option<World> {
    let env = test_env()?;
    let db_url = env.fresh_database(name).await;
    let idp = MockIdp::start("/realms/m4").await;
    let issuer = idp.issuer();
    let mut vars = sso_env();
    vars.push(("OIDC_PRIVATE_ENDPOINT_ISSUERS", Some(issuer.as_str())));
    let server = Server::spawn(&db_url, &env.redis_url, &vars).await;
    complete_setup(&server).await;
    let admin = password_browser(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let created = request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(json!({
            "slug": "mock", "display_name": "Mock IdP", "issuer": idp.issuer(),
            "client_id": CLIENT_ID, "client_secret": CLIENT_SECRET,
            "signing_algs": ["ES256"], "enabled": true, "groups_claim": "groups",
        })),
        201,
    )
    .await;
    let provider_id = created["id"].as_i64().unwrap();
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let env_id = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/environments")),
        Some(json!({ "name": "m4", "slug": "m4" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let eng = request(
        &admin,
        "POST",
        &server.url("/api/groups"),
        Some(json!({ "name": "Engineering" })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        status(
            &admin,
            "PUT",
            &server.url(&format!("/api/projects/{project}/groups/{eng}")),
            Some(json!({ "role": "editor" }))
        )
        .await,
        204
    );
    let db = sqlx::PgPool::connect(&db_url).await.unwrap();
    let w = World {
        server,
        admin,
        idp,
        provider_id,
        db,
        project,
        env: env_id,
        eng,
    };
    let (s, body) = w.map(provider_id, "groups", "/eng", eng).await;
    assert_eq!(s, 201, "{body}");
    let (s, body) = w
        .provisioning(json!({ "jit_mode": "claim", "jit_values": ["/checkgate"],
                              "group_grant_hours": 24 }))
        .await;
    assert_eq!(s, 200, "{body}");
    Some(w)
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn sign_in_reconciles_mapped_groups_and_fails_closed() {
    let Some(w) = world("cg_m4_oidc_sync").await else {
        return;
    };
    // First sign-in: admitted, provisioned, in Engineering (Editor).
    let (alice, err) = w.sign_in_with(json!(["/checkgate", "/eng"])).await;
    assert_eq!(err, None);
    let alice_id = w.user_id("alice@idp.test").await.expect("account created");
    assert_eq!(w.external(alice_id).await, vec![w.eng]);
    assert_eq!(
        status(&alice, "POST", &w.flags(), Some(flag("a1"))).await,
        200
    );
    // A token sees the same, while the membership lasts.
    let token = request(
        &alice,
        "POST",
        &w.url("/api/tokens"),
        Some(json!({ "name": "ci", "scope": "read_write" })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let pat = common::bearer_client(&token);
    assert_eq!(status(&pat, "GET", &w.flags(), None).await, 200);

    // A manual membership in another group survives every sync.
    let ops: i64 = request(
        &w.admin,
        "POST",
        &w.url("/api/groups"),
        Some(json!({ "name": "Ops" })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        status(
            &w.admin,
            "POST",
            &w.url(&format!("/api/groups/{ops}/members")),
            Some(json!({ "user_id": alice_id }))
        )
        .await,
        204
    );

    // Removed from /eng at the provider: removed at the next sign-in.
    let (_, err) = w.sign_in_with(json!(["/checkgate"])).await;
    assert_eq!(err, None);
    assert!(w.external(alice_id).await.is_empty());
    assert_eq!(status(&pat, "GET", &w.flags(), None).await, 403);
    assert_eq!(w.sync_status(alice_id).await, "ok");

    // Back in: restored.
    w.sign_in_with(json!(["/checkgate", "/eng"])).await;
    assert_eq!(w.external(alice_id).await, vec![w.eng]);

    // Fail closed: overage marker, wrong type, missing claim. Each removes
    // every external membership; sign-in itself still works.
    for (groups, extra, expected) in [
        (
            json!(["/eng"]),
            Some(("_claim_names", json!({ "groups": "src1" }))),
            "ok",
        ),
        (json!("not-a-list-but-a-string"), None, "ok"),
        (json!(42), None, "claim_invalid"),
        (Value::Null, None, "claim_absent"),
        (
            json!((0..201).map(|i| format!("/g{i}")).collect::<Vec<_>>()),
            None,
            "claim_incomplete",
        ),
    ] {
        // Restore first, so each case starts with the membership.
        w.idp.set(|k| {
            k.claims.remove("_claim_names");
        });
        w.sign_in_with(json!(["/eng"])).await;
        assert_eq!(w.external(alice_id).await, vec![w.eng]);
        if let Some((name, value)) = extra {
            w.idp.set(|k| {
                k.claims.insert(name.into(), value);
            });
        }
        let (_, err) = w.sign_in_with(groups.clone()).await;
        assert_eq!(err, None, "sign-in proceeds without external groups");
        let status_now = w.sync_status(alice_id).await;
        if expected == "ok" {
            // `_claim_names` only marks overage for Entra ID; a single
            // string is a one-value list. Both are complete for a generic
            // provider: "/eng" kept or dropped by value.
            assert_eq!(status_now, "ok", "{groups}");
        } else {
            assert_eq!(status_now, expected, "{groups}");
            assert!(w.external(alice_id).await.is_empty(), "{groups}");
        }
    }
    w.idp.set(|k| {
        k.claims.remove("_claim_names");
    });
    // Manual membership untouched throughout.
    let manual: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM group_members WHERE user_id = $1 AND provider_id IS NULL",
    )
    .bind(alice_id)
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(manual, 1);

    // Expiry: no new sign-in, no access (the token included).
    w.sign_in_with(json!(["/eng"])).await;
    assert_eq!(status(&pat, "GET", &w.flags(), None).await, 200);
    sqlx::query("UPDATE group_members SET expires_at = NOW() - interval '1 second' WHERE provider_id IS NOT NULL")
        .execute(&w.db)
        .await
        .unwrap();
    assert_eq!(status(&pat, "GET", &w.flags(), None).await, 403);

    // Audited: provisioning and the syncs that changed something.
    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_events ORDER BY id")
        .fetch_all(&w.db)
        .await
        .unwrap();
    for a in [
        "auth.sso.provision",
        "auth.sso.group_sync",
        "admin.idp.group_mapping.create",
        "admin.idp.provisioning.update",
    ] {
        assert!(actions.iter().any(|x| x == a), "{a}");
    }
    // The provider page explains it.
    let view = request(
        &w.admin,
        "GET",
        &w.url(&format!(
            "/api/identity-providers/{}/provisioning",
            w.provider_id
        )),
        None,
        200,
    )
    .await;
    assert_eq!(view["jit_mode"], "claim");
    assert_eq!(view["mappings"][0]["value"], "/eng");
    assert!(!view["recent"].as_array().unwrap().is_empty());
}

/// Starts a sign-in (the transaction begins now) without finishing it.
async fn begin(w: &World) -> (reqwest::Client, String, u64) {
    let b = browser();
    let r = b
        .get(w.url("/api/auth/oidc/mock/start?return_to=/flags"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 303);
    let to = r.headers()["location"].to_str().unwrap().to_string();
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    (b, to, started)
}

#[tokio::test]
async fn stale_tokens_never_restore_removed_memberships() {
    let Some(w) = world("cg_m4_oidc_stale").await else {
        return;
    };
    w.sign_in_with(json!(["/checkgate", "/eng"])).await;
    let alice_id = w.user_id("alice@idp.test").await.unwrap();
    assert_eq!(w.external(alice_id).await, vec![w.eng]);

    // A sign-in starts; meanwhile an administrator removes the external
    // memberships; then it completes with a token issued when it started.
    let (b, authorize, started) = begin(&w).await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let (s, _) = send(
        &w.admin,
        "DELETE",
        &w.url(&format!("/api/users/{alice_id}/external-groups")),
        None,
    )
    .await;
    assert_eq!(s, 200);
    w.idp.set(|k| {
        k.claims.insert("iat".into(), json!(started));
        k.claims
            .insert("groups".into(), json!(["/checkgate", "/eng"]));
    });
    let landing = mock_idp::finish(&b, &w.server.base, &authorize).await;
    assert_eq!(landing.error(), None, "the sign-in itself succeeds");
    assert!(w.external(alice_id).await.is_empty(), "nothing restored");
    assert_eq!(w.sync_status(alice_id).await, "stale_token");

    // A newer sign-in applies.
    w.idp.set(|k| {
        k.claims.remove("iat");
    });
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    w.sign_in_with(json!(["/eng"])).await;
    assert_eq!(w.external(alice_id).await, vec![w.eng]);

    // Two sign-ins in flight: the older token, completing last, never
    // undoes the newer one.
    let (old_b, old_authorize, old_started) = begin(&w).await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    w.sign_in_with(json!(["/eng"])).await;
    w.idp.set(|k| {
        k.claims.insert("iat".into(), json!(old_started));
        k.claims.insert("groups".into(), json!([]));
    });
    let landing = mock_idp::finish(&old_b, &w.server.base, &old_authorize).await;
    assert_eq!(landing.error(), None);
    assert_eq!(w.external(alice_id).await, vec![w.eng]);
    assert_eq!(w.sync_status(alice_id).await, "stale_token");
}

#[tokio::test]
async fn mappings_are_per_provider_and_changes_revoke_at_once() {
    let Some(w) = world("cg_m4_oidc_mappings").await else {
        return;
    };
    // A second provider with a group of its own, mapped from the same value.
    let idp2 = MockIdp::start("/realms/other").await;
    // (The server allows private endpoints for the first issuer only; the
    // second is only configured, never signed in through.)
    let p2 = request(
        &w.admin,
        "POST",
        &w.url("/api/identity-providers"),
        Some(json!({
            "slug": "other", "display_name": "Other", "issuer": idp2.issuer(),
            "client_id": CLIENT_ID, "client_secret": CLIENT_SECRET,
            "signing_algs": ["ES256"], "enabled": false, "groups_claim": "groups",
        })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let admins_group: i64 = request(
        &w.admin,
        "POST",
        &w.url("/api/groups"),
        Some(json!({ "name": "Other admins" })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        status(
            &w.admin,
            "PUT",
            &w.url(&format!(
                "/api/projects/{}/groups/{admins_group}",
                w.project
            )),
            Some(json!({ "role": "admin" }))
        )
        .await,
        204
    );
    let (s, _) = w.map(p2, "groups", "/eng", admins_group).await;
    assert_eq!(s, 201);
    // "/eng" from the first provider gives Engineering only.
    w.sign_in_with(json!(["/checkgate", "/eng"])).await;
    let alice_id = w.user_id("alice@idp.test").await.unwrap();
    assert_eq!(w.external(alice_id).await, vec![w.eng]);

    // Validation: a claim the provider does not read; a duplicate.
    let (s, body) = w.map(w.provider_id, "roles", "x", w.eng).await;
    assert_eq!(
        (s, body["code"].as_str()),
        (422, Some("claim_not_configured"))
    );
    let (s, body) = w.map(w.provider_id, "groups", "/eng", w.eng).await;
    assert_eq!((s, body["code"].as_str()), (409, Some("mapping_exists")));
    let (s, _) = w.map(w.provider_id, "email", "a@b", w.eng).await;
    assert_eq!(s, 422);

    // Deleting the mapping ends the membership now.
    let view = request(
        &w.admin,
        "GET",
        &w.url(&format!(
            "/api/identity-providers/{}/provisioning",
            w.provider_id
        )),
        None,
        200,
    )
    .await;
    let mapping = view["mappings"][0]["id"].as_i64().unwrap();
    assert_eq!(
        status(
            &w.admin,
            "DELETE",
            &w.url(&format!(
                "/api/identity-providers/{}/group-mappings/{mapping}",
                w.provider_id
            )),
            None
        )
        .await,
        204
    );
    assert!(w.external(alice_id).await.is_empty());

    // Re-mapped and signed in; changing the provider's group claim ends it.
    w.map(w.provider_id, "groups", "/eng", w.eng).await;
    w.sign_in_with(json!(["/eng"])).await;
    assert_eq!(w.external(alice_id).await, vec![w.eng]);
    let (s, body) = send(
        &w.admin,
        "PATCH",
        &w.url(&format!("/api/identity-providers/{}", w.provider_id)),
        Some(json!({ "groups_claim": "teams" })),
    )
    .await;
    assert_eq!(s, 200, "{body}");
    assert!(w.external(alice_id).await.is_empty());
    // Disabling the provider: the same.
    send(
        &w.admin,
        "PATCH",
        &w.url(&format!("/api/identity-providers/{}", w.provider_id)),
        Some(json!({ "groups_claim": "groups" })),
    )
    .await;
    w.sign_in_with(json!(["/eng"])).await;
    assert_eq!(w.external(alice_id).await, vec![w.eng]);
    send(
        &w.admin,
        "PATCH",
        &w.url(&format!("/api/identity-providers/{}", w.provider_id)),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert!(w.external(alice_id).await.is_empty());

    // Mapping changes need a recent sign-in, never a token.
    sqlx::query(
        "UPDATE user_sessions SET created_at = NOW() - interval '1 hour', reauthenticated_at = NULL",
    )
    .execute(&w.db)
    .await
    .unwrap();
    let (s, body) = w.map(w.provider_id, "groups", "/x", w.eng).await;
    assert_eq!(
        (s, body["code"].as_str()),
        (403, Some("reauthentication_required"))
    );
    idp2.stop();
}

#[tokio::test]
async fn emergency_administrators_are_never_synchronized() {
    let Some(w) = world("cg_m4_oidc_emergency").await else {
        return;
    };
    // The setup admin links the mock identity, has emergency access, and
    // signs in with mapped groups: nothing is written for them.
    let admin_id = w.user_id(ADMIN_EMAIL).await.unwrap();
    // An approved grant (M5-3: the database refuses an unapproved one).
    let mut tx = w.db.begin().await.unwrap();
    sqlx::query("SELECT set_config('checkgate.admin_grant', 'approved', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET emergency_access = true WHERE id = $1")
        .bind(admin_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    sqlx::query(
        "INSERT INTO user_identities (user_id, provider_id, issuer, subject) VALUES ($1, $2, $3, 'alice-sub')",
    )
    .bind(admin_id)
    .bind(w.provider_id)
    .bind(w.idp.issuer())
    .execute(&w.db)
    .await
    .unwrap();
    let (_, err) = w.sign_in_with(json!(["/eng"])).await;
    assert_eq!(err, None);
    assert!(w.external(admin_id).await.is_empty());
    assert_eq!(w.sync_status(admin_id).await, "skipped_emergency");
    // No account was provisioned for the identity either.
    assert_eq!(w.user_id("alice@idp.test").await, None);
}

#[tokio::test]
async fn just_in_time_accounts_follow_the_admission_rules() {
    let Some(w) = world("cg_m4_oidc_jit").await else {
        return;
    };
    // Not admitted: no account, a plain reason for the administrator.
    w.idp.set(|k| {
        k.sub = "nobody-sub".into();
        k.email = Some("nobody@idp.test".into());
    });
    let (_, err) = w.sign_in_with(json!(["/eng"])).await;
    assert_eq!(err.as_deref(), Some("not_linked"));
    assert_eq!(w.user_id("nobody@idp.test").await, None);
    let reason: String = sqlx::query_scalar(
        "SELECT details->>'reason' FROM audit_events WHERE action = 'auth.sso.provision' \
         AND outcome = 'denied' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(reason, "jit_not_admitted");

    // Never linked to an existing account by email.
    request(
        &w.admin,
        "POST",
        &w.url("/api/users"),
        Some(
            json!({ "email": "dana@idp.test", "name": "Dana", "password": "danapassword1",
                     "role": "viewer" }),
        ),
        200,
    )
    .await;
    w.idp.set(|k| {
        k.sub = "dana-sub".into();
        k.email = Some("dana@idp.test".into());
    });
    let (_, err) = w.sign_in_with(json!(["/checkgate"])).await;
    assert_eq!(err.as_deref(), Some("not_linked"));
    let linked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM user_identities WHERE subject = 'dana-sub'")
            .fetch_one(&w.db)
            .await
            .unwrap();
    assert_eq!(linked, 0);

    // Concurrent first sign-ins of one identity: one account.
    w.idp.set(|k| {
        k.sub = "erin-sub".into();
        k.email = Some("erin@idp.test".into());
        k.claims.insert("groups".into(), json!(["/checkgate"]));
    });
    let base = w.server.base.clone();
    let runs: Vec<_> = (0..6)
        .map(|_| {
            let base = base.clone();
            tokio::spawn(async move {
                let b = browser();
                sign_in(&b, &base, "mock").await.error()
            })
        })
        .collect();
    for r in runs {
        assert_eq!(r.await.unwrap(), None);
    }
    let erins: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE email = 'erin@idp.test'")
        .fetch_one(&w.db)
        .await
        .unwrap();
    assert_eq!(erins, 1);
    let erin_id = w.user_id("erin@idp.test").await.unwrap();
    // A provisioned account has no password and no project access of its own.
    let (role, hash): (String, Option<String>) =
        sqlx::query_as("SELECT role, password_hash FROM users WHERE id = $1")
            .bind(erin_id)
            .fetch_one(&w.db)
            .await
            .unwrap();
    assert_eq!((role.as_str(), hash), ("viewer", None));
    let direct: i64 = sqlx::query_scalar("SELECT count(*) FROM project_members WHERE user_id = $1")
        .bind(erin_id)
        .fetch_one(&w.db)
        .await
        .unwrap();
    assert_eq!(direct, 0);

    // Disabled: refused, and never recreated or reactivated.
    request(
        &w.admin,
        "POST",
        &w.url(&format!("/api/users/{erin_id}/disable")),
        None,
        200,
    )
    .await;
    let (_, err) = w.sign_in_with(json!(["/checkgate"])).await;
    assert_eq!(err.as_deref(), Some("account_disabled"));
    let (erins, disabled): (i64, bool) = sqlx::query_as(
        "SELECT count(*), bool_and(disabled_at IS NOT NULL) FROM users WHERE email = 'erin@idp.test'",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!((erins, disabled), (1, true));

    // Off: nobody new.
    let (s, _) = w
        .provisioning(json!({ "jit_mode": "off", "group_grant_hours": 24 }))
        .await;
    assert_eq!(s, 200);
    w.idp.set(|k| {
        k.sub = "fred-sub".into();
        k.email = Some("fred@idp.test".into());
    });
    let (_, err) = w.sign_in_with(json!(["/checkgate"])).await;
    assert_eq!(err.as_deref(), Some("not_linked"));
    assert_eq!(w.user_id("fred@idp.test").await, None);

    // Settings validation: claim mode needs values; tenant mode needs a
    // tenant-restricted preset; bounded hours.
    for (body, code) in [
        (
            json!({ "jit_mode": "claim", "group_grant_hours": 24 }),
            "values_required",
        ),
        (
            json!({ "jit_mode": "tenant", "group_grant_hours": 24 }),
            "tenant_required",
        ),
        (
            json!({ "jit_mode": "off", "group_grant_hours": 0 }),
            "invalid_hours",
        ),
        (
            json!({ "jit_mode": "off", "group_grant_hours": 721 }),
            "invalid_hours",
        ),
    ] {
        let (s, out) = w.provisioning(body.clone()).await;
        assert_eq!((s, out["code"].as_str()), (422, Some(code)), "{body}");
    }
}
