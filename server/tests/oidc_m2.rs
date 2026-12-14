#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Single sign-on presets, enforcement and emergency access (v0.3.0 M2).
//!
//! The real server binary against the in-process mock provider shaped as
//! each preset (Entra ID tenant issuer and `tid`/`oid`, Google `hd` and the
//! scheme-less issuer, Okta's custom authorization server and `/userinfo`),
//! plus: identity rebinding refused, configuration changes during a sign-in,
//! enforcement and recovery, the personal access token limits (D-10), link
//! invites, re-authentication, session rotation, concurrent policy changes on
//! two instances, provider disable racing sign-ins, and the end-to-end
//! callback deadline (G9).
//!
//! Needs `CHECKGATE_TEST_DATABASE_URL` and `CHECKGATE_TEST_REDIS_URL`. The
//! legacy-cookie case also needs `CHECKGATE_BASELINE_SERVER_BIN` (v0.2.1).

mod common;
#[path = "common/mock_idp.rs"]
mod mock_idp;

use std::time::{Duration, Instant};

use common::{
    ADMIN_EMAIL, ADMIN_PASSWORD, SERVER_BIN, Server, baseline_server_bin, complete_setup,
    grant_admin_with, request, test_env,
};
use mock_idp::{
    CLIENT_ID, CLIENT_SECRET, Key, MockIdp, PUBLIC_URL, Signing, browser, finish, sign_in,
};
use serde_json::{Value, json};

const SECRET_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const TID: &str = "11111111-2222-3333-4444-555555555555";
const OID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const BOB: &str = "bob@acme.test";
const BOB_PASSWORD: &str = "bobpassword123";

fn sso_env() -> Vec<(&'static str, Option<&'static str>)> {
    vec![
        ("OIDC_ALLOW_INSECURE_HTTP", Some("true")),
        ("CHECKGATE_PUBLIC_URL", Some(PUBLIC_URL)),
        ("CHECKGATE_SECRET_KEY", Some(SECRET_KEY)),
        ("RATE_LIMIT_AUTH_PER_MINUTE", Some("10000")),
        ("RATE_LIMIT_API_PER_MINUTE", Some("100000")),
        // M5-3: these tests start from a single administrator who gives
        // emergency access (to themselves, or to the administrators they
        // add): the operator's bootstrap path. Two-person grants are tested
        // in credential_lifecycle.rs.
        ("CHECKGATE_ADMIN_BOOTSTRAP", Some("allow")),
    ]
}

struct World {
    server: Server,
    /// The setup session (a recent password sign-in).
    admin: reqwest::Client,
    idp: MockIdp,
    provider_id: i64,
    db_url: String,
    redis_url: String,
}

/// A server, a set-up workspace and one provider created with `body`
/// (merged over the defaults below).
async fn world(name: &str, issuer_path: &str, body: Value) -> Option<World> {
    let env = test_env()?;
    let db_url = env.fresh_database(name).await;
    let idp = MockIdp::start(issuer_path).await;
    // SaaS presets reach public addresses only; the simulated provider on
    // loopback is the operator's explicit exception.
    let issuer = idp.issuer();
    let mut vars = sso_env();
    vars.push(("OIDC_PRIVATE_ENDPOINT_ISSUERS", Some(issuer.as_str())));
    let server = Server::spawn(&db_url, &env.redis_url, &vars).await;
    complete_setup(&server).await;
    let admin = password_browser(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let mut provider = json!({
        "slug": "mock", "display_name": "Mock IdP", "issuer": idp.issuer(),
        "client_id": CLIENT_ID, "client_secret": CLIENT_SECRET,
        "signing_algs": ["ES256", "RS256"], "enabled": true,
    });
    for (k, v) in body.as_object().unwrap() {
        provider[k] = v.clone();
    }
    let created = request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(provider),
        201,
    )
    .await;
    Some(World {
        provider_id: created["id"].as_i64().unwrap(),
        server,
        admin,
        idp,
        db_url,
        redis_url: env.redis_url,
    })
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

async fn login_status(server: &Server, email: &str, password: &str) -> (u16, Value) {
    let r = reqwest::Client::new()
        .post(server.url("/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": email, "password": password }))
        .send()
        .await
        .unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

async fn status(b: &reqwest::Client, method: &str, url: &str, body: Option<Value>) -> (u16, Value) {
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

async fn me(b: &reqwest::Client, server: &Server) -> u16 {
    b.get(server.url("/api/auth/me"))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Links the signed-in browser's account to the mock's current subject.
async fn link(b: &reqwest::Client, server: &Server) {
    let r = request(
        b,
        "POST",
        &server.url("/api/account/identities/link"),
        Some(json!({ "provider": "mock" })),
        200,
    )
    .await;
    let landing = finish(b, &server.base, r["authorize_url"].as_str().unwrap()).await;
    assert_eq!(landing.location, "/account?sso_linked=mock", "{landing:?}");
}

/// Runs a test sign-in and returns the claim preview.
async fn test_sign_in(admin: &reqwest::Client, w: &World) -> Value {
    let r = request(
        admin,
        "POST",
        &w.server.url(&format!(
            "/api/identity-providers/{}/test-sign-in",
            w.provider_id
        )),
        None,
        200,
    )
    .await;
    let landing = finish(admin, &w.server.base, r["authorize_url"].as_str().unwrap()).await;
    assert_eq!(
        landing.location, "/settings/sso?sso_test=mock",
        "{landing:?}"
    );
    request(
        admin,
        "GET",
        &w.server.url("/api/identity-providers/test-result"),
        None,
        200,
    )
    .await
}

async fn create_user(w: &World, email: &str, password: &str, role: &str) -> i64 {
    // M8: the operator's bootstrap works once per workspace, so further
    // administrators are made as two-person grants are (directly here; the
    // grant flow is tested in credential_lifecycle.rs and audit_log.rs).
    let created_role = if role == "admin" { "viewer" } else { role };
    let id = request(
        &w.admin,
        "POST",
        &w.server.url("/api/users"),
        Some(json!({ "email": email, "name": email, "password": password, "role": created_role })),
        200,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    if role == "admin" {
        grant_admin_with(&w.db_url, id, false).await;
    }
    id
}

async fn user_id(w: &World, email: &str) -> i64 {
    let users = request(&w.admin, "GET", &w.server.url("/api/users"), None, 200).await;
    users
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["email"] == email)
        .unwrap()["id"]
        .as_i64()
        .unwrap()
}

async fn db(w: &World) -> sqlx::PgPool {
    sqlx::PgPool::connect(&w.db_url).await.unwrap()
}

/// Uses RSA keys (the SaaS presets allow RS256 only).
fn rsa_signing(idp: &MockIdp) {
    idp.add_key("r1", Key::rsa());
    idp.set(|k| {
        k.signing = Signing::Kid("r1".into());
        k.published = vec!["r1".into()];
    });
}

/// Admin linked, provider verified, admin has emergency access: enforcement
/// can be turned on.
/// Emergency access as an approved two-person grant would give it (M5-3).
async fn approved_emergency(w: &World, user: i64) {
    let pool = db(w).await;
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('checkgate.admin_grant', 'approved', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET emergency_access = true WHERE id = $1")
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn make_ready(w: &World) {
    link(&w.admin, &w.server).await;
    let preview = test_sign_in(&w.admin, w).await;
    assert_eq!(preview["verified"], true, "{preview}");
    let admin_id = user_id(w, ADMIN_EMAIL).await;
    request(
        &w.admin,
        "PUT",
        &w.server
            .url(&format!("/api/users/{admin_id}/emergency-access")),
        Some(json!({ "enabled": true })),
        200,
    )
    .await;
}

async fn set_mode(admin: &reqwest::Client, server: &Server, mode: &str) -> Value {
    request(
        admin,
        "PUT",
        &server.url("/api/sso/policy"),
        Some(json!({ "mode": mode })),
        200,
    )
    .await
}

// ── Presets ─────────────────────────────────────────────────────────────────

/// Entra ID: tenant-specific issuer; the identity is `tid:oid`, so a new
/// pairwise `sub` (another app registration) is the same person, while
/// another tenant or object id is not.
#[tokio::test]
async fn entra_identity_is_tenant_and_object_id() {
    let Some(w) = world(
        "cg_m2_entra",
        &format!("/{TID}/v2.0"),
        json!({ "preset": "entra", "signing_algs": ["RS256"] }),
    )
    .await
    else {
        return;
    };
    rsa_signing(&w.idp);
    let claims = |k: &mut mock_idp::Knobs, tid: &str, oid: &str| {
        k.claims.insert("tid".into(), json!(tid.to_uppercase()));
        k.claims.insert("oid".into(), json!(oid));
    };
    w.idp.set(|k| claims(k, TID, OID));
    // ES256 is not allowed for Entra ID.
    let (s, body) = status(
        &w.admin,
        "PATCH",
        &w.server
            .url(&format!("/api/identity-providers/{}", w.provider_id)),
        Some(json!({ "signing_algs": ["ES256"] })),
    )
    .await;
    assert_eq!(s, 422, "{body}");
    let list = request(
        &w.admin,
        "GET",
        &w.server.url("/api/identity-providers"),
        None,
        200,
    )
    .await;
    assert_eq!(list[0]["subject_strategy"], "tid_oid");
    assert_eq!(list[0]["tenant_id"], TID);
    assert_eq!(list[0]["compatibility"], "unverified");

    link(&w.admin, &w.server).await;
    let pool = db(&w).await;
    let key: String = sqlx::query_scalar("SELECT subject FROM user_identities")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(key, format!("{TID}:{OID}"));

    // A different pairwise sub, same tid:oid: the same person.
    w.idp.set(|k| k.sub = "another-pairwise-sub".into());
    let b = browser();
    assert_eq!(sign_in(&b, &w.server.base, "mock").await.location, "/flags");
    // Another object id: not linked.
    w.idp
        .set(|k| claims(k, TID, "aaaaaaaa-bbbb-cccc-dddd-ffffffffffff"));
    let landing = sign_in(&browser(), &w.server.base, "mock").await;
    assert_eq!(landing.error().as_deref(), Some("not_linked"));
    // Another tenant: refused before any lookup.
    w.idp
        .set(|k| claims(k, "99999999-2222-3333-4444-555555555555", OID));
    let landing = sign_in(&browser(), &w.server.base, "mock").await;
    assert_eq!(landing.error().as_deref(), Some("organization_not_allowed"));
    // No oid at all.
    w.idp.set(|k| {
        claims(k, TID, OID);
        k.claims.insert("oid".into(), Value::Null);
    });
    let landing = sign_in(&browser(), &w.server.base, "mock").await;
    assert_eq!(landing.error().as_deref(), Some("invalid_response"));

    // Rebinding: preset and identity key cannot change with linked accounts;
    // the client id can (tid:oid is the same for every app registration).
    let url = w
        .server
        .url(&format!("/api/identity-providers/{}", w.provider_id));
    for patch in [
        json!({ "preset": "generic" }),
        json!({ "subject_strategy": "sub" }),
    ] {
        let (s, body) = status(&w.admin, "PATCH", &url, Some(patch.clone())).await;
        assert_eq!(s, 409, "{patch}: {body}");
    }
    let (s, body) = status(
        &w.admin,
        "PATCH",
        &url,
        Some(json!({ "client_id": "new-app", "client_secret": CLIENT_SECRET })),
    )
    .await;
    assert_eq!(s, 200, "{body}");
    // Issuer shapes: multi-tenant issuers are refused.
    let (s, body) = status(
        &w.admin,
        "POST",
        &w.server.url("/api/identity-providers"),
        Some(
            json!({ "slug": "multi", "display_name": "Multi", "preset": "entra",
            "issuer": format!("{}/common/v2.0", w.idp.base), "client_id": "x",
            "client_secret": "y" }),
        ),
    )
    .await;
    assert_eq!(s, 422, "{body}");
    assert!(body["error"].as_str().unwrap().contains("common"), "{body}");
}

/// Google Workspace: `hd` must be an allowed domain (never the email
/// domain), the scheme-less issuer is accepted, and the account chooser gets
/// the `hd` hint.
#[tokio::test]
async fn google_requires_an_allowed_workspace_domain() {
    let Some(w) = world(
        "cg_m2_google",
        "",
        json!({ "preset": "google", "signing_algs": ["RS256"], "allowed_domains": ["ACME.test"] }),
    )
    .await
    else {
        return;
    };
    rsa_signing(&w.idp);
    let (s, body) = status(
        &w.admin,
        "POST",
        &w.server.url("/api/identity-providers"),
        Some(
            json!({ "slug": "g2", "display_name": "G2", "preset": "google",
            "issuer": "http://127.0.0.2:1", "client_id": "x", "client_secret": "y" }),
        ),
    )
    .await;
    assert_eq!(s, 422, "{body}");
    let list = request(
        &w.admin,
        "GET",
        &w.server.url("/api/identity-providers"),
        None,
        200,
    )
    .await;
    assert_eq!(list[0]["allowed_domains"], json!(["acme.test"]));

    let bare = w.idp.issuer().trim_start_matches("http://").to_string();
    w.idp.set(|k| {
        k.claims.insert("hd".into(), json!("acme.test"));
        k.claims.insert("iss".into(), json!(bare));
    });
    // The authorization URL carries the hint.
    let r = request(
        &w.admin,
        "POST",
        &w.server.url("/api/account/identities/link"),
        Some(json!({ "provider": "mock" })),
        200,
    )
    .await;
    let url = r["authorize_url"].as_str().unwrap();
    assert!(url.contains("hd=acme.test"), "{url}");
    assert_eq!(
        finish(&w.admin, &w.server.base, url).await.location,
        "/account?sso_linked=mock"
    );
    assert_eq!(
        sign_in(&browser(), &w.server.base, "mock").await.location,
        "/flags"
    );
    // A consumer account (no hd), or another domain with a matching email.
    for hd in [Value::Null, json!("evil.test")] {
        w.idp.set(|k| {
            k.claims.insert("hd".into(), hd.clone());
            k.email = Some("admin@acme.test".into());
        });
        let landing = sign_in(&browser(), &w.server.base, "mock").await;
        assert_eq!(
            landing.error().as_deref(),
            Some("organization_not_allowed"),
            "{hd}"
        );
    }
    // Any other scheme-less issuer is refused.
    w.idp.set(|k| {
        k.claims.insert("hd".into(), json!("acme.test"));
        k.claims.insert("iss".into(), json!(format!("{bare}/")));
    });
    let landing = sign_in(&browser(), &w.server.base, "mock").await;
    assert_eq!(landing.error().as_deref(), Some("invalid_response"));
}

/// Okta custom authorization server: /userinfo fills display claims (thin
/// ID tokens); groups are extracted for the preview; issuer shapes for the
/// other presets are checked.
#[tokio::test]
async fn okta_userinfo_groups_and_issuer_shapes() {
    let Some(w) = world(
        "cg_m2_okta",
        "/oauth2/default",
        json!({ "preset": "okta", "signing_algs": ["RS256"] }),
    )
    .await
    else {
        return;
    };
    rsa_signing(&w.idp);
    w.idp.set(|k| {
        k.email = None;
        k.claims
            .insert("groups".into(), json!(["Everyone", "Checkgate Admins"]));
    });
    let preview = test_sign_in(&w.admin, &w).await;
    assert_eq!(preview["preset"], "okta");
    assert_eq!(preview["groups"]["state"], "present");
    assert_eq!(preview["groups"]["count"], 2);
    assert_eq!(preview["email"], "alice@userinfo.test", "{preview}");
    assert_eq!(preview["linked"], "none");
    assert!(preview.get("id_token").is_none());
    // Shown once.
    let (s, _) = status(
        &w.admin,
        "GET",
        &w.server.url("/api/identity-providers/test-result"),
        None,
    )
    .await;
    assert_eq!(s, 404);
    assert!(
        w.idp
            .hits()
            .userinfo
            .load(std::sync::atomic::Ordering::SeqCst)
            >= 1
    );

    // Review F5: a cosmetic change keeps the provider verified; a change to
    // what decides identity does not.
    let purl = w
        .server
        .url(&format!("/api/identity-providers/{}", w.provider_id));
    let verified = |v: &Value| v["verified"].as_bool().unwrap();
    let patch = |body: Value| request(&w.admin, "PATCH", &purl, Some(body), 200);
    assert!(verified(
        &patch(json!({ "display_name": "Okta (renamed)" })).await
    ));
    assert!(verified(&patch(json!({ "groups_claim": "" })).await));
    assert!(!verified(
        &patch(json!({ "client_id": "another-client", "client_secret": "s" })).await
    ));

    let presets = request(
        &w.admin,
        "GET",
        &w.server.url("/api/identity-providers/presets"),
        None,
        200,
    )
    .await;
    assert_eq!(presets.as_array().unwrap().len(), 6);

    let create = |preset: &str, slug: &str, issuer: String, client: &str| {
        json!({ "slug": slug, "display_name": slug, "preset": preset, "issuer": issuer,
                "client_id": client, "client_secret": "s" })
    };
    let base = &w.idp.base;
    for (body, want) in [
        (
            create(
                "kanidm",
                "k1",
                format!("{base}/oauth2/openid/checkgate"),
                "checkgate",
            ),
            201,
        ),
        (
            create(
                "kanidm",
                "k2",
                format!("{base}/oauth2/openid/other"),
                "checkgate2",
            ),
            422,
        ),
        (
            create("keycloak", "kc1", format!("{base}/realms/acme"), "cg"),
            201,
        ),
        (create("keycloak", "kc2", format!("{base}/acme"), "cg"), 422),
        (
            create("okta", "o2", format!("{base}/other/path"), "cg"),
            422,
        ),
        (
            create("generic", "gen", format!("{base}/anything/"), "cg"),
            201,
        ),
    ] {
        let (s, resp) = status(
            &w.admin,
            "POST",
            &w.server.url("/api/identity-providers"),
            Some(body.clone()),
        )
        .await;
        assert_eq!(s, want, "{body}: {resp}");
    }
}

// ── Configuration consistency ───────────────────────────────────────────────

/// A sign-in started under one configuration never completes under another.
#[tokio::test]
async fn configuration_changes_end_sign_ins_in_progress() {
    let Some(w) = world("cg_m2_binding", "", json!({})).await else {
        return;
    };
    link(&w.admin, &w.server).await;
    let url = w
        .server
        .url(&format!("/api/identity-providers/{}", w.provider_id));
    for patch in [
        json!({ "signing_algs": ["ES256"] }),
        json!({ "groups_claim": "groups" }),
    ] {
        let b = browser();
        let r = b
            .get(format!("{}/api/auth/oidc/mock/start", w.server.base))
            .send()
            .await
            .unwrap();
        let to = r.headers()["location"].to_str().unwrap().to_string();
        // A cosmetic change does not end it…
        request(
            &w.admin,
            "PATCH",
            &url,
            Some(json!({ "display_name": "Renamed" })),
            200,
        )
        .await;
        // …a change to the identity rules does (algorithms: yes; claim
        // mapping: no, it decides nothing about identity).
        request(&w.admin, "PATCH", &url, Some(patch.clone()), 200).await;
        let landing = finish(&b, &w.server.base, &to).await;
        if patch.get("signing_algs").is_some() {
            assert_eq!(landing.error().as_deref(), Some("unavailable"), "{patch}");
        } else {
            assert_eq!(landing.location, "/", "{patch}: {landing:?}");
        }
    }
    let pool = db(&w).await;
    let reasons: Vec<String> = sqlx::query_scalar(
        "SELECT details->>'reason' FROM audit_events WHERE action = 'auth.sso.login' AND outcome = 'failure'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        reasons.contains(&"provider_changed".to_string()),
        "{reasons:?}"
    );
}

// ── Enforcement, emergency access, PAT lifecycle, invites ───────────────────

#[tokio::test]
async fn enforcement_end_to_end() {
    let Some(w) = world("cg_m2_enforce", "", json!({})).await else {
        return;
    };
    let pool = db(&w).await;
    let policy = request(&w.admin, "GET", &w.server.url("/api/sso/policy"), None, 200).await;
    assert_eq!(policy["mode"], "optional");
    assert_eq!(policy["blockers"].as_array().unwrap().len(), 3, "{policy}");
    let (s, body) = status(
        &w.admin,
        "PUT",
        &w.server.url("/api/sso/policy"),
        Some(json!({ "mode": "required" })),
    )
    .await;
    assert_eq!(
        (s, body["code"].as_str()),
        (409, Some("not_ready")),
        "{body}"
    );

    let bob = create_user(&w, BOB, BOB_PASSWORD, "editor").await;
    let bob_pw = password_browser(&w.server, BOB, BOB_PASSWORD).await;
    let old_pat = request(
        &bob_pw,
        "POST",
        &w.server.url("/api/tokens"),
        Some(json!({ "name": "ci", "scope": "read_only" })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let pat = common::bearer_client(&old_pat);
    let parent_rw = request(
        &w.admin,
        "POST",
        &w.server.url("/api/tokens"),
        Some(json!({ "name": "parent", "scope": "read_write" })),
        200,
    )
    .await;
    let parent_id = parent_rw["id"].as_i64().unwrap();
    let parent = common::bearer_client(parent_rw["token"].as_str().unwrap());
    // Emergency access only for administrators.
    let (s, _) = status(
        &w.admin,
        "PUT",
        &w.server.url(&format!("/api/users/{bob}/emergency-access")),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(s, 422);
    make_ready(&w).await;
    let policy = request(&w.admin, "GET", &w.server.url("/api/sso/policy"), None, 200).await;
    assert_eq!(policy["blockers"], json!([]), "{policy}");
    assert_eq!(policy["accounts_without_sso"], 1, "bob");

    let r = set_mode(&w.admin, &w.server, "required").await;
    assert_eq!(r["accounts_signed_out"], 1, "{r}");
    assert_eq!(r["you_were_signed_out"], false);
    // Bob's password session ended; his password no longer signs in.
    assert_eq!(me(&bob_pw, &w.server).await, 401);
    let (s, body) = login_status(&w.server, BOB, BOB_PASSWORD).await;
    assert_eq!(
        (s, body["code"].as_str()),
        (403, Some("sso_required")),
        "{body}"
    );
    // The emergency administrator still can.
    assert_eq!(
        login_status(&w.server, ADMIN_EMAIL, ADMIN_PASSWORD).await.0,
        200
    );
    let ws = request(
        &browser(),
        "GET",
        &w.server.url("/api/auth/workspace"),
        None,
        200,
    )
    .await;
    assert_eq!(
        (ws["sso_required"].as_bool(), ws["pat_max_days"].as_i64()),
        (Some(true), Some(90))
    );

    // D-10: the old non-expiring token works inside the transition window…
    assert_eq!(
        status(&pat, "GET", &w.server.url("/api/tokens"), None)
            .await
            .0,
        200
    );
    // …and fails closed when too old, or unused for 30 days.
    sqlx::query("UPDATE sso_policy SET enforced_since = NOW() - interval '91 days'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE personal_access_tokens SET created_at = NOW() - interval '120 days'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        status(&pat, "GET", &w.server.url("/api/tokens"), None)
            .await
            .0,
        401
    );
    // M5: a token refused once stays refused, even when the limit no longer
    // applies (here: enforcement restarted now).
    sqlx::query("UPDATE sso_policy SET enforced_since = NOW()")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        status(&pat, "GET", &w.server.url("/api/tokens"), None)
            .await
            .0,
        401
    );
    // Inactivity, on a new token.
    let fresh = common::bearer_client(
        request(
            &w.admin,
            "POST",
            &w.server.url("/api/tokens"),
            Some(json!({ "name": "fresh", "scope": "read_only" })),
            200,
        )
        .await["token"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(
        status(&fresh, "GET", &w.server.url("/api/tokens"), None)
            .await
            .0,
        200
    );
    sqlx::query("UPDATE personal_access_tokens SET last_used_at = NOW() - interval '31 days'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        status(&fresh, "GET", &w.server.url("/api/tokens"), None)
            .await
            .0,
        401
    );
    // New tokens expire within 90 days; without an expiry they get 90.
    let (s, _) = status(
        &w.admin,
        "POST",
        &w.server.url("/api/tokens"),
        Some(json!({ "name": "long", "scope": "read_only", "expires_in_days": 120 })),
    )
    .await;
    assert_eq!(s, 422);
    let t = request(
        &w.admin,
        "POST",
        &w.server.url("/api/tokens"),
        Some(json!({ "name": "default", "scope": "read_only" })),
        200,
    )
    .await;
    let exp = time::OffsetDateTime::parse(
        t["expires_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let days = (exp - time::OffsetDateTime::now_utc()).whole_days();
    assert!((89..=90).contains(&days), "{days}");

    // Review F2: a token minted by an older token cannot outlive the
    // older token's effective expiry (enforcement start + maximum).
    sqlx::query("UPDATE sso_policy SET enforced_since = NOW() - interval '88 days'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE personal_access_tokens SET created_at = NOW() - interval '100 days', \
         last_used_at = NOW() WHERE id = $1",
    )
    .bind(parent_id)
    .execute(&pool)
    .await
    .unwrap();
    let tokens_url = w.server.url("/api/tokens");
    let child =
        |days: i64| json!({ "name": "child", "scope": "read_only", "expires_in_days": days });
    assert_eq!(
        status(&parent, "POST", &tokens_url, Some(child(30)))
            .await
            .0,
        403,
        "outlives the parent"
    );
    assert_eq!(
        status(&parent, "POST", &tokens_url, Some(child(1))).await.0,
        200
    );
    sqlx::query("UPDATE sso_policy SET enforced_since = NOW()")
        .execute(&pool)
        .await
        .unwrap();

    // Onboarding under enforcement: a single-use invite links and signs in.
    let invite = request(
        &w.admin,
        "POST",
        &w.server.url(&format!("/api/users/{bob}/sso-invites")),
        None,
        201,
    )
    .await;
    let code = invite["url"]
        .as_str()
        .unwrap()
        .split('#')
        .nth(1)
        .unwrap()
        .to_string();
    assert!(
        invite["url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{PUBLIC_URL}/sso-invite#"))
    );
    w.idp.set(|k| k.sub = "bob-sub".into());
    let bob_sso = browser();
    let r = request(
        &bob_sso,
        "POST",
        &w.server.url("/api/auth/sso-invite/start"),
        Some(json!({ "code": code, "provider": "mock" })),
        200,
    )
    .await;
    let url = r["authorize_url"].as_str().unwrap();
    assert!(
        url.contains("prompt=login") && url.contains("max_age=0"),
        "{url}"
    );
    assert_eq!(finish(&bob_sso, &w.server.base, url).await.location, "/");
    let who = request(&bob_sso, "GET", &w.server.url("/api/auth/me"), None, 200).await;
    assert_eq!(who["email"], BOB);
    // Used up.
    let (s, body) = status(
        &browser(),
        "POST",
        &w.server.url("/api/auth/sso-invite/start"),
        Some(json!({ "code": code, "provider": "mock" })),
    )
    .await;
    assert_eq!((s, body["code"].as_str()), (404, Some("invite_invalid")));
    // Bob signs in with SSO from now on, and cannot unlink his only way in.
    assert_eq!(
        sign_in(&browser(), &w.server.base, "mock").await.location,
        "/flags"
    );
    let ids = request(
        &bob_sso,
        "GET",
        &w.server.url("/api/account/identities"),
        None,
        200,
    )
    .await;
    let (s, body) = status(
        &bob_sso,
        "DELETE",
        &w.server
            .url(&format!("/api/account/identities/{}", ids[0]["id"])),
        None,
    )
    .await;
    assert_eq!(s, 409, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("requires single sign-on")
    );
    // Nor confirm a password for linking, or re-authenticate with it.
    let (s, body) = status(
        &bob_sso,
        "POST",
        &w.server.url("/api/account/reauthenticate"),
        Some(json!({ "password": BOB_PASSWORD })),
    )
    .await;
    assert_eq!((s, body["code"].as_str()), (403, Some("use_sso")));
    // Review F1: nor change a password (it would mint a password session).
    let (s, body) = status(
        &bob_sso,
        "POST",
        &w.server.url("/api/account/password"),
        Some(json!({ "current_password": BOB_PASSWORD, "new_password": "another-password-9" })),
    )
    .await;
    assert_eq!(
        (s, body["code"].as_str()),
        (403, Some("sso_required")),
        "{body}"
    );

    // Review F3: an invite replaces an identity the account already has at
    // the provider (recreated there), ending that identity's sessions.
    let invite = request(
        &w.admin,
        "POST",
        &w.server.url(&format!("/api/users/{bob}/sso-invites")),
        None,
        201,
    )
    .await;
    let code = invite["url"]
        .as_str()
        .unwrap()
        .split('#')
        .nth(1)
        .unwrap()
        .to_string();
    w.idp.set(|k| k.sub = "bob-sub-recreated".into());
    let again = browser();
    let r = request(
        &again,
        "POST",
        &w.server.url("/api/auth/sso-invite/start"),
        Some(json!({ "code": code, "provider": "mock" })),
        200,
    )
    .await;
    assert_eq!(
        finish(&again, &w.server.base, r["authorize_url"].as_str().unwrap())
            .await
            .location,
        "/"
    );
    assert_eq!(
        me(&bob_sso, &w.server).await,
        401,
        "the old identity's session ended"
    );
    let subjects: Vec<String> = sqlx::query_scalar(
        "SELECT i.subject FROM user_identities i JOIN users u ON u.id = i.user_id WHERE u.email = $1",
    )
    .bind(BOB)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(subjects, ["bob-sub-recreated"]);
    let replaced: bool = sqlx::query_scalar(
        "SELECT (details->>'replaced_identity')::boolean FROM audit_events \
          WHERE action = 'auth.sso.invite.redeem' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(replaced);

    // The last emergency administrator stays.
    let admin_id = user_id(&w, ADMIN_EMAIL).await;
    let url = w
        .server
        .url(&format!("/api/users/{admin_id}/emergency-access"));
    let (s, body) = status(&w.admin, "PUT", &url, Some(json!({ "enabled": false }))).await;
    assert_eq!(
        (s, body["code"].as_str()),
        (409, Some("last_emergency_admin"))
    );
    // Nor can the last verified provider be disabled or deleted.
    let purl = w
        .server
        .url(&format!("/api/identity-providers/{}", w.provider_id));
    let (s, body) = status(&w.admin, "PATCH", &purl, Some(json!({ "enabled": false }))).await;
    assert_eq!(
        (s, body["code"].as_str()),
        (409, Some("last_sso_provider")),
        "{body}"
    );
    let (s, _) = status(&w.admin, "DELETE", &purl, None).await;
    assert_eq!(s, 409);

    // A second emergency admin; then the first may give it up, which ends
    // the first one's password session at once.
    let ada = create_user(&w, "ada@acme.test", "adapassword123", "admin").await;
    // A second administrator's emergency access is a two-person grant (M5-3):
    // approved directly here (credential_lifecycle.rs tests the approval).
    approved_emergency(&w, ada).await;
    let ada_b = password_browser(&w.server, "ada@acme.test", "adapassword123").await;
    // Ada cannot be disabled or deleted while she... can: admin is still
    // emergency. Admin gives up emergency access instead.
    request(
        &w.admin,
        "PUT",
        &url,
        Some(json!({ "enabled": false })),
        200,
    )
    .await;
    assert_eq!(me(&w.admin, &w.server).await, 401);
    // Now Ada is the last one: admin cannot be used, and Ada cannot be
    // removed by anyone.
    let (s, _) = status(
        &ada_b,
        "PUT",
        &w.server.url(&format!("/api/users/{ada}/emergency-access")),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(s, 409);

    // Turning enforcement off restores password sign-in (Ada: recent).
    let r = set_mode(&ada_b, &w.server, "optional").await;
    assert_eq!(r["mode"], "optional");
    assert_eq!(login_status(&w.server, BOB, BOB_PASSWORD).await.0, 200);
    let events: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_events WHERE action IN \
         ('admin.sso.policy.update','admin.user.emergency_access','admin.sso.invite.create','auth.sso.invite.redeem','admin.idp.test_sign_in') \
         ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for a in [
        "admin.sso.policy.update",
        "admin.user.emergency_access",
        "admin.sso.invite.create",
        "auth.sso.invite.redeem",
        "admin.idp.test_sign_in",
    ] {
        assert!(events.iter().any(|e| e == a), "{a} in {events:?}");
    }
}

/// Sensitive changes need a recent sign-in in a dashboard session.
#[tokio::test]
async fn sensitive_changes_need_recent_authentication() {
    let Some(w) = world("cg_m2_recent", "", json!({})).await else {
        return;
    };
    link(&w.admin, &w.server).await;
    // A token, even an administrator's read-write one, cannot.
    let t = request(
        &w.admin,
        "POST",
        &w.server.url("/api/tokens"),
        Some(json!({ "name": "admin-rw", "scope": "read_write" })),
        200,
    )
    .await;
    let pat = common::bearer_client(t["token"].as_str().unwrap());
    for (method, path, body) in [
        (
            "PUT",
            "/api/sso/policy".to_string(),
            json!({ "pat_idle_days": 10 }),
        ),
        (
            "PATCH",
            format!("/api/identity-providers/{}", w.provider_id),
            json!({ "display_name": "X" }),
        ),
        (
            "POST",
            "/api/identity-providers".to_string(),
            json!({ "slug": "x" }),
        ),
    ] {
        let (s, resp) = status(&pat, method, &w.server.url(&path), Some(body)).await;
        assert_eq!(
            (s, resp["code"].as_str()),
            (403, Some("session_required")),
            "{path}"
        );
    }
    // An old session must confirm first.
    let pool = db(&w).await;
    sqlx::query("UPDATE user_sessions SET created_at = NOW() - interval '20 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let url = w.server.url("/api/sso/policy");
    let (s, body) = status(&w.admin, "PUT", &url, Some(json!({ "pat_idle_days": 10 }))).await;
    assert_eq!(
        (s, body["code"].as_str()),
        (403, Some("reauthentication_required"))
    );
    // With the password…
    request(
        &w.admin,
        "POST",
        &w.server.url("/api/account/reauthenticate"),
        Some(json!({ "password": ADMIN_PASSWORD })),
        204,
    )
    .await;
    request(
        &w.admin,
        "PUT",
        &url,
        Some(json!({ "pat_idle_days": 10 })),
        200,
    )
    .await;
    // …or at the provider (prompt=login, max_age=0, auth_time checked).
    sqlx::query("UPDATE user_sessions SET created_at = NOW() - interval '20 minutes', reauthenticated_at = NULL")
        .execute(&pool)
        .await
        .unwrap();
    let r = request(
        &w.admin,
        "POST",
        &w.server.url("/api/account/reauthenticate/sso"),
        Some(json!({ "provider": "mock", "return_to": "/settings/sso" })),
        200,
    )
    .await;
    let authorize = r["authorize_url"].as_str().unwrap().to_string();
    assert!(authorize.contains("prompt=login"));
    // Another person at the provider does not count.
    w.idp.set(|k| k.sub = "someone-else".into());
    let landing = finish(&w.admin, &w.server.base, &authorize).await;
    assert_eq!(landing.error().as_deref(), Some("not_linked"));
    w.idp.reset();
    let r = request(
        &w.admin,
        "POST",
        &w.server.url("/api/account/reauthenticate/sso"),
        Some(json!({ "provider": "mock", "return_to": "/settings/sso" })),
        200,
    )
    .await;
    let landing = finish(
        &w.admin,
        &w.server.base,
        r["authorize_url"].as_str().unwrap(),
    )
    .await;
    assert_eq!(landing.location, "/settings/sso");
    request(
        &w.admin,
        "PUT",
        &url,
        Some(json!({ "pat_idle_days": 20 })),
        200,
    )
    .await;
}

/// Linking rotates the session; an SSO sign-in ends the browser's previous
/// session (M1b deviation and L-5).
#[tokio::test]
async fn linking_rotates_and_sso_sign_in_replaces_sessions() {
    let Some(w) = world("cg_m2_rotate", "", json!({})).await else {
        return;
    };
    let pool = db(&w).await;
    let before: i64 =
        sqlx::query_scalar("SELECT max(id) FROM user_sessions WHERE revoked_at IS NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    link(&w.admin, &w.server).await;
    let (reason, live_after): (Option<String>, i64) = sqlx::query_as(
        "SELECT (SELECT revoked_reason FROM user_sessions WHERE id = $1), \
                (SELECT max(id) FROM user_sessions WHERE revoked_at IS NULL)",
    )
    .bind(before)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(reason.as_deref(), Some("replaced"));
    assert!(live_after > before);
    // The browser holds the new id.
    assert_eq!(me(&w.admin, &w.server).await, 200);
    let current = request(
        &w.admin,
        "GET",
        &w.server.url("/api/account/sessions"),
        None,
        200,
    )
    .await;
    let cur = current
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["current"] == true)
        .unwrap();
    assert_eq!(cur["id"].as_i64(), Some(live_after));

    // The same browser signs in with SSO: its password session ends.
    let landing = sign_in(&w.admin, &w.server.base, "mock").await;
    assert_eq!(landing.location, "/flags");
    let r: Option<String> =
        sqlx::query_scalar("SELECT revoked_reason FROM user_sessions WHERE id = $1")
            .bind(live_after)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(r.as_deref(), Some("replaced"));
    let sessions = request(
        &w.admin,
        "GET",
        &w.server.url("/api/account/sessions"),
        None,
        200,
    )
    .await;
    let list = sessions.as_array().unwrap();
    assert!(
        list.iter().all(|s| s["id"].as_i64() != Some(live_after)),
        "{sessions}"
    );
    let cur = list.iter().find(|s| s["current"] == true).unwrap();
    assert_eq!(cur["auth_method"], "oidc");
}

/// The operator's recovery override: administrators may use their password
/// while SSO is required; each use and the instance start are audited.
#[tokio::test]
async fn recovery_override_is_audited_and_admin_only() {
    let Some(w) = world("cg_m2_recovery", "", json!({})).await else {
        return;
    };
    make_ready(&w).await;
    create_user(&w, BOB, BOB_PASSWORD, "editor").await;
    create_user(&w, "ops@acme.test", "opspassword123", "admin").await;
    set_mode(&w.admin, &w.server, "required").await;
    assert_eq!(
        login_status(&w.server, "ops@acme.test", "opspassword123")
            .await
            .0,
        403
    );
    let mut env = sso_env();
    env.push(("CHECKGATE_SSO_RECOVERY", Some("admin-password")));
    let recovery = Server::spawn(&w.db_url, &w.redis_url, &env).await;
    assert_eq!(
        login_status(&recovery, "ops@acme.test", "opspassword123")
            .await
            .0,
        200
    );
    assert_eq!(login_status(&recovery, BOB, BOB_PASSWORD).await.0, 403);
    // The ordinary instance is unaffected.
    assert_eq!(
        login_status(&w.server, "ops@acme.test", "opspassword123")
            .await
            .0,
        403
    );
    let pool = db(&w).await;
    let started: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action = 'auth.sso.recovery_override'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(started, 1);
    let used: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action = 'auth.login' AND outcome = 'success' \
           AND (details->>'recovery_override')::boolean",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(used, 1);
    assert!(
        recovery
            .log()
            .contains("CHECKGATE_SSO_RECOVERY=admin-password")
    );
    // Review F7: recovery sessions are break-glass sessions of one hour.
    let (method, secs): (String, f64) = sqlx::query_as(
        "SELECT s.auth_method, EXTRACT(EPOCH FROM s.expires_at - s.created_at)::float8 \
           FROM user_sessions s JOIN users u ON u.id = s.user_id \
          WHERE u.email = 'ops@acme.test' ORDER BY s.id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(method, "break_glass");
    assert!(secs <= 3601.0, "{secs}");
}

// ── Races across instances ──────────────────────────────────────────────────

/// Turning enforcement on (instance A) while password sign-ins run (instance
/// B) never leaves a password session for an account without emergency
/// access; two administrators removing each other's emergency access on two
/// instances never both succeed.
#[tokio::test]
async fn concurrent_policy_changes_on_two_instances() {
    let Some(w) = world("cg_m2_races", "", json!({})).await else {
        return;
    };
    let second = Server::spawn(&w.db_url, &w.redis_url, &sso_env()).await;
    make_ready(&w).await;
    create_user(&w, BOB, BOB_PASSWORD, "editor").await;
    let pool = db(&w).await;
    for round in 0..6 {
        let logins: Vec<_> = (0..6)
            .map(|_| {
                let url = second.url("/api/auth/login");
                tokio::spawn(async move {
                    reqwest::Client::new()
                        .post(url)
                        .header("X-Checkgate-Request", "true")
                        .json(&json!({ "email": BOB, "password": BOB_PASSWORD }))
                        .send()
                        .await
                        .unwrap()
                        .status()
                        .as_u16()
                })
            })
            .collect();
        set_mode(&w.admin, &w.server, "required").await;
        let mut statuses = Vec::new();
        for l in logins {
            statuses.push(l.await.unwrap());
        }
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM user_sessions s JOIN users u ON u.id = s.user_id \
              WHERE u.email = $1 AND s.revoked_at IS NULL AND s.auth_method = 'password'",
        )
        .bind(BOB)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(live, 0, "round {round}: {statuses:?}");
        set_mode(&w.admin, &w.server, "optional").await;
    }

    // Two emergency administrators remove each other at the same time.
    let ada = create_user(&w, "ada@acme.test", "adapassword123", "admin").await;
    let admin_id = user_id(&w, ADMIN_EMAIL).await;
    // A second administrator's emergency access is a two-person grant (M5-3):
    // approved directly here (credential_lifecycle.rs tests the approval).
    approved_emergency(&w, ada).await;
    set_mode(&w.admin, &w.server, "required").await;
    let ada_b = password_browser(&second, "ada@acme.test", "adapassword123").await;
    let off = json!({ "enabled": false });
    let (url_a, url_b) = (
        w.server.url(&format!("/api/users/{ada}/emergency-access")),
        second.url(&format!("/api/users/{admin_id}/emergency-access")),
    );
    let a = status(&w.admin, "PUT", &url_a, Some(off.clone()));
    let b = status(&ada_b, "PUT", &url_b, Some(off));
    let ((sa, _), (sb, _)) = tokio::join!(a, b);
    let mut got = [sa, sb];
    got.sort_unstable();
    assert_eq!(got, [200, 409]);
    let usable: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE emergency_access AND role = 'admin' AND disabled_at IS NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(usable, 1);
}

/// Disabling a provider while sign-ins through it are in flight leaves no
/// live session of that provider afterwards, on either instance.
#[tokio::test]
async fn provider_disable_racing_sign_ins() {
    let Some(w) = world("cg_m2_disable_race", "", json!({})).await else {
        return;
    };
    let second = Server::spawn(&w.db_url, &w.redis_url, &sso_env()).await;
    link(&w.admin, &w.server).await;
    w.idp.set(|k| k.token_delay_ms = 700);
    let mut tasks = Vec::new();
    for i in 0..8 {
        let base = if i % 2 == 0 {
            w.server.base.clone()
        } else {
            second.base.clone()
        };
        tasks.push(tokio::spawn(async move {
            let b = browser();
            sign_in(&b, &base, "mock").await
        }));
    }
    tokio::time::sleep(Duration::from_millis(350)).await;
    request(
        &w.admin,
        "PATCH",
        &w.server
            .url(&format!("/api/identity-providers/{}", w.provider_id)),
        Some(json!({ "enabled": false })),
        200,
    )
    .await;
    for t in tasks {
        let _ = t.await.unwrap();
    }
    let pool = db(&w).await;
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM user_sessions WHERE provider_id = $1 AND revoked_at IS NULL",
    )
    .bind(w.provider_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(live, 0);
}

/// G9 end to end: a burst of sign-ins against a provider whose token
/// endpoint takes 4.8 s ends, every one, within the 10 s callback deadline
/// (success, or a plain "busy"/"unavailable").
#[tokio::test]
async fn callbacks_end_within_the_deadline() {
    let Some(w) = world("cg_m2_deadline", "", json!({ "userinfo": true })).await else {
        return;
    };
    link(&w.admin, &w.server).await;
    w.idp.set(|k| k.token_delay_ms = 4800);
    let mut tasks = Vec::new();
    for _ in 0..24 {
        let base = w.server.base.clone();
        tasks.push(tokio::spawn(async move {
            let b = browser();
            let r = b
                .get(format!("{base}/api/auth/oidc/mock/start"))
                .send()
                .await
                .unwrap();
            let to = r.headers()["location"].to_str().unwrap().to_string();
            let r = b.get(&to).send().await.unwrap();
            let callback = r.headers()["location"]
                .to_str()
                .unwrap()
                .replacen(PUBLIC_URL, &base, 1);
            let started = Instant::now();
            let r = b.get(&callback).send().await.unwrap();
            let loc = r.headers()["location"].to_str().unwrap().to_string();
            (started.elapsed(), loc)
        }));
    }
    let mut ok = 0;
    for t in tasks {
        let (elapsed, loc) = t.await.unwrap();
        assert!(elapsed < Duration::from_millis(10_800), "{elapsed:?} {loc}");
        if loc == "/" {
            ok += 1;
        } else {
            assert!(
                loc.contains("sso_error=busy") || loc.contains("sso_error=unavailable"),
                "{loc}"
            );
        }
    }
    assert!(ok >= 8, "the provider's 8 slots complete: {ok}");
}

// ── Legacy cookies ──────────────────────────────────────────────────────────

/// A v0.2.1 cookie that was never used after the upgrade cannot become a
/// session once SSO is required (unless the account has emergency access).
#[tokio::test]
async fn legacy_cookies_cannot_bypass_enforcement() {
    let Some(env) = test_env() else {
        return;
    };
    let Some(old_bin) = baseline_server_bin() else {
        return;
    };
    let db_url = env.fresh_database("cg_m2_legacy").await;
    let old = Server::spawn(
        &db_url,
        &env.redis_url,
        &[(SERVER_BIN, Some(old_bin.as_str()))],
    )
    .await;
    let (admin_old, _, _) = complete_setup(&old).await;
    request(
        &admin_old,
        "POST",
        &old.url("/api/users"),
        Some(json!({ "email": BOB, "name": "Bob", "password": BOB_PASSWORD, "role": "editor" })),
        200,
    )
    .await;
    let legacy = |server: &Server, email: &str, password: &str| {
        let url = server.url("/api/auth/login");
        let (email, password) = (email.to_string(), password.to_string());
        async move {
            let r = reqwest::Client::new()
                .post(url)
                .header("X-Checkgate-Request", "true")
                .json(&json!({ "email": email, "password": password }))
                .send()
                .await
                .unwrap();
            r.headers()
                .get_all("set-cookie")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find(|v| v.starts_with("lg_session="))
                .map(|v| v.split(';').next().unwrap().to_string())
                .unwrap()
        }
    };
    let bob_cookie = legacy(&old, BOB, BOB_PASSWORD).await;
    let admin_cookie = legacy(&old, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    drop(old);

    let server = Server::spawn(&db_url, &env.redis_url, &sso_env()).await;
    let idp = MockIdp::start("").await;
    let admin = password_browser(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let created = request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(
            json!({ "slug": "mock", "display_name": "Mock", "issuer": idp.issuer(),
            "client_id": CLIENT_ID, "client_secret": CLIENT_SECRET, "enabled": true }),
        ),
        201,
    )
    .await;
    let w = World {
        provider_id: created["id"].as_i64().unwrap(),
        server,
        admin,
        idp,
        db_url,
        redis_url: env.redis_url.clone(),
    };
    make_ready(&w).await;
    set_mode(&w.admin, &w.server, "required").await;
    let with = |cookie: &str| {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("Cookie", cookie.parse().unwrap());
        reqwest::Client::builder()
            .default_headers(h)
            .build()
            .unwrap()
    };
    assert_eq!(
        me(&with(&bob_cookie), &w.server).await,
        401,
        "bob's legacy cookie"
    );
    assert_eq!(
        me(&with(&admin_cookie), &w.server).await,
        200,
        "emergency admin"
    );
    let pool = db(&w).await;
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM user_sessions s JOIN users u ON u.id = s.user_id \
          WHERE u.email = $1 AND s.auth_method = 'legacy'",
    )
    .bind(BOB)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 0);
}

/// M5 (decision M5-2): a personal access token the single sign-on policy
/// refuses (here: its owner has not signed in through single sign-on for
/// longer than the freshness limit) stays refused when the owner signs in
/// again through the provider, even if it was never presented in between.
/// The sign-in ends it before recording the new sign-in time.
#[tokio::test]
async fn a_new_sign_in_never_revives_a_refused_token() {
    let Some(w) = world("cg_m5_signin_sweep", "", json!({})).await else {
        return;
    };
    let pool = db(&w).await;
    // The administrator links an identity (no sign-in time yet) and makes a
    // token.
    link(&w.admin, &w.server).await;
    let token = request(
        &w.admin,
        "POST",
        &w.server.url("/api/tokens"),
        Some(json!({ "name": "stale", "scope": "read_only" })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    // Enforcement has been on for 60 days: the token is refused (freshness),
    // but nobody presents it.
    sqlx::query(
        "UPDATE sso_policy SET mode = 'required', enforced_since = NOW() - interval '60 days', \
                fresh_rule_since = NOW() - interval '60 days'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let landing = sign_in(&w.admin, &w.server.base, "mock").await;
    assert_eq!(landing.location, "/flags", "{landing:?}");
    let signed_in: bool = sqlx::query_scalar(
        "SELECT bool_or(last_login_at > NOW() - interval '1 minute') FROM user_identities",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(signed_in, "the sign-in was recorded");
    let (s, _) = status(
        &common::bearer_client(&token),
        "GET",
        &w.server.url("/api/projects"),
        None,
    )
    .await;
    assert_eq!(s, 401, "the sign-in must not make the refused token fresh");
}

/// v0.3.0 M9 (review X1): what was pending *for* an account (an unused link
/// invite, an administrator grant that would promote it) is closed when the
/// account is disabled, so re-enabling it brings none of it back. Before, an
/// invite issued before the disable worked again after the re-enable and
/// linked an outside identity to the account.
#[tokio::test]
async fn disabling_closes_what_was_pending_for_the_account() {
    let Some(w) = world("cg_m9_disable_for", "", json!({})).await else {
        return;
    };
    let pool = db(&w).await;
    let bob = create_user(&w, BOB, BOB_PASSWORD, "editor").await;
    // A second, tenured administrator, so a promotion is a pending request
    // rather than the one-time bootstrap.
    let ann = create_user(&w, "ann@acme.test", "annpassword123", "viewer").await;
    grant_admin_with(&w.db_url, ann, true).await;

    let invite = request(
        &w.admin,
        "POST",
        &w.server.url(&format!("/api/users/{bob}/sso-invites")),
        None,
        201,
    )
    .await;
    let code = invite["url"]
        .as_str()
        .unwrap()
        .split('#')
        .nth(1)
        .unwrap()
        .to_string();
    let (s, filed) = status(
        &w.admin,
        "PATCH",
        &w.server.url(&format!("/api/users/{bob}")),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(s, 202, "{filed}");
    let grant = filed["admin_grant_request"]["id"].as_i64().unwrap();

    // Disable: both are closed, and the event says so.
    request(
        &w.admin,
        "POST",
        &w.server.url(&format!("/api/users/{bob}/disable")),
        None,
        200,
    )
    .await;
    let unused: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sso_link_invites WHERE user_id = $1 AND used_at IS NULL",
    )
    .bind(bob)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(unused, 0, "the invite to the disabled account is deleted");
    let outcome: Option<String> =
        sqlx::query_scalar("SELECT outcome FROM admin_grant_requests WHERE id = $1")
            .bind(grant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outcome.as_deref(), Some("cancelled"));
    let details: Value = sqlx::query_scalar(
        "SELECT details FROM audit_events WHERE action = 'admin.user.disable' \
         AND target_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(bob.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(details["invites_for_account_deleted"], 1, "{details}");
    assert_eq!(details["requests_for_account_cancelled"], 1, "{details}");

    // Re-enable: nothing comes back.
    request(
        &w.admin,
        "POST",
        &w.server.url(&format!("/api/users/{bob}/enable")),
        None,
        200,
    )
    .await;
    let (s, body) = status(
        &browser(),
        "POST",
        &w.server.url("/api/auth/sso-invite/start"),
        Some(json!({ "code": code, "provider": "mock" })),
    )
    .await;
    assert_eq!(
        (s, body["code"].as_str()),
        (404, Some("invite_invalid")),
        "{body}"
    );
    let ann_client = password_browser(&w.server, "ann@acme.test", "annpassword123").await;
    let (s, body) = status(
        &ann_client,
        "POST",
        &w.server
            .url(&format!("/api/admin-grant-requests/{grant}/approve")),
        None,
    )
    .await;
    assert_eq!(s, 409, "{body}");
    let role: String = sqlx::query_scalar("SELECT role FROM users WHERE id = $1")
        .bind(bob)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_ne!(role, "admin", "never promoted");
}
