#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! OpenID Connect against a real Keycloak (v0.3.0 M1b; preset, group and
//! role claims, test sign-in: M2).
//!
//! Keycloak 26.8.2 (pinned by digest in `test/idp/keycloak/start.sh`), over
//! HTTPS with a certificate from a private CA, realm
//! `test/idp/keycloak/realm-checkgate.json` (confidential client, PKCE S256
//! required, RFC 9207 `iss` advertised). The browser is driven over HTTP:
//! the test fills in Keycloak's login form.
//!
//! Needs `CHECKGATE_TEST_DATABASE_URL`, `CHECKGATE_TEST_REDIS_URL`,
//! `CHECKGATE_TEST_KEYCLOAK_URL` and `CHECKGATE_TEST_KEYCLOAK_CA` (printed by
//! `start.sh`); skips without the Keycloak pair unless
//! `CHECKGATE_REQUIRE_KEYCLOAK` is set.

mod common;

use common::{ADMIN_EMAIL, ADMIN_PASSWORD, Server, complete_setup, request, test_env};
use serde_json::{Value, json};

const PUBLIC_URL: &str = "https://checkgate.test";
const CLIENT_SECRET: &str = "keycloak-ci-secret-not-for-production";
const SECRET_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

struct Keycloak {
    base: String,
    ca_file: String,
    ca: reqwest::Certificate,
}

fn keycloak() -> Option<Keycloak> {
    match (
        std::env::var("CHECKGATE_TEST_KEYCLOAK_URL"),
        std::env::var("CHECKGATE_TEST_KEYCLOAK_CA"),
    ) {
        (Ok(base), Ok(ca_file)) => {
            let pem = std::fs::read(&ca_file).unwrap();
            Some(Keycloak {
                base,
                ca: reqwest::Certificate::from_pem(&pem).unwrap(),
                ca_file,
            })
        }
        _ => {
            assert!(
                std::env::var("CHECKGATE_REQUIRE_KEYCLOAK").is_err(),
                "CHECKGATE_REQUIRE_KEYCLOAK is set but the Keycloak variables are not"
            );
            eprintln!("SKIP: run test/idp/keycloak/start.sh and export what it prints");
            None
        }
    }
}

impl Keycloak {
    fn issuer(&self) -> String {
        format!("{}/realms/checkgate", self.base)
    }

    /// A browser: cookies, no automatic redirects, trusts the test CA.
    fn browser(&self) -> reqwest::Client {
        reqwest::Client::builder()
            .cookie_store(true)
            .redirect(reqwest::redirect::Policy::none())
            .add_root_certificate(self.ca.clone())
            .build()
            .unwrap()
    }

    /// An admin REST token (master realm).
    async fn admin_token(&self) -> String {
        let r: Value = self
            .browser()
            .post(format!(
                "{}/realms/master/protocol/openid-connect/token",
                self.base
            ))
            .form(&[
                ("grant_type", "password"),
                ("client_id", "admin-cli"),
                ("username", "admin"),
                ("password", "admin-ci-password"),
            ])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        r["access_token"].as_str().unwrap().to_string()
    }
}

fn location(r: &reqwest::Response) -> String {
    r.headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

/// Follows `authorize_url` to Keycloak's login form, signs in as `user`, and
/// returns the callback URL Keycloak sends the browser to (on `server`).
async fn keycloak_login(
    browser: &reqwest::Client,
    authorize_url: &str,
    user: &str,
    password: &str,
    server: &Server,
) -> String {
    let mut url = authorize_url.to_string();
    let mut html = String::new();
    for _ in 0..5 {
        let r = browser.get(&url).send().await.unwrap();
        if r.status().is_redirection() {
            url = location(&r);
            continue;
        }
        assert_eq!(r.status(), 200, "login page");
        html = r.text().await.unwrap();
        break;
    }
    let form = html.find("kc-form-login").expect("Keycloak login form");
    let action_at = html[form..].find("action=\"").unwrap() + form + 8;
    let action =
        html[action_at..html[action_at..].find('"').unwrap() + action_at].replace("&amp;", "&");
    let r = browser
        .post(&action)
        .form(&[
            ("username", user),
            ("password", password),
            ("credentialId", ""),
        ])
        .send()
        .await
        .unwrap();
    assert!(
        r.status().is_redirection(),
        "Keycloak did not accept the sign-in: {}",
        r.status()
    );
    let to = location(&r);
    assert!(to.starts_with(PUBLIC_URL), "{to}");
    assert!(
        to.contains("iss="),
        "Keycloak sends the RFC 9207 iss parameter: {to}"
    );
    to.replacen(PUBLIC_URL, &server.base, 1)
}

async fn callback(browser: &reqwest::Client, url: &str) -> String {
    let r = browser.get(url).send().await.unwrap();
    assert_eq!(r.status(), 303);
    location(&r)
}

#[tokio::test]
async fn keycloak_sign_in_link_rotation_and_private_ca() {
    let Some(env) = test_env() else { return };
    let Some(kc) = keycloak() else { return };
    let db_url = env.fresh_database("cg_oidc_keycloak").await;
    let server = Server::spawn(
        &db_url,
        &env.redis_url,
        &[
            ("CHECKGATE_PUBLIC_URL", Some(PUBLIC_URL)),
            ("CHECKGATE_SECRET_KEY", Some(SECRET_KEY)),
            ("OIDC_EXTRA_CA_FILE", Some(kc.ca_file.as_str())),
        ],
    )
    .await;
    let (admin, _, _) = complete_setup(&server).await;
    let provider = request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(json!({
            "slug": "keycloak", "display_name": "Keycloak", "issuer": kc.issuer(),
            "client_id": "checkgate", "client_secret": CLIENT_SECRET, "enabled": true,
            "preset": "keycloak", "signing_algs": ["RS256"],
        })),
        201,
    )
    .await;
    let id = provider["id"].as_i64().unwrap();

    // Connection test: discovery over the private CA, keys, RFC 9207.
    let t = request(
        &admin,
        "POST",
        &server.url(&format!("/api/identity-providers/{id}/test")),
        None,
        200,
    )
    .await;
    assert_eq!(t["ok"], true, "{t}");
    assert!(t.to_string().contains("RFC 9207"), "{t}");

    // Alice is not linked yet.
    let b = kc.browser();
    let r = b
        .get(server.url("/api/auth/oidc/keycloak/start?return_to=/flags"))
        .send()
        .await
        .unwrap();
    let cb = keycloak_login(&b, &location(&r), "alice", "alice-ci-password", &server).await;
    assert_eq!(callback(&b, &cb).await, "/login?sso_error=not_linked");

    // The admin links Alice's Keycloak identity (prompt=login).
    let me = kc.browser();
    request(
        &me,
        "POST",
        &server.url("/api/auth/login"),
        Some(json!({ "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD })),
        200,
    )
    .await;
    let link = request(
        &me,
        "POST",
        &server.url("/api/account/identities/link"),
        Some(json!({ "provider": "keycloak" })),
        200,
    )
    .await;
    let cb = keycloak_login(
        &me,
        link["authorize_url"].as_str().unwrap(),
        "alice",
        "alice-ci-password",
        &server,
    )
    .await;
    assert_eq!(callback(&me, &cb).await, "/account?sso_linked=keycloak");

    // M2: the Keycloak preset. A test sign-in (fresh authentication) shows
    // the group and realm-role claims and verifies the provider.
    assert_eq!(provider["preset"], "keycloak");
    assert_eq!(provider["groups_claim"], "groups");
    assert_eq!(provider["roles_claim"], "realm_access.roles");
    let r = request(
        &me,
        "POST",
        &server.url(&format!("/api/identity-providers/{id}/test-sign-in")),
        None,
        200,
    )
    .await;
    let cb = keycloak_login(
        &me,
        r["authorize_url"].as_str().unwrap(),
        "alice",
        "alice-ci-password",
        &server,
    )
    .await;
    assert_eq!(callback(&me, &cb).await, "/settings/sso?sso_test=keycloak");
    let preview = request(
        &me,
        "GET",
        &server.url("/api/identity-providers/test-result"),
        None,
        200,
    )
    .await;
    assert_eq!(preview["verified"], true, "{preview}");
    assert_eq!(preview["linked"], "yours", "{preview}");
    assert_eq!(
        preview["groups"]["sample"],
        json!(["/checkgate-admins"]),
        "{preview}"
    );
    assert!(
        preview["roles"]["sample"]
            .as_array()
            .unwrap()
            .contains(&json!("release-manager")),
        "{preview}"
    );
    // The realm path is part of the preset's issuer rule.
    let (bad, _) = {
        let r = me
            .post(server.url("/api/identity-providers"))
            .header("X-Checkgate-Request", "1")
            .json(&json!({ "slug": "kc2", "display_name": "KC2", "preset": "keycloak",
                "issuer": format!("{}/checkgate", kc.base), "client_id": "x", "client_secret": "y" }))
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), ())
    };
    assert_eq!(bad, 422);

    // SSO sign-in.
    let b = kc.browser();
    let r = b
        .get(server.url("/api/auth/oidc/keycloak/start?return_to=/flags"))
        .send()
        .await
        .unwrap();
    let cb = keycloak_login(&b, &location(&r), "alice", "alice-ci-password", &server).await;
    assert_eq!(callback(&b, &cb).await, "/flags");
    let who = request(&b, "GET", &server.url("/api/auth/me"), None, 200).await;
    assert_eq!(who["email"], ADMIN_EMAIL);
    // Replaying the callback (Keycloak codes are single use; Checkgate's
    // transaction is too).
    let r = b.get(&cb).send().await.unwrap();
    assert_eq!(location(&r), "/login?sso_error=expired");
    // Another Keycloak user cannot sign in as anyone.
    let c = kc.browser();
    let r = c
        .get(server.url("/api/auth/oidc/keycloak/start"))
        .send()
        .await
        .unwrap();
    let cb = keycloak_login(&c, &location(&r), "bob", "bob-ci-password", &server).await;
    assert_eq!(callback(&c, &cb).await, "/login?sso_error=not_linked");

    // Key rotation: a new RSA key with a higher priority signs from now on.
    let token = kc.admin_token().await;
    let realm: Value = kc
        .browser()
        .get(format!("{}/admin/realms/checkgate", kc.base))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let r = kc
        .browser()
        .post(format!("{}/admin/realms/checkgate/components", kc.base))
        .bearer_auth(&token)
        .json(&json!({
            "name": "rotated-rsa", "providerId": "rsa-generated",
            "providerType": "org.keycloak.keys.KeyProvider", "parentId": realm["id"],
            "config": { "priority": ["500"], "keySize": ["2048"], "algorithm": ["RS256"],
                        "active": ["true"], "enabled": ["true"] },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "{}", r.text().await.unwrap_or_default());
    let b = kc.browser();
    let r = b
        .get(server.url("/api/auth/oidc/keycloak/start?return_to=/flags"))
        .send()
        .await
        .unwrap();
    let cb = keycloak_login(&b, &location(&r), "alice", "alice-ci-password", &server).await;
    assert_eq!(
        callback(&b, &cb).await,
        "/flags",
        "signed by the rotated key"
    );

    // Without the private CA, the same provider fails TLS (fails closed).
    let no_ca = Server::spawn(
        &db_url,
        &env.redis_url,
        &[
            ("CHECKGATE_PUBLIC_URL", Some(PUBLIC_URL)),
            ("CHECKGATE_SECRET_KEY", Some(SECRET_KEY)),
        ],
    )
    .await;
    let admin2 = common::login(&no_ca, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let t = request(
        &admin2,
        "POST",
        &no_ca.url(&format!("/api/identity-providers/{id}/test")),
        None,
        200,
    )
    .await;
    assert_eq!(t["ok"], false);
    assert!(t.to_string().contains("OIDC_EXTRA_CA_FILE"), "{t}");
    let r = kc
        .browser()
        .get(no_ca.url("/api/auth/oidc/keycloak/start"))
        .send()
        .await
        .unwrap();
    assert_eq!(location(&r), "/login?sso_error=unavailable");
}

/// v0.3.0 M4 against the real Keycloak: an account created at the first
/// sign-in when the group claim admits it (never for someone outside it),
/// Keycloak group paths and realm roles mapped to Checkgate groups, and a
/// group removal at Keycloak removing the access at the next sign-in. Uses
/// its own Keycloak user (created through the admin API), so the other
/// test's users are never changed.
#[tokio::test]
async fn keycloak_groups_and_provisioning() {
    let Some(env) = test_env() else { return };
    let Some(kc) = keycloak() else { return };
    let db_url = env.fresh_database("cg_oidc_keycloak_groups").await;
    let server = Server::spawn(
        &db_url,
        &env.redis_url,
        &[
            ("CHECKGATE_PUBLIC_URL", Some(PUBLIC_URL)),
            ("CHECKGATE_SECRET_KEY", Some(SECRET_KEY)),
            ("OIDC_EXTRA_CA_FILE", Some(kc.ca_file.as_str())),
        ],
    )
    .await;
    let (admin, _, _) = complete_setup(&server).await;
    let id = request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(json!({
            "slug": "keycloak", "display_name": "Keycloak", "issuer": kc.issuer(),
            "client_id": "checkgate", "client_secret": CLIENT_SECRET, "enabled": true,
            "preset": "keycloak", "signing_algs": ["RS256"],
        })),
        201,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let env_id = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/environments")),
        Some(json!({ "name": "KC", "slug": "kc-groups" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut groups = Vec::new();
    for (name, role) in [
        ("Admins from Keycloak", "editor"),
        ("Release managers", "viewer"),
    ] {
        let g = request(
            &admin,
            "POST",
            &server.url("/api/groups"),
            Some(json!({ "name": name })),
            201,
        )
        .await["id"]
            .as_i64()
            .unwrap();
        let r = admin
            .put(server.url(&format!("/api/projects/{project}/groups/{g}")))
            .header("X-Checkgate-Request", "1")
            .json(&json!({ "role": role }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 204);
        groups.push(g);
    }
    for (claim, value, g) in [
        ("groups", "/checkgate-admins", groups[0]),
        ("roles", "release-manager", groups[1]),
    ] {
        request(
            &admin,
            "POST",
            &server.url(&format!("/api/identity-providers/{id}/group-mappings")),
            Some(json!({ "claim": claim, "value": value, "group_id": g })),
            201,
        )
        .await;
    }
    request(
        &admin,
        "PUT",
        &server.url(&format!("/api/identity-providers/{id}/provisioning")),
        Some(
            json!({ "jit_mode": "claim", "jit_values": ["/checkgate-admins"],
                     "group_grant_hours": 24 }),
        ),
        200,
    )
    .await;

    // A Keycloak user of this test: in /checkgate-admins, with the realm role.
    let token = kc.admin_token().await;
    let kc_admin = kc.browser();
    let api = format!("{}/admin/realms/checkgate", kc.base);
    let r = kc_admin
        .post(format!("{api}/users"))
        .bearer_auth(&token)
        .json(&json!({
            "username": "m4-carol", "enabled": true, "email": "carol.m4@keycloak.test",
            "emailVerified": true, "firstName": "Carol", "lastName": "Example",
            "credentials": [{ "type": "password", "value": "carol-ci-password", "temporary": false }],
        }))
        .send()
        .await
        .unwrap();
    assert!(
        r.status().is_success() || r.status() == 409,
        "{}",
        r.status()
    );
    let users: Value = kc_admin
        .get(format!("{api}/users?username=m4-carol&exact=true"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let carol = users[0]["id"].as_str().unwrap().to_string();
    let found: Value = kc_admin
        .get(format!("{api}/groups?search=checkgate-admins"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let group_id = found[0]["id"].as_str().unwrap().to_string();
    let membership = format!("{api}/users/{carol}/groups/{group_id}");
    let r = kc_admin
        .put(&membership)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    // A second Keycloak group keeps the groups claim present after the
    // removal below (Keycloak may leave the claim out for someone in no
    // group, and an absent claim gives no group access at all).
    kc_admin
        .post(format!("{api}/groups"))
        .bearer_auth(&token)
        .json(&json!({ "name": "m4-other" }))
        .send()
        .await
        .unwrap();
    let other: Value = kc_admin
        .get(format!("{api}/groups?search=m4-other"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let other_id = other[0]["id"].as_str().unwrap().to_string();
    let r = kc_admin
        .put(format!("{api}/users/{carol}/groups/{other_id}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    let role: Value = kc_admin
        .get(format!("{api}/roles/release-manager"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let r = kc_admin
        .post(format!("{api}/users/{carol}/role-mappings/realm"))
        .bearer_auth(&token)
        .json(&json!([role]))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());

    let sign_in = |user: &'static str, password: &'static str| {
        let b = kc.browser();
        let start = server.url("/api/auth/oidc/keycloak/start?return_to=/flags");
        let srv = &server;
        async move {
            let r = b.get(start).send().await.unwrap();
            let cb = keycloak_login(&b, &location(&r), user, password, srv).await;
            let landed = callback(&b, &cb).await;
            (b, landed)
        }
    };

    // Bob is not in /checkgate-admins: not admitted, no account.
    let (_, landed) = sign_in("bob", "bob-ci-password").await;
    assert_eq!(landed, "/login?sso_error=not_linked");

    // Carol: an account at the first sign-in, in both groups.
    let (carol_b, landed) = sign_in("m4-carol", "carol-ci-password").await;
    assert_eq!(landed, "/flags");
    let me = request(&carol_b, "GET", &server.url("/api/auth/me"), None, 200).await;
    assert_eq!(me["email"], "carol.m4@keycloak.test");
    let flags = server.url(&format!("/api/environments/{env_id}/flags"));
    let write = |b: &reqwest::Client, key: &str| {
        let b = b.clone();
        let flags = flags.clone();
        let key = key.to_string();
        async move {
            b.post(flags)
                .header("X-Checkgate-Request", "1")
                .json(&json!({ "key": key, "is_enabled": false, "rollout_percentage": 0, "rules": [] }))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    assert_eq!(
        write(&carol_b, "kc-1").await,
        200,
        "Editor through the group path"
    );

    // Removed from the group at Keycloak: the next sign-in removes the
    // Editor group; the realm role still gives Viewer.
    let r = kc_admin
        .delete(&membership)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    let (carol_b, landed) = sign_in("m4-carol", "carol-ci-password").await;
    assert_eq!(landed, "/flags");
    assert_eq!(write(&carol_b, "kc-2").await, 403);
    assert_eq!(
        carol_b.get(&flags).send().await.unwrap().status().as_u16(),
        200,
        "Viewer through the realm role"
    );

    // Clean up the Keycloak user for reruns.
    kc_admin
        .delete(format!("{api}/users/{carol}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
}
