#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! OpenID Connect sign-in and account linking (v0.3.0 M1b).
//!
//! The real server binary against the in-process mock provider
//! (`common/mock_idp.rs`). Covers the protocol checks (state, PKCE, nonce,
//! issuer, audience, azp, iat, nbf, exp, algorithms, keys, RFC 9207),
//! replay, linking and its races, disabled accounts, revocation across two
//! instances, outbound-request safety, secret handling and the admin API.
//!
//! Needs `CHECKGATE_TEST_DATABASE_URL` and `CHECKGATE_TEST_REDIS_URL`.

mod common;
#[path = "common/mock_idp.rs"]
mod mock_idp;

use std::sync::atomic::Ordering;

use common::{ADMIN_EMAIL, ADMIN_PASSWORD, Server, complete_setup, request, test_env};
use mock_idp::{
    CLIENT_ID, CLIENT_SECRET, Key, MockIdp, PUBLIC_URL, Signing, browser, finish, sign_in,
};
use serde_json::{Value, json};

const SECRET_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

fn sso_env() -> Vec<(&'static str, Option<&'static str>)> {
    vec![
        ("OIDC_ALLOW_INSECURE_HTTP", Some("true")),
        ("CHECKGATE_PUBLIC_URL", Some(PUBLIC_URL)),
        ("CHECKGATE_SECRET_KEY", Some(SECRET_KEY)),
        // Many sign-ins from one address; the limiter has its own tests.
        ("RATE_LIMIT_AUTH_PER_MINUTE", Some("10000")),
    ]
}

struct World {
    server: Server,
    admin: reqwest::Client,
    idp: MockIdp,
    provider_id: i64,
    db_url: String,
    redis_url: String,
}

async fn world(name: &str, issuer_path: &str) -> Option<World> {
    let env = test_env()?;
    let db_url = env.fresh_database(name).await;
    let server = Server::spawn(&db_url, &env.redis_url, &sso_env()).await;
    let (admin, _, _) = complete_setup(&server).await;
    let idp = MockIdp::start(issuer_path).await;
    let created = request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(json!({
            "slug": "mock", "display_name": "Mock IdP", "issuer": idp.issuer(),
            "client_id": CLIENT_ID, "client_secret": CLIENT_SECRET,
            "signing_algs": ["ES256", "RS256", "EdDSA", "ES384"], "enabled": true,
        })),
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

/// A browser signed in with the admin password.
async fn password_browser(server: &Server) -> reqwest::Client {
    let b = browser();
    request(
        &b,
        "POST",
        &server.url("/api/auth/login"),
        Some(json!({ "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD })),
        200,
    )
    .await;
    b
}

async fn start_link(b: &reqwest::Client, server: &Server, body: Value, expected: u16) -> Value {
    request(
        b,
        "POST",
        &server.url("/api/account/identities/link"),
        Some(body),
        expected,
    )
    .await
}

/// Links the admin account to the mock provider's current subject.
async fn link_admin(w: &World) -> reqwest::Client {
    let b = password_browser(&w.server).await;
    let r = start_link(&b, &w.server, json!({ "provider": "mock" }), 200).await;
    let landing = finish(&b, &w.server.base, r["authorize_url"].as_str().unwrap()).await;
    assert_eq!(landing.location, "/account?sso_linked=mock", "{landing:?}");
    b
}

async fn me_status(b: &reqwest::Client, server: &Server) -> u16 {
    b.get(server.url("/api/auth/me"))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

async fn db(w: &World) -> sqlx::PgPool {
    sqlx::PgPool::connect(&w.db_url).await.unwrap()
}

#[tokio::test]
async fn sign_in_after_explicit_link() {
    let Some(w) = world("cg_oidc_happy", "").await else {
        return;
    };
    // Nothing is linked: the provider's user cannot sign in.
    let b = browser();
    let landing = sign_in(&b, &w.server.base, "mock").await;
    assert_eq!(landing.error().as_deref(), Some("not_linked"));
    assert_eq!(me_status(&b, &w.server).await, 401);

    // The public list shows the button.
    let list: Value = reqwest::get(w.server.url("/api/auth/providers"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list, json!([{ "slug": "mock", "name": "Mock IdP" }]));

    let linked_browser = link_admin(&w).await;
    let ids = request(
        &linked_browser,
        "GET",
        &w.server.url("/api/account/identities"),
        None,
        200,
    )
    .await;
    assert_eq!(ids.as_array().unwrap().len(), 1);
    assert_eq!(ids[0]["provider"], "mock");
    assert_eq!(ids[0]["email_at_link"], "alice@idp.test");

    // Now SSO signs in as the admin, back to the requested page.
    let b = browser();
    let landing = sign_in(&b, &w.server.base, "mock").await;
    assert_eq!(landing.location, "/flags", "{landing:?}");
    let me = request(&b, "GET", &w.server.url("/api/auth/me"), None, 200).await;
    assert_eq!(me["email"], ADMIN_EMAIL);
    let sessions = request(&b, "GET", &w.server.url("/api/account/sessions"), None, 200).await;
    let current = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["current"] == true)
        .unwrap();
    assert_eq!(current["auth_method"], "oidc");
    // D-05: eight hours, not the seven days of a password session.
    let pool = db(&w).await;
    let secs: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM expires_at - created_at)::float8 FROM user_sessions \
         WHERE auth_method = 'oidc' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!((secs - 8.0 * 3600.0).abs() < 5.0, "{secs}");
    let provider: Option<i64> = sqlx::query_scalar(
        "SELECT provider_id FROM user_sessions WHERE auth_method = 'oidc' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(provider, Some(w.provider_id));
    // Audited, without secrets.
    let events: Vec<(String, String, Option<Value>)> = sqlx::query_as(
        "SELECT action, outcome, details FROM audit_events WHERE action LIKE 'auth.sso.%' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let kinds: Vec<(&str, &str)> = events
        .iter()
        .map(|(a, o, _)| (a.as_str(), o.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("auth.sso.login", "denied"),
            ("auth.sso.link", "success"),
            ("auth.sso.login", "success")
        ]
    );
    // Logout ends the SSO session like any other.
    request(&b, "POST", &w.server.url("/api/auth/logout"), None, 204).await;
    assert_eq!(me_status(&b, &w.server).await, 401);
}

#[tokio::test]
async fn email_never_links_or_signs_in() {
    let Some(w) = world("cg_oidc_email", "").await else {
        return;
    };
    // A provider account claiming the admin's (verified) address.
    w.idp.set(|k| {
        k.sub = "mallory".into();
        k.email = Some(ADMIN_EMAIL.into());
    });
    let b = browser();
    let landing = sign_in(&b, &w.server.base, "mock").await;
    assert_eq!(landing.error().as_deref(), Some("not_linked"));
    assert_eq!(me_status(&b, &w.server).await, 401);
    let pool = db(&w).await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM user_identities")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(users, 1, "no account is created");
}

/// One knob per case; each must end without a session, with the shown code.
#[tokio::test]
async fn protocol_negative_cases() {
    let Some(w) = world("cg_oidc_negative", "").await else {
        return;
    };
    link_admin(&w).await;
    w.idp.add_key("rsa", Key::rsa());
    w.idp.add_key("ed", Key::ed25519());
    w.idp.add_key("other", Key::es256());
    let now = || {
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap()
    };
    type Case = (
        &'static str,
        Box<dyn Fn(&mut mock_idp::Knobs)>,
        &'static str,
    );
    let cases: Vec<Case> = vec![
        (
            "nonce",
            Box::new(|k| {
                k.claims.insert("nonce".into(), json!("other"));
            }),
            "invalid_response",
        ),
        (
            "no nonce",
            Box::new(|k| {
                k.claims.insert("nonce".into(), Value::Null);
            }),
            "invalid_response",
        ),
        (
            "aud",
            Box::new(|k| {
                k.claims.insert("aud".into(), json!("someone-else"));
            }),
            "invalid_response",
        ),
        (
            "extra aud",
            Box::new(|k| {
                k.claims.insert("aud".into(), json!([CLIENT_ID, "other"]));
            }),
            "invalid_response",
        ),
        (
            "azp",
            Box::new(|k| {
                k.claims.insert("azp".into(), json!("other"));
            }),
            "invalid_response",
        ),
        (
            "iss",
            Box::new(|k| {
                k.claims.insert("iss".into(), json!("https://evil.example"));
            }),
            "invalid_response",
        ),
        (
            "exp",
            Box::new(move |k| {
                k.claims.insert("exp".into(), json!(now() - 10));
            }),
            "invalid_response",
        ),
        (
            "iat future",
            Box::new(move |k| {
                k.claims.insert("iat".into(), json!(now() + 120));
            }),
            "invalid_response",
        ),
        (
            "iat stale",
            Box::new(move |k| {
                k.claims.insert("iat".into(), json!(now() - 3600));
            }),
            "invalid_response",
        ),
        (
            "no iat",
            Box::new(|k| {
                k.claims.insert("iat".into(), Value::Null);
            }),
            "invalid_response",
        ),
        (
            "nbf",
            Box::new(move |k| {
                k.claims.insert("nbf".into(), json!(now() + 600));
            }),
            "invalid_response",
        ),
        (
            "no sub",
            Box::new(|k| {
                k.claims.insert("sub".into(), Value::Null);
            }),
            "invalid_response",
        ),
        (
            "long sub",
            Box::new(|k| {
                k.claims.insert("sub".into(), json!("x".repeat(300)));
            }),
            "invalid_response",
        ),
        (
            "alg none",
            Box::new(|k| {
                k.signing = Signing::Unsigned;
            }),
            "invalid_response",
        ),
        (
            "HS256 with the client secret",
            Box::new(|k| {
                k.signing = Signing::Hs256;
            }),
            "invalid_response",
        ),
        (
            "signed by an unpublished key",
            Box::new(|k| {
                k.signing = Signing::Mislabelled {
                    key_kid: "other".into(),
                    header_kid: "k1".into(),
                };
            }),
            "invalid_response",
        ),
        (
            "unknown kid",
            Box::new(|k| {
                k.signing = Signing::Mislabelled {
                    key_kid: "other".into(),
                    header_kid: "nope".into(),
                };
            }),
            "invalid_response",
        ),
        (
            "crit header",
            Box::new(|k| {
                k.header.insert("crit".into(), json!(["exp"]));
            }),
            "invalid_response",
        ),
        (
            "RS256 key, ES256 header",
            Box::new(|k| {
                k.published = vec!["k1".into(), "rsa".into()];
                k.signing = Signing::Mislabelled {
                    key_kid: "k1".into(),
                    header_kid: "rsa".into(),
                };
            }),
            "invalid_response",
        ),
        (
            "no id_token",
            Box::new(|k| {
                k.omit_id_token = true;
            }),
            "invalid_response",
        ),
        (
            "token endpoint 500",
            Box::new(|k| {
                k.token_status = 500;
            }),
            "invalid_response",
        ),
        (
            "token body not JSON object",
            Box::new(|k| {
                k.token_body = Some(json!(["x"]));
            }),
            "invalid_response",
        ),
        (
            "RFC 9207 iss mismatch",
            Box::new(|k| {
                k.iss_param = Some("https://evil.example".into());
            }),
            "invalid_response",
        ),
        (
            "provider refused",
            Box::new(|k| {
                k.authorize_error = Some("access_denied".into());
            }),
            "cancelled",
        ),
        (
            "provider error",
            Box::new(|k| {
                k.authorize_error = Some("server_error".into());
            }),
            "provider_error",
        ),
        (
            "userinfo sub mismatch (opt-in)",
            Box::new(|k| {
                k.userinfo_sub = Some("someone".into());
            }),
            "invalid_response",
        ),
    ];
    // Opt in to userinfo for the last case only.
    let pool = db(&w).await;
    for (name, knob, want) in cases {
        w.idp.reset();
        w.idp
            .set(|k| k.published = vec!["k1".into(), "rsa".into(), "ed".into()]);
        w.idp.set(|k| knob(k));
        if name.starts_with("userinfo") {
            request(
                &w.admin,
                "PATCH",
                &w.server
                    .url(&format!("/api/identity-providers/{}", w.provider_id)),
                Some(json!({ "userinfo": true })),
                200,
            )
            .await;
        }
        let b = browser();
        let landing = sign_in(&b, &w.server.base, "mock").await;
        assert_eq!(
            landing.error().as_deref(),
            Some(want),
            "{name}: {landing:?}"
        );
        assert_eq!(me_status(&b, &w.server).await, 401, "{name}");
    }
    // The good path still works, with every supported algorithm.
    for kid in ["k1", "rsa", "ed"] {
        w.idp.reset();
        w.idp.set(|k| {
            k.published = vec!["k1".into(), "rsa".into(), "ed".into()];
            k.signing = Signing::Kid(kid.into());
        });
        let b = browser();
        assert_eq!(
            sign_in(&b, &w.server.base, "mock").await.location,
            "/flags",
            "{kid}"
        );
    }
    let sessions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM user_sessions WHERE auth_method = 'oidc'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sessions, 3, "only the three good sign-ins made sessions");
    let reasons: Vec<String> = sqlx::query_scalar(
        "SELECT details->>'reason' FROM audit_events WHERE action = 'auth.sso.login' AND outcome <> 'success'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for r in [
        "token_nonce",
        "token_audience",
        "token_azp",
        "token_issuer",
        "token_expired",
        "token_iat_future",
        "token_iat_stale",
        "token_nbf",
        "token_algorithm",
        "token_signature",
        "token_unknown_key",
        "token_crit_header",
        "iss_parameter_mismatch",
        "userinfo_subject_mismatch",
        "id_token_missing",
    ] {
        assert!(
            reasons.iter().any(|x| x == r),
            "missing audit reason {r}: {reasons:?}"
        );
    }
}

#[tokio::test]
async fn state_transaction_and_replay() {
    let Some(w) = world("cg_oidc_state", "").await else {
        return;
    };
    link_admin(&w).await;
    // No transaction cookie (another browser): refused before the token
    // endpoint.
    let a = browser();
    let r = a
        .get(w.server.url("/api/auth/oidc/mock/start"))
        .send()
        .await
        .unwrap();
    let authorize = r.headers()["location"].to_str().unwrap().to_string();
    let idp_redirect = a.get(&authorize).send().await.unwrap();
    let callback = idp_redirect.headers()["location"]
        .to_str()
        .unwrap()
        .replacen(PUBLIC_URL, &w.server.base, 1);
    let tokens_before = w.idp.hits().token.load(Ordering::SeqCst);
    let other = browser();
    let r = other.get(&callback).send().await.unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=expired");
    // Tampered state with the right cookie.
    let tampered = callback.replace("state=", "state=x");
    let r = a.get(&tampered).send().await.unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=expired");
    assert_eq!(
        w.idp.hits().token.load(Ordering::SeqCst),
        tokens_before,
        "no token request without a matching state"
    );
    // The tampered attempt consumed the cookie: the genuine callback now fails too.
    let r = a.get(&callback).send().await.unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=expired");

    // Replay of a completed callback, with a copy of the transaction cookie,
    // against a provider that accepts codes twice: completes at most once.
    w.idp.set(|k| k.reusable_codes = true);
    let b = browser();
    let r = b
        .get(w.server.url("/api/auth/oidc/mock/start"))
        .send()
        .await
        .unwrap();
    let cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let landing = finish(
        &b,
        &w.server.base,
        r.headers()["location"].to_str().unwrap(),
    )
    .await;
    assert_eq!(landing.location, "/", "no return_to: the dashboard home");
    let thief = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let r = thief
        .get(&landing.callback)
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=expired");
    for c in r.headers().get_all("set-cookie") {
        let c = c.to_str().unwrap();
        assert!(
            !c.starts_with("cg_session=") || c.starts_with("cg_session=;"),
            "{c}"
        );
    }
    let pool = db(&w).await;
    let replays: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE details->>'reason' = 'transaction_replayed'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(replays, 1);

    // return_to: only same-origin paths survive.
    for (raw, want) in [
        ("//evil.example", "/"),
        ("https://evil.example", "/"),
        ("/%2Fevil.example", "/"),
        ("/projects", "/projects"),
    ] {
        let d = browser();
        let r = d
            .get(w.server.url(&format!(
                "/api/auth/oidc/mock/start?return_to={}",
                urlencode(raw)
            )))
            .send()
            .await
            .unwrap();
        let landing = finish(
            &d,
            &w.server.base,
            r.headers()["location"].to_str().unwrap(),
        )
        .await;
        assert_eq!(landing.location, want, "{raw}");
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'/' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[tokio::test]
async fn rfc9207_required_when_advertised() {
    let Some(w) = world("cg_oidc_rfc9207", "").await else {
        return;
    };
    link_admin(&w).await;
    w.idp.set(|k| k.advertise_iss = true);
    request(
        &w.admin,
        "POST",
        &w.server
            .url(&format!("/api/identity-providers/{}/test", w.provider_id)),
        None,
        200,
    )
    .await;
    let b = browser();
    assert_eq!(sign_in(&b, &w.server.base, "mock").await.location, "/flags");
    // Advertised but missing: refused (mix-up defence).
    w.idp.set(|k| k.iss_param = None);
    let b = browser();
    let r = b
        .get(w.server.url("/api/auth/oidc/mock/start"))
        .send()
        .await
        .unwrap();
    let authorize = r.headers()["location"].to_str().unwrap().to_string();
    let idp = b.get(&authorize).send().await.unwrap();
    let callback =
        idp.headers()["location"]
            .to_str()
            .unwrap()
            .replacen(PUBLIC_URL, &w.server.base, 1);
    let stripped = strip_param(&callback, "iss");
    let r = b.get(&stripped).send().await.unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=invalid_response");
}

fn strip_param(url: &str, name: &str) -> String {
    let mut u = reqwest::Url::parse(url).unwrap();
    let pairs: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| k != name)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    u.query_pairs_mut().clear().extend_pairs(pairs);
    u.to_string()
}

#[tokio::test]
async fn key_rotation_and_bounded_refresh() {
    let Some(w) = world("cg_oidc_rotation", "").await else {
        return;
    };
    link_admin(&w).await;
    let jwks = || w.idp.hits().jwks.load(Ordering::SeqCst);
    let b = browser();
    assert_eq!(sign_in(&b, &w.server.base, "mock").await.location, "/flags");
    let after_first = jwks();
    // Rotation: k2 replaces k1. The unknown kid triggers one refresh.
    w.idp.add_key("k2", Key::es256());
    w.idp.set(|k| {
        k.published = vec!["k2".into()];
        k.signing = Signing::Kid("k2".into());
    });
    let b = browser();
    assert_eq!(sign_in(&b, &w.server.base, "mock").await.location, "/flags");
    assert_eq!(jwks(), after_first + 1, "one refresh for the rotated key");
    // Another unknown kid within five minutes: no fetch, refused.
    w.idp.add_key("k3", Key::es256());
    w.idp.set(|k| {
        k.published = vec!["k2".into(), "k3".into()];
        k.signing = Signing::Kid("k3".into());
    });
    for _ in 0..3 {
        let b = browser();
        assert_eq!(
            sign_in(&b, &w.server.base, "mock").await.error().as_deref(),
            Some("invalid_response")
        );
    }
    assert_eq!(
        jwks(),
        after_first + 1,
        "attacker-chosen kids cannot force fetches"
    );
    // The removed k1 no longer verifies.
    w.idp.set(|k| k.signing = Signing::Kid("k1".into()));
    let b = browser();
    assert_eq!(
        sign_in(&b, &w.server.base, "mock").await.error().as_deref(),
        Some("invalid_response")
    );
}

#[tokio::test]
async fn provider_outage_is_isolated() {
    let Some(w) = world("cg_oidc_outage", "").await else {
        return;
    };
    link_admin(&w).await;
    let b = browser();
    assert_eq!(sign_in(&b, &w.server.base, "mock").await.location, "/flags");
    // Discovery starts failing: cached metadata keeps sign-in working.
    w.idp.set(|k| k.discovery_status = 503);
    let b = browser();
    assert_eq!(sign_in(&b, &w.server.base, "mock").await.location, "/flags");
    // The provider disappears entirely.
    w.idp.stop();
    let started = std::time::Instant::now();
    let c = browser();
    let r = c
        .get(w.server.url("/api/auth/oidc/mock/start"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 303);
    // Metadata is cached, so start still redirects; the token exchange fails.
    let authorize = r.headers()["location"].to_str().unwrap().to_string();
    assert!(c.get(&authorize).send().await.is_err(), "provider is down");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    // Password sign-in, existing SSO sessions and SDK paths are unaffected.
    assert_eq!(me_status(&b, &w.server).await, 200);
    let p = password_browser(&w.server).await;
    assert_eq!(me_status(&p, &w.server).await, 200);
    let health = reqwest::get(w.server.url("/health")).await.unwrap();
    assert_eq!(health.status(), 200);
}

#[tokio::test]
async fn discovery_failures_are_negative_cached() {
    let Some(w) = world("cg_oidc_negcache", "").await else {
        return;
    };
    w.idp.set(|k| k.discovery_status = 500);
    for _ in 0..5 {
        let b = browser();
        let r = b
            .get(w.server.url("/api/auth/oidc/mock/start"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.headers()["location"], "/login?sso_error=unavailable");
    }
    assert_eq!(
        w.idp.hits().discovery.load(Ordering::SeqCst),
        1,
        "one fetch per 60 s after a failure"
    );
}

#[tokio::test]
async fn discovery_derived_destinations_are_checked() {
    let Some(w) = world("cg_oidc_ssrf", "").await else {
        return;
    };
    for (name, patch, want) in [
        (
            "jwks at metadata address",
            json!({ "jwks_uri": "http://169.254.169.254/latest/meta-data/" }),
            "destination_refused",
        ),
        (
            "token at NAT64 metadata",
            json!({ "token_endpoint": "http://[64:ff9b::a9fe:a9fe]/token" }),
            "destination_refused",
        ),
        (
            "userinfo with credentials",
            json!({ "userinfo_endpoint": "http://u:p@127.0.0.1/" }),
            "invalid_url",
        ),
        (
            "issuer mismatch",
            json!({ "issuer": "https://evil.example" }),
            "issuer_mismatch",
        ),
    ] {
        w.idp.reset();
        w.idp
            .set(|k| k.discovery = patch.as_object().unwrap().clone());
        // The test endpoint forgets the cache, so the next sign-in refetches.
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
        let t = request(
            &w.admin,
            "POST",
            &w.server
                .url(&format!("/api/identity-providers/{}/test", w.provider_id)),
            None,
            200,
        )
        .await;
        assert_eq!(t["ok"], false, "{name}: {t}");
        let pool = db(&w).await;
        let reasons: Value = sqlx::query_scalar(
            "SELECT details->'reasons' FROM audit_events WHERE action = 'admin.idp.test' ORDER BY id DESC LIMIT 1",
        )
        .fetch_one(&pool).await.unwrap();
        assert!(
            reasons.as_array().unwrap().iter().any(|r| r == want),
            "{name}: {reasons}"
        );
    }
    // Oversized key set: refused without reading it all.
    w.idp.reset();
    w.idp.set(|k| k.jwks_body = Some(vec![b' '; 100 * 1024]));
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    let t = request(
        &w.admin,
        "POST",
        &w.server
            .url(&format!("/api/identity-providers/{}/test", w.provider_id)),
        None,
        200,
    )
    .await;
    assert_eq!(t["ok"], false);
    let detail = t["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "signing_keys")
        .unwrap()["detail"]
        .clone();
    assert!(detail.as_str().unwrap().contains("64 KiB"), "{detail}");
    // Tests never echo a response body.
    assert!(!t.to_string().contains("    "));
}

#[tokio::test]
async fn linking_rules() {
    let Some(w) = world("cg_oidc_linking", "").await else {
        return;
    };
    let pool = db(&w).await;
    let b = password_browser(&w.server).await;
    // Not recent: needs the password.
    sqlx::query("UPDATE user_sessions SET created_at = NOW() - interval '10 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    start_link(&b, &w.server, json!({ "provider": "mock" }), 401).await;
    start_link(
        &b,
        &w.server,
        json!({ "provider": "mock", "password": "wrong" }),
        401,
    )
    .await;
    let r = start_link(
        &b,
        &w.server,
        json!({ "provider": "mock", "password": ADMIN_PASSWORD }),
        200,
    )
    .await;
    let authorize = r["authorize_url"].as_str().unwrap().to_string();
    assert!(
        authorize.contains("prompt=login"),
        "linking forces re-authentication at the provider"
    );
    // A token cannot link.
    let token = request(
        &b,
        "POST",
        &w.server.url("/api/tokens"),
        Some(json!({ "name": "t", "scope": "read_write" })),
        200,
    )
    .await;
    let pat = common::bearer_client(token["token"].as_str().unwrap());
    let r = pat
        .post(w.server.url("/api/account/identities/link"))
        .json(&json!({ "provider": "mock" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);

    // The initiating session ends before the callback: no link.
    let b2 = password_browser(&w.server).await;
    let r = start_link(&b2, &w.server, json!({ "provider": "mock" }), 200).await;
    request(
        &b2,
        "POST",
        &w.server.url("/api/account/sessions/revoke-all"),
        None,
        200,
    )
    .await;
    // That signed the administrator out everywhere; sign in again.
    let admin = common::login(&w.server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let landing = finish(&b2, &w.server.base, r["authorize_url"].as_str().unwrap()).await;
    assert_eq!(landing.location, "/account?sso_error=session_ended");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM user_identities")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);

    // Link works, then the same provider identity cannot join another account.
    link_admin(&w).await;
    request(&admin, "POST", &w.server.url("/api/users"),
        Some(json!({ "email": "bob@acme.test", "name": "Bob", "password": "bobpassword1", "role": "viewer" })), 200).await;
    let bob = browser();
    request(
        &bob,
        "POST",
        &w.server.url("/api/auth/login"),
        Some(json!({ "email": "bob@acme.test", "password": "bobpassword1" })),
        200,
    )
    .await;
    let r = start_link(&bob, &w.server, json!({ "provider": "mock" }), 200).await;
    let landing = finish(&bob, &w.server.base, r["authorize_url"].as_str().unwrap()).await;
    assert_eq!(landing.location, "/account?sso_error=already_linked");
    // The admin already has an identity at this provider.
    let admin_b = password_browser(&w.server).await;
    start_link(&admin_b, &w.server, json!({ "provider": "mock" }), 409).await;

    // Race: Bob starts two links for two different provider accounts; both
    // callbacks run concurrently; exactly one wins.
    let bob2 = browser();
    request(
        &bob2,
        "POST",
        &w.server.url("/api/auth/login"),
        Some(json!({ "email": "bob@acme.test", "password": "bobpassword1" })),
        200,
    )
    .await;
    let r1 = start_link(&bob, &w.server, json!({ "provider": "mock" }), 200).await;
    let r2 = start_link(&bob2, &w.server, json!({ "provider": "mock" }), 200).await;
    w.idp.set(|k| {
        k.sub = "bob-one".into();
        k.token_delay_ms = 300;
    });
    let i1 = bob
        .get(r1["authorize_url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    w.idp.set(|k| k.sub = "bob-two".into());
    let i2 = bob2
        .get(r2["authorize_url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    let c1 = i1.headers()["location"]
        .to_str()
        .unwrap()
        .replacen(PUBLIC_URL, &w.server.base, 1);
    let c2 = i2.headers()["location"]
        .to_str()
        .unwrap()
        .replacen(PUBLIC_URL, &w.server.base, 1);
    let (x, y) = tokio::join!(bob.get(&c1).send(), bob2.get(&c2).send());
    let mut outcomes = vec![
        x.unwrap().headers()["location"]
            .to_str()
            .unwrap()
            .to_string(),
        y.unwrap().headers()["location"]
            .to_str()
            .unwrap()
            .to_string(),
    ];
    outcomes.sort();
    assert_eq!(
        outcomes,
        [
            "/account?sso_error=link_conflict",
            "/account?sso_linked=mock"
        ]
    );
    let bob_links: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM user_identities i JOIN users u ON u.id = i.user_id WHERE u.email = 'bob@acme.test'",
    )
    .fetch_one(&pool).await.unwrap();
    assert_eq!(bob_links, 1);
}

#[tokio::test]
async fn disabled_accounts_unlink_and_provider_removal_across_instances() {
    let Some(w) = world("cg_oidc_lifecycle", "").await else {
        return;
    };
    let second = Server::spawn(&w.db_url, &w.redis_url, &sso_env()).await;
    request(&w.admin, "POST", &w.server.url("/api/users"),
        Some(json!({ "email": "carol@acme.test", "name": "Carol", "password": "carolpassword1", "role": "editor" })), 200).await;
    let carol = browser();
    request(
        &carol,
        "POST",
        &w.server.url("/api/auth/login"),
        Some(json!({ "email": "carol@acme.test", "password": "carolpassword1" })),
        200,
    )
    .await;
    w.idp.set(|k| k.sub = "carol-sub".into());
    let r = start_link(&carol, &w.server, json!({ "provider": "mock" }), 200).await;
    assert_eq!(
        finish(&carol, &w.server.base, r["authorize_url"].as_str().unwrap())
            .await
            .location,
        "/account?sso_linked=mock"
    );
    let users = request(&w.admin, "GET", &w.server.url("/api/users"), None, 200).await;
    let carol_id = users
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["email"] == "carol@acme.test")
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    // SSO session made on instance 1, used on instance 2.
    let s = browser();
    assert_eq!(sign_in(&s, &w.server.base, "mock").await.location, "/flags");
    let on_second = |b: &reqwest::Client| {
        let url = second.url("/api/auth/me");
        let b = b.clone();
        async move { b.get(url).send().await.unwrap().status().as_u16() }
    };
    // Cookies are host-scoped: the same jar is sent to both instances.
    assert_eq!(on_second(&s).await, 200);

    // Disable: sessions end everywhere; SSO sign-in is refused.
    request(
        &w.admin,
        "POST",
        &w.server.url(&format!("/api/users/{carol_id}/disable")),
        None,
        200,
    )
    .await;
    assert_eq!(on_second(&s).await, 401);
    let again = browser();
    assert_eq!(
        sign_in(&again, &second.base, "mock")
            .await
            .error()
            .as_deref(),
        Some("account_disabled")
    );
    request(
        &w.admin,
        "POST",
        &w.server.url(&format!("/api/users/{carol_id}/enable")),
        None,
        200,
    )
    .await;

    // Unlink ends the sessions that identity signed in.
    let s = browser();
    assert_eq!(sign_in(&s, &second.base, "mock").await.location, "/flags");
    let carol = browser();
    request(
        &carol,
        "POST",
        &w.server.url("/api/auth/login"),
        Some(json!({ "email": "carol@acme.test", "password": "carolpassword1" })),
        200,
    )
    .await;
    let ids = request(
        &carol,
        "GET",
        &w.server.url("/api/account/identities"),
        None,
        200,
    )
    .await;
    let id = ids[0]["id"].as_i64().unwrap();
    request(
        &carol,
        "DELETE",
        &w.server.url(&format!("/api/account/identities/{id}")),
        None,
        204,
    )
    .await;
    assert_eq!(on_second(&s).await, 401);
    assert_eq!(on_second(&carol).await, 200, "the password session stays");
    assert_eq!(
        sign_in(&browser(), &w.server.base, "mock")
            .await
            .error()
            .as_deref(),
        Some("not_linked")
    );

    // Relink, sign in, then the administrator disables the provider.
    let r = start_link(&carol, &w.server, json!({ "provider": "mock" }), 200).await;
    finish(&carol, &w.server.base, r["authorize_url"].as_str().unwrap()).await;
    let s = browser();
    assert_eq!(sign_in(&s, &w.server.base, "mock").await.location, "/flags");
    request(
        &w.admin,
        "PATCH",
        &w.server
            .url(&format!("/api/identity-providers/{}", w.provider_id)),
        Some(json!({ "enabled": false })),
        200,
    )
    .await;
    assert_eq!(on_second(&s).await, 401);
    let r = browser()
        .get(second.url("/api/auth/oidc/mock/start"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=unavailable");
    let list: Value = reqwest::get(second.url("/api/auth/providers"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list, json!([]));
    // Delete removes the links.
    request(
        &w.admin,
        "DELETE",
        &w.server
            .url(&format!("/api/identity-providers/{}", w.provider_id)),
        None,
        204,
    )
    .await;
    let pool = db(&w).await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM user_identities")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn secrets_are_never_exposed_or_logged() {
    let Some(w) = world("cg_oidc_secrets", "").await else {
        return;
    };
    link_admin(&w).await;
    let b = browser();
    assert_eq!(sign_in(&b, &w.server.base, "mock").await.location, "/flags");
    let list = request(
        &w.admin,
        "GET",
        &w.server.url("/api/identity-providers"),
        None,
        200,
    )
    .await;
    let text = list.to_string();
    assert!(!text.contains(CLIENT_SECRET));
    assert_eq!(list[0]["has_client_secret"], true);
    assert_eq!(
        list[0]["redirect_uri"],
        format!("{PUBLIC_URL}/api/auth/oidc/mock/callback")
    );
    let pool = db(&w).await;
    let enc: Vec<u8> = sqlx::query_scalar("SELECT client_secret_enc FROM identity_providers")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        !enc.windows(CLIENT_SECRET.len())
            .any(|x| x == CLIENT_SECRET.as_bytes())
    );
    let audit: Vec<String> =
        sqlx::query_scalar("SELECT COALESCE(details::text, '') FROM audit_events")
            .fetch_all(&pool)
            .await
            .unwrap();
    let log = w.server.log();
    let tokens = w.idp.issued_tokens();
    assert!(!tokens.is_empty());
    for haystack in std::iter::once(log.as_str()).chain(audit.iter().map(String::as_str)) {
        assert!(!haystack.contains(CLIENT_SECRET), "client secret leaked");
        assert!(
            !haystack.contains("mock-access-token"),
            "access token leaked"
        );
        for t in &tokens {
            assert!(!haystack.contains(t.as_str()), "ID token leaked");
        }
        assert!(!haystack.contains("alice-sub"), "raw subject leaked");
        assert!(!haystack.contains("code_verifier"));
    }
    // A user who is not an administrator cannot see providers.
    request(&w.admin, "POST", &w.server.url("/api/users"),
        Some(json!({ "email": "dave@acme.test", "name": "Dave", "password": "davepassword1", "role": "editor" })), 200).await;
    let dave = common::login(&w.server, "dave@acme.test", "davepassword1").await;
    request(
        &dave,
        "GET",
        &w.server.url("/api/identity-providers"),
        None,
        403,
    )
    .await;
    request(
        &dave,
        "POST",
        &w.server.url("/api/identity-providers"),
        Some(json!({})),
        403,
    )
    .await;
}

#[tokio::test]
async fn admin_api_validation() {
    let Some(w) = world("cg_oidc_admin", "").await else {
        return;
    };
    let url = w.server.url("/api/identity-providers");
    let base = json!({ "slug": "x", "display_name": "X", "issuer": "https://idm.example.com", "client_id": "c" });
    let with = |patch: Value| {
        let mut b = base.clone();
        for (k, v) in patch.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    for (name, body) in [
        ("HS256", with(json!({ "signing_algs": ["HS256"] }))),
        ("none", with(json!({ "signing_algs": ["none"] }))),
        ("no algs", with(json!({ "signing_algs": [] }))),
        ("bad slug", with(json!({ "slug": "Bad Slug" }))),
        (
            "metadata issuer",
            with(json!({ "issuer": "https://169.254.169.254/" })),
        ),
        (
            "issuer with query",
            with(json!({ "issuer": "https://idm.example.com/?a=b" })),
        ),
        (
            "ftp issuer",
            with(json!({ "issuer": "ftp://idm.example.com" })),
        ),
        ("bad scope", with(json!({ "scopes": ["openid", "a\"b"] }))),
        (
            "env + secret",
            with(json!({ "secret_source": "env", "client_secret": "s" })),
        ),
        ("enable without secret", with(json!({ "enabled": true }))),
    ] {
        request(&w.admin, "POST", &url, Some(body), 422).await;
        let _ = name;
    }
    request(
        &w.admin,
        "POST",
        &url,
        Some(with(json!({ "unknown": 1 }))),
        422,
    )
    .await;
    // Duplicate issuer or slug.
    request(
        &w.admin,
        "POST",
        &url,
        Some(with(json!({ "issuer": w.idp.issuer() }))),
        409,
    )
    .await;
    request(
        &w.admin,
        "POST",
        &url,
        Some(with(json!({ "slug": "mock" }))),
        409,
    )
    .await;
    // Slug is immutable; issuer cannot change while identities are linked.
    let p = format!("{url}/{}", w.provider_id);
    request(
        &w.admin,
        "PATCH",
        &p,
        Some(json!({ "slug": "renamed" })),
        422,
    )
    .await;
    link_admin(&w).await;
    request(
        &w.admin,
        "PATCH",
        &p,
        Some(json!({ "issuer": "https://other.example.com" })),
        409,
    )
    .await;
    // Env-supplied secret: missing on this server, so it cannot be enabled.
    request(
        &w.admin,
        "POST",
        &url,
        Some(with(
            json!({ "slug": "envp", "issuer": "https://env.example.com", "secret_source": "env" }),
        )),
        201,
    )
    .await;
    let list = request(&w.admin, "GET", &url, None, 200).await;
    let envp = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["slug"] == "envp")
        .unwrap()
        .clone();
    assert_eq!(envp["secret_env_var"], "CHECKGATE_OIDC_ENVP_CLIENT_SECRET");
    assert_eq!(envp["has_client_secret"], false);
    request(
        &w.admin,
        "PATCH",
        &format!("{url}/{}", envp["id"]),
        Some(json!({ "enabled": true })),
        422,
    )
    .await;
}

#[tokio::test]
async fn kanidm_shaped_provider() {
    // Per-client issuer path, ES256 only, PKCE always enforced by the
    // provider, no RFC 9207, client_secret_basic.
    let Some(w) = world("cg_oidc_kanidm", "/oauth2/openid/checkgate").await else {
        return;
    };
    request(
        &w.admin,
        "PATCH",
        &w.server
            .url(&format!("/api/identity-providers/{}", w.provider_id)),
        Some(json!({ "signing_algs": ["ES256"] })),
        200,
    )
    .await;
    assert!(w.idp.issuer().ends_with("/oauth2/openid/checkgate"));
    link_admin(&w).await;
    let b = browser();
    assert_eq!(sign_in(&b, &w.server.base, "mock").await.location, "/flags");
    // An RS256 token is refused for an ES256-only provider.
    w.idp.add_key("rsa", Key::rsa());
    w.idp.set(|k| {
        k.published = vec!["k1".into(), "rsa".into()];
        k.signing = Signing::Kid("rsa".into());
    });
    assert_eq!(
        sign_in(&browser(), &w.server.base, "mock")
            .await
            .error()
            .as_deref(),
        Some("invalid_response")
    );
    // The issuer may be pasted as the discovery URL.
    let created = request(
        &w.admin,
        "POST",
        &w.server.url("/api/identity-providers"),
        Some(json!({
            "slug": "kanidm2", "display_name": "K2", "client_id": "c2",
            "issuer": "https://idm.example.com/oauth2/openid/c2/.well-known/openid-configuration",
        })),
        201,
    )
    .await;
    assert_eq!(
        created["issuer"],
        "https://idm.example.com/oauth2/openid/c2"
    );
}

#[tokio::test]
async fn no_provider_means_no_outbound_requests() {
    let Some(env) = test_env() else { return };
    let db_url = env.fresh_database("cg_oidc_none").await;
    // No SSO settings at all.
    let server = Server::spawn(&db_url, &env.redis_url, &[]).await;
    complete_setup(&server).await;
    let idp = MockIdp::start("").await;
    let list: Value = reqwest::get(server.url("/api/auth/providers"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list, json!([]));
    let r = browser()
        .get(server.url("/api/auth/oidc/anything/start"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=unavailable");
    let r = browser()
        .get(server.url("/api/auth/oidc/anything/callback?code=x&state=y"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=expired");
    assert_eq!(idp.hits().total(), 0);
    assert!(server.log().contains("Single sign-on settings"));
}

#[tokio::test]
async fn invalid_settings_stop_the_server() {
    let Some(env) = test_env() else { return };
    let db_url = env.fresh_database("cg_oidc_config").await;
    for (vars, needle) in [
        (vec![("CHECKGATE_SECRET_KEY", Some("c2hvcnQ="))], "32 bytes"),
        (
            vec![
                ("CHECKGATE_SECRET_KEY", Some(SECRET_KEY)),
                ("SESSION_SECRET", Some(SECRET_KEY)),
            ],
            "must differ",
        ),
        (
            vec![("CHECKGATE_PUBLIC_URL", Some("http://flags.example.com"))],
            "https://",
        ),
        (
            vec![("OIDC_EXTRA_CA_FILE", Some("/nonexistent/ca.pem"))],
            "OIDC_EXTRA_CA_FILE",
        ),
        (
            vec![("OIDC_CLOCK_SKEW_SECS", Some("500"))],
            "OIDC_CLOCK_SKEW_SECS",
        ),
        (
            vec![("SSO_SESSION_MAX_AGE_MINUTES", Some("1"))],
            "SSO_SESSION_MAX_AGE_MINUTES",
        ),
    ] {
        let log = common::expect_startup_failure(&db_url, &env.redis_url, &vars).await;
        assert!(log.contains(needle), "{vars:?}: {log}");
    }
}

/// Upgrade from v0.2.1, use SSO, roll back with the shipped script, run
/// v0.2.1, re-upgrade: nothing the rollback window could do revives a
/// disabled account or an ended SSO session, and the stored client secret
/// still works (its key is not `SESSION_SECRET`, which the rollback rotates).
#[tokio::test]
async fn rollback_and_reupgrade_keep_sso_decisions() {
    let Some(env) = test_env() else { return };
    let Ok(old_bin) = std::env::var("CHECKGATE_BASELINE_SERVER_BIN") else {
        assert!(
            std::env::var("CHECKGATE_REQUIRE_BASELINE").is_err(),
            "CHECKGATE_REQUIRE_BASELINE is set but CHECKGATE_BASELINE_SERVER_BIN is not"
        );
        eprintln!("SKIP: set CHECKGATE_BASELINE_SERVER_BIN to the v0.2.1 server binary");
        return;
    };
    const ROTATED: &str = "rotated-secret-abcdefghijklmnopqrstuvwxyz-0123456789";
    let url = env.fresh_database("cg_oidc_rollback").await;
    let pool = sqlx::PgPool::connect(&url).await.unwrap();

    // 1. v0.2.1 with Carol.
    let old = Server::spawn(
        &url,
        &env.redis_url,
        &[(common::SERVER_BIN, Some(old_bin.as_str()))],
    )
    .await;
    let (admin, _, _) = complete_setup(&old).await;
    request(&admin, "POST", &old.url("/api/users"),
        Some(json!({ "email": "carol@acme.test", "name": "Carol", "password": "carolpassword1", "role": "editor" })), 200).await;
    drop(old);

    // 2. 0.3.0: a provider, Carol links and signs in by SSO, then is disabled.
    let server = Server::spawn(&url, &env.redis_url, &sso_env()).await;
    let admin = common::login(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let idp = MockIdp::start("").await;
    request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(json!({
            "slug": "mock", "display_name": "Mock", "issuer": idp.issuer(), "client_id": CLIENT_ID,
            "client_secret": CLIENT_SECRET, "enabled": true, "signing_algs": ["ES256"],
        })),
        201,
    )
    .await;
    let carol = browser();
    request(
        &carol,
        "POST",
        &server.url("/api/auth/login"),
        Some(json!({ "email": "carol@acme.test", "password": "carolpassword1" })),
        200,
    )
    .await;
    idp.set(|k| k.sub = "carol-sub".into());
    let r = start_link(&carol, &server, json!({ "provider": "mock" }), 200).await;
    finish(&carol, &server.base, r["authorize_url"].as_str().unwrap()).await;
    let sso = browser();
    assert_eq!(sign_in(&sso, &server.base, "mock").await.location, "/flags");
    let users = request(&admin, "GET", &server.url("/api/users"), None, 200).await;
    let carol_id = users
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["email"] == "carol@acme.test")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/users/{carol_id}/disable")),
        None,
        200,
    )
    .await;
    assert_eq!(me_status(&sso, &server).await, 401);
    drop(server);

    // 3. Roll back (with SESSION_SECRET rotated, as the script demands).
    let mut conn = pool.acquire().await.unwrap();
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
    let old = Server::spawn(
        &url,
        &env.redis_url,
        &[
            (common::SERVER_BIN, Some(old_bin.as_str())),
            ("SESSION_SECRET", Some(ROTATED)),
        ],
    )
    .await;
    let r = reqwest::Client::new()
        .post(old.url("/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": "carol@acme.test", "password": "carolpassword1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "a disabled account stays out under 0.2.1");
    common::login(&old, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    drop(old);

    // 4. Re-upgrade with the rotated session secret and the same secret key.
    let mut env_again = sso_env();
    env_again.push(("SESSION_SECRET", Some(ROTATED)));
    let server = Server::spawn(&url, &env.redis_url, &env_again).await;
    // The SSO session ended before the rollback stays ended.
    let revived: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM user_sessions WHERE auth_method = 'oidc' AND revoked_at IS NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(revived, 0);
    // Carol is still disabled: SSO refuses her (the link survived).
    assert_eq!(
        sign_in(&browser(), &server.base, "mock")
            .await
            .error()
            .as_deref(),
        Some("account_disabled")
    );
    let admin = common::login(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/users/{carol_id}/enable")),
        None,
        200,
    )
    .await;
    // The client secret decrypts (separate key), so SSO works again.
    let again = browser();
    assert_eq!(
        sign_in(&again, &server.base, "mock").await.location,
        "/flags"
    );
    assert_eq!(me_status(&again, &server).await, 200);
}

/// Review M-1: a client secret entered for one issuer and client is never
/// sent anywhere else, whoever edits the provider.
#[tokio::test]
async fn secrets_follow_the_issuer_and_client() {
    let Some(w) = world("cg_oidc_secret_target", "").await else {
        return;
    };
    let evil = MockIdp::start("").await;
    let url = w
        .server
        .url(&format!("/api/identity-providers/{}", w.provider_id));
    // While enabled: refused, the secret must be entered again.
    let r = w
        .admin
        .patch(&url)
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "issuer": evil.issuer() }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 422);
    assert!(
        r.text()
            .await
            .unwrap()
            .contains("Enter the client secret again")
    );
    // Disabled first, then moved: the stored secret is gone.
    request(
        &w.admin,
        "PATCH",
        &url,
        Some(json!({ "enabled": false })),
        200,
    )
    .await;
    let p = request(
        &w.admin,
        "PATCH",
        &url,
        Some(json!({ "issuer": evil.issuer() })),
        200,
    )
    .await;
    assert_eq!(p["has_client_secret"], false);
    request(
        &w.admin,
        "PATCH",
        &url,
        Some(json!({ "enabled": true })),
        422,
    )
    .await;
    // Same for the client id.
    request(
        &w.admin,
        "PATCH",
        &url,
        Some(json!({ "issuer": w.idp.issuer(), "client_secret": CLIENT_SECRET })),
        200,
    )
    .await;
    let p = request(
        &w.admin,
        "PATCH",
        &url,
        Some(json!({ "client_id": "other" })),
        200,
    )
    .await;
    assert_eq!(p["has_client_secret"], false);
    assert_eq!(
        evil.hits().token.load(Ordering::SeqCst),
        0,
        "the secret never reached the other host"
    );
    // A sealed value copied into another row does not open there.
    let pool = db(&w).await;
    request(
        &w.admin,
        "PATCH",
        &url,
        Some(json!({ "client_id": CLIENT_ID, "client_secret": CLIENT_SECRET, "enabled": true })),
        200,
    )
    .await;
    let other = request(
        &w.admin,
        "POST",
        &w.server.url("/api/identity-providers"),
        Some(json!({
            "slug": "copy", "display_name": "Copy", "issuer": evil.issuer(), "client_id": CLIENT_ID,
        })),
        201,
    )
    .await;
    sqlx::query("UPDATE identity_providers SET client_secret_enc = (SELECT client_secret_enc FROM identity_providers WHERE id = $1) WHERE id = $2")
        .bind(w.provider_id).bind(other["id"].as_i64().unwrap()).execute(&pool).await.unwrap();
    let r = w
        .admin
        .patch(
            w.server
                .url(&format!("/api/identity-providers/{}", other["id"])),
        )
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 422);
    assert!(r.text().await.unwrap().contains("cannot be decrypted"));
}

/// Review M-1, environment secrets: the operator pins the issuer.
#[tokio::test]
async fn environment_secrets_are_pinned_to_an_issuer() {
    let Some(env) = test_env() else { return };
    let idp = MockIdp::start("").await;
    let evil = MockIdp::start("").await;
    let issuer = idp.issuer();
    let db_url = env.fresh_database("cg_oidc_env_pin").await;
    let mut vars = sso_env();
    vars.push(("CHECKGATE_OIDC_ENVP_CLIENT_SECRET", Some(CLIENT_SECRET)));
    let server = Server::spawn(&db_url, &env.redis_url, &vars).await;
    let (admin, _, _) = complete_setup(&server).await;
    let p = request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(json!({
            "slug": "envp", "display_name": "Env", "issuer": issuer, "client_id": CLIENT_ID,
            "secret_source": "env", "signing_algs": ["ES256"],
        })),
        201,
    )
    .await;
    assert_eq!(p["has_client_secret"], false, "no issuer pin: unusable");
    assert_eq!(p["secret_env_issuer_var"], "CHECKGATE_OIDC_ENVP_ISSUER");
    drop(server);
    vars.push((
        "CHECKGATE_OIDC_ENVP_ISSUER",
        Some(Box::leak(issuer.clone().into_boxed_str())),
    ));
    let server = Server::spawn(&db_url, &env.redis_url, &vars).await;
    let admin = common::login(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let url = server.url(&format!("/api/identity-providers/{}", p["id"]));
    let p = request(&admin, "PATCH", &url, Some(json!({ "enabled": true })), 200).await;
    assert_eq!(p["has_client_secret"], true);
    // An administrator moves it elsewhere: the secret no longer applies.
    request(
        &admin,
        "PATCH",
        &url,
        Some(json!({ "enabled": false })),
        200,
    )
    .await;
    let p = request(
        &admin,
        "PATCH",
        &url,
        Some(json!({ "issuer": evil.issuer() })),
        200,
    )
    .await;
    assert_eq!(p["has_client_secret"], false);
    request(&admin, "PATCH", &url, Some(json!({ "enabled": true })), 422).await;
    // Delete and recreate with the same short name: still pinned.
    request(&admin, "DELETE", &url, None, 204).await;
    let p = request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(json!({
            "slug": "envp", "display_name": "Env", "issuer": evil.issuer(), "client_id": CLIENT_ID,
            "secret_source": "env",
        })),
        201,
    )
    .await;
    assert_eq!(p["has_client_secret"], false);
    assert_eq!(evil.hits().token.load(Ordering::SeqCst), 0);
}

/// Mix-up: a transaction started for one provider never completes at
/// another, and a provider changed mid-flight is refused.
#[tokio::test]
async fn mix_up_between_two_providers() {
    let Some(w) = world("cg_oidc_mixup", "").await else {
        return;
    };
    link_admin(&w).await;
    let other = MockIdp::start("").await;
    request(&w.admin, "POST", &w.server.url("/api/identity-providers"), Some(json!({
        "slug": "other", "display_name": "Other", "issuer": other.issuer(), "client_id": CLIENT_ID,
        "client_secret": CLIENT_SECRET, "enabled": true, "signing_algs": ["ES256"],
    })), 201).await;
    // Started at "mock"; the code is delivered to "other"'s callback.
    let b = browser();
    let r = b
        .get(w.server.url("/api/auth/oidc/mock/start"))
        .send()
        .await
        .unwrap();
    let authorize = r.headers()["location"].to_str().unwrap().to_string();
    let idp = b.get(&authorize).send().await.unwrap();
    let cb = idp.headers()["location"]
        .to_str()
        .unwrap()
        .replacen(PUBLIC_URL, &w.server.base, 1);
    let swapped = cb.replace("/oidc/mock/", "/oidc/other/");
    let r = b.get(&swapped).send().await.unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=expired");
    assert_eq!(other.hits().token.load(Ordering::SeqCst), 0);
    // The provider's issuer changes between start and callback.
    let b = browser();
    let r = b
        .get(w.server.url("/api/auth/oidc/other/start"))
        .send()
        .await
        .unwrap();
    let authorize = r.headers()["location"].to_str().unwrap().to_string();
    let idp = b.get(&authorize).send().await.unwrap();
    let cb = idp.headers()["location"]
        .to_str()
        .unwrap()
        .replacen(PUBLIC_URL, &w.server.base, 1);
    let list = request(
        &w.admin,
        "GET",
        &w.server.url("/api/identity-providers"),
        None,
        200,
    )
    .await;
    let other_id = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["slug"] == "other")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let third = MockIdp::start("").await;
    request(
        &w.admin,
        "PATCH",
        &w.server.url(&format!("/api/identity-providers/{other_id}")),
        Some(json!({ "issuer": third.issuer(), "client_secret": CLIENT_SECRET })),
        200,
    )
    .await;
    let r = b.get(&cb).send().await.unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=unavailable");
    assert_eq!(other.hits().token.load(Ordering::SeqCst), 0);
    assert_eq!(third.hits().token.load(Ordering::SeqCst), 0);
    // A callback path that is not a valid short name is refused quietly.
    let r = b
        .get(
            w.server
                .url("/api/auth/oidc/bad%0Aslug/callback?state=x&code=y"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["location"], "/login?sso_error=expired");
    assert!(!w.server.log().contains("bad\nslug"));
}

/// Review L-3, L-4: linking proves a fresh authentication at the provider,
/// and a recent SSO sign-in is not "recent authentication".
#[tokio::test]
async fn linking_requires_fresh_authentication() {
    let Some(w) = world("cg_oidc_link_fresh", "").await else {
        return;
    };
    let b = password_browser(&w.server).await;
    let r = start_link(&b, &w.server, json!({ "provider": "mock" }), 200).await;
    let url = r["authorize_url"].as_str().unwrap().to_string();
    assert!(
        url.contains("prompt=login") && url.contains("max_age=0"),
        "{url}"
    );
    // The provider reuses an old authentication instead.
    let old = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
        - 3600;
    w.idp.set(|k| {
        k.claims.insert("auth_time".into(), json!(old));
    });
    let landing = finish(&b, &w.server.base, &url).await;
    // M2: a plain reason ("sign in at the provider again"), not a generic one.
    assert_eq!(landing.location, "/account?sso_error=not_fresh");
    w.idp.reset();
    link_admin(&w).await;
    // A fresh SSO session cannot link another provider without the password.
    let other = MockIdp::start("").await;
    request(&w.admin, "POST", &w.server.url("/api/identity-providers"), Some(json!({
        "slug": "other", "display_name": "Other", "issuer": other.issuer(), "client_id": CLIENT_ID,
        "client_secret": CLIENT_SECRET, "enabled": true, "signing_algs": ["ES256"],
    })), 201).await;
    let sso = browser();
    assert_eq!(
        sign_in(&sso, &w.server.base, "mock").await.location,
        "/flags"
    );
    start_link(&sso, &w.server, json!({ "provider": "other" }), 401).await;
    start_link(
        &sso,
        &w.server,
        json!({ "provider": "other", "password": ADMIN_PASSWORD }),
        200,
    )
    .await;
}
