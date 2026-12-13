#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! OpenID Connect against a real Kanidm (v0.3.0 M2).
//!
//! Kanidm 1.12.3 from `test/idp/kanidm/compose.yml` (pinned by digest),
//! provisioned by `test/idp/kanidm/start.sh`: TLS only with a private CA,
//! the client-specific issuer, ES256, PKCE required, the consent prompt on,
//! strict redirect URLs, and persons with a password and a TOTP authenticator
//! (Kanidm's default policy requires multi-factor authentication; nothing is
//! relaxed for the tests). The browser is driven over HTTP through Kanidm's
//! own pages: user name, TOTP, password, consent.
//!
//! Covers: private CA (and failing closed without it), client-specific
//! discovery, real ES256 validation, PKCE enforced by Kanidm, explicit
//! linking then sign-in, fresh authentication for linking (`prompt=login`,
//! `max_age=0`, `auth_time`), group and custom claims in the preview, key
//! rotation and revocation, a person removed from the client's group, the
//! provider disabled in Checkgate, an outage and recovery (SDK traffic
//! unaffected), and enforcement with Kanidm as the verified provider.
//!
//! Needs `CHECKGATE_TEST_DATABASE_URL`, `CHECKGATE_TEST_REDIS_URL` and the
//! `CHECKGATE_TEST_KANIDM_*` variables printed by `start.sh`; skips without
//! them unless `CHECKGATE_REQUIRE_KANIDM` is set. Uses `docker` for the
//! Kanidm CLI and the outage.

mod common;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::{ADMIN_EMAIL, ADMIN_PASSWORD, Server, complete_setup, request, test_env};
use serde_json::{Value, json};

const PUBLIC_URL: &str = "https://checkgate.test";
const SECRET_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const COMPOSE: &str = "../test/idp/kanidm/compose.yml";

struct Kanidm {
    base: String,
    ca_file: String,
    ca: reqwest::Certificate,
    secret: String,
    dir: String,
    admin_password: String,
    users: HashMap<&'static str, (String, Vec<u8>)>,
}

fn kanidm() -> Option<Kanidm> {
    let var = |n: &str| std::env::var(format!("CHECKGATE_TEST_KANIDM_{n}")).ok();
    let Some(base) = var("URL") else {
        assert!(
            std::env::var("CHECKGATE_REQUIRE_KANIDM").is_err(),
            "CHECKGATE_REQUIRE_KANIDM is set but the Kanidm variables are not"
        );
        eprintln!("SKIP: run test/idp/kanidm/start.sh and export what it prints");
        return None;
    };
    use base64::Engine as _;
    let b64 = |s: String| base64::engine::general_purpose::STANDARD.decode(s).unwrap();
    let ca_file = var("CA").unwrap();
    let mut users = HashMap::new();
    users.insert(
        "alice",
        (
            var("ALICE_PASSWORD").unwrap(),
            b64(var("ALICE_TOTP").unwrap()),
        ),
    );
    users.insert(
        "bob",
        (var("BOB_PASSWORD").unwrap(), b64(var("BOB_TOTP").unwrap())),
    );
    Some(Kanidm {
        ca: reqwest::Certificate::from_pem(&std::fs::read(&ca_file).unwrap()).unwrap(),
        ca_file,
        base,
        secret: var("SECRET").unwrap(),
        dir: var("DIR").unwrap(),
        admin_password: var("ADMIN_PASSWORD").unwrap(),
        users,
    })
}

/// TOTP (RFC 6238, SHA-256, 6 digits, 30 s), never the same code twice for
/// one person: Kanidm refuses a code that was already used, so a second
/// sign-in within the same window waits for the next one.
fn next_totp(user: &str, key: &[u8]) -> (String, Option<Duration>) {
    static LAST: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut guard = LAST.lock().unwrap();
    let last = guard.get_or_insert_with(HashMap::new);
    let mut counter = now / 30;
    let mut wait = None;
    if last.get(user).is_some_and(|c| *c >= counter) {
        counter = last[user] + 1;
        wait = Some(Duration::from_secs(counter * 30 - now + 1));
    }
    last.insert(user.to_string(), counter);
    let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    let tag = ring::hmac::sign(&k, &counter.to_be_bytes());
    let h = tag.as_ref();
    let o = usize::from(h[h.len() - 1] & 0x0f);
    let bin = u32::from_be_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]) & 0x7fff_ffff;
    (format!("{:06}", bin % 1_000_000), wait)
}

impl Kanidm {
    fn issuer(&self) -> String {
        format!("{}/oauth2/openid/checkgate", self.base)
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

    /// The Kanidm administration CLI (compose `tools` service), signed in
    /// as idm_admin first.
    fn cli(&self, args: &[&str]) -> String {
        let run = |extra: &[&str], args: &[&str]| {
            let out = std::process::Command::new("docker")
                .args(["compose", "-f", COMPOSE, "run", "--rm", "-T"])
                .args(extra)
                .args(["tools", "kanidm"])
                .args(args)
                .env("KANIDM_CERTS", format!("{}/certs", self.dir))
                .env("KANIDM_HOME", format!("{}/home", self.dir))
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "kanidm {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        let pw = format!("KANIDM_PASSWORD={}", self.admin_password);
        run(&["-e", &pw], &["login", "-D", "idm_admin"]);
        run(&[], args)
    }

    /// The signing key ids Kanidm publishes for the client.
    async fn kids(&self) -> Vec<String> {
        let jwks: Value = self
            .browser()
            .get(format!(
                "{}/oauth2/openid/checkgate/public_key.jwk",
                self.base
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        jwks["keys"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|k| k["kid"].as_str().map(str::to_string))
            .collect()
    }
}

fn location(r: &reqwest::Response) -> String {
    r.headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

/// The first form of a Kanidm page: its action and fields.
fn form(html: &str) -> Option<(String, Vec<(String, String)>)> {
    let start = html.find("<form")?;
    let end = html[start..].find("</form>")? + start;
    let f = &html[start..end];
    let attr = |tag: &str, name: &str| -> Option<String> {
        let key = format!("{name}=\"");
        let at = tag.find(&key)? + key.len();
        Some(tag[at..at + tag[at..].find('"')?].replace("&amp;", "&"))
    };
    let action = attr(&f[..f.find('>')?], "action")?;
    let mut fields = Vec::new();
    for part in f.split("<input").skip(1) {
        let tag = &part[..part.find('>').unwrap_or(part.len())];
        if let Some(name) = attr(tag, "name") {
            fields.push((name, attr(tag, "value").unwrap_or_default()));
        }
    }
    for part in f.split("<button").skip(1) {
        let tag = &part[..part.find('>').unwrap_or(part.len())];
        if let (Some(name), Some(value)) = (attr(tag, "name"), attr(tag, "value")) {
            fields.push((name, value));
        }
    }
    Some((action, fields))
}

/// Follows `url` through Kanidm's pages as `user` (user name, TOTP,
/// password, consent, as Kanidm asks) and returns where Kanidm finally
/// redirects the browser, rewritten from the public URL to `server`.
async fn kanidm_flow(
    k: &Kanidm,
    b: &reqwest::Client,
    url: &str,
    user: &str,
    server: &Server,
) -> String {
    kanidm_flow_or_error(k, b, url, user, server)
        .await
        .unwrap_or_else(|page| panic!("{page}"))
}

/// Like [`kanidm_flow`], but a Kanidm page without a form (an error page)
/// is returned as `Err`.
async fn kanidm_flow_or_error(
    k: &Kanidm,
    b: &reqwest::Client,
    url: &str,
    user: &str,
    server: &Server,
) -> Result<String, String> {
    let (password, key) = &k.users[user];
    let mut resp = b.get(url).send().await.unwrap();
    for _ in 0..20 {
        if resp.status().is_redirection() {
            let to = location(&resp);
            if to.starts_with(PUBLIC_URL) {
                return Ok(to.replacen(PUBLIC_URL, &server.base, 1));
            }
            let to = if to.starts_with('/') {
                format!("{}{to}", k.base)
            } else {
                to
            };
            resp = b.get(&to).send().await.unwrap();
            continue;
        }
        let status = resp.status();
        let html = resp.text().await.unwrap();
        let Some((action, mut fields)) = form(&html) else {
            return Err(format!(
                "Kanidm page without a form ({status}): {}",
                &html[html.len().saturating_sub(1500)..]
            ));
        };
        let set = |fields: &mut Vec<(String, String)>, name: &str, value: &str| {
            fields.retain(|(n, _)| n != name);
            fields.push((name.to_string(), value.to_string()));
        };
        if action.ends_with("/login/begin") {
            set(&mut fields, "username", user);
        } else if action.ends_with("/login/totp") {
            let (code, wait) = next_totp(user, key);
            if let Some(w) = wait {
                tokio::time::sleep(w).await;
            }
            fields = vec![("totp".into(), code)];
        } else if action.ends_with("/login/pw") {
            fields = vec![("password".into(), password.clone())];
        } else if !action.contains("/oauth2/consent") {
            panic!("unexpected Kanidm form {action}");
        }
        let target = if action.starts_with('/') {
            format!("{}{action}", k.base)
        } else {
            action
        };
        resp = b.post(&target).form(&fields).send().await.unwrap();
    }
    Err("Kanidm flow did not finish".to_string())
}

async fn callback(b: &reqwest::Client, url: &str) -> String {
    let r = b.get(url).send().await.unwrap();
    assert_eq!(r.status(), 303, "callback");
    location(&r)
}

async fn sso_sign_in(k: &Kanidm, server: &Server, user: &str) -> (reqwest::Client, String) {
    let b = k.browser();
    let r = b
        .get(server.url("/api/auth/oidc/kanidm/start?return_to=/flags"))
        .send()
        .await
        .unwrap();
    let to = location(&r);
    if to.starts_with('/') {
        return (b, to);
    }
    let cb = kanidm_flow(k, &b, &to, user, server).await;
    let landing = callback(&b, &cb).await;
    (b, landing)
}

#[tokio::test]
async fn kanidm_end_to_end() {
    let Some(env) = test_env() else { return };
    let Some(k) = kanidm() else { return };
    let db_url = env.fresh_database("cg_oidc_kanidm").await;
    let vars = [
        ("CHECKGATE_PUBLIC_URL", Some(PUBLIC_URL)),
        ("CHECKGATE_SECRET_KEY", Some(SECRET_KEY)),
        ("OIDC_EXTRA_CA_FILE", Some(k.ca_file.as_str())),
        // M5-3: the single administrator gives itself emergency access
        // before requiring single sign-on: the operator's bootstrap path.
        ("CHECKGATE_ADMIN_BOOTSTRAP", Some("allow")),
    ];
    let server = Server::spawn(&db_url, &env.redis_url, &vars).await;
    let (_, sdk_key, env_id) = complete_setup(&server).await;
    let admin = k.browser();
    request(
        &admin,
        "POST",
        &server.url("/api/auth/login"),
        Some(json!({ "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD })),
        200,
    )
    .await;

    // The Kanidm preset: the issuer is specific to the client.
    let (s, body) = {
        let r = admin
            .post(server.url("/api/identity-providers"))
            .header("X-Checkgate-Request", "1")
            .json(
                &json!({ "slug": "kanidm", "display_name": "Kanidm", "preset": "kanidm",
                "issuer": format!("{}/oauth2/openid/other-client", k.base),
                "client_id": "checkgate", "client_secret": k.secret }),
            )
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    assert_eq!(s, 422, "{body}");
    let provider = request(
        &admin,
        "POST",
        &server.url("/api/identity-providers"),
        Some(
            json!({ "slug": "kanidm", "display_name": "Kanidm", "preset": "kanidm",
            "issuer": k.issuer(), "client_id": "checkgate", "client_secret": k.secret,
            "roles_claim": "checkgate_roles", "enabled": true }),
        ),
        201,
    )
    .await;
    let id = provider["id"].as_i64().unwrap();
    assert_eq!(provider["signing_algs"], json!(["ES256"]));
    assert_eq!(provider["compatibility"], "verified");

    // Connection test over the private CA: discovery and an ES256 key.
    let t = request(
        &admin,
        "POST",
        &server.url(&format!("/api/identity-providers/{id}/test")),
        None,
        200,
    )
    .await;
    assert_eq!(t["ok"], true, "{t}");
    assert!(t.to_string().contains("ES256"), "{t}");

    // PKCE is enforced by Kanidm itself: an authorization without it gets
    // no code.
    let probe = k.browser();
    let r = probe
        .get(format!(
            "{}/ui/oauth2?response_type=code&client_id=checkgate&scope=openid&state=s&nonce=n&redirect_uri={}",
            k.base,
            "https%3A%2F%2Fcheckgate.test%2Fapi%2Fauth%2Foidc%2Fkanidm%2Fcallback"
        ))
        .send()
        .await
        .unwrap();
    let st = r.status();
    let loc = location(&r);
    let text = r.text().await.unwrap_or_default();
    assert!(
        !loc.contains("code=")
            && (st.is_client_error() || loc.contains("error=") || text.contains("rror")),
        "Kanidm must refuse an authorization without PKCE: {st} {loc}"
    );

    // Alice is not linked yet.
    let (_, landing) = sso_sign_in(&k, &server, "alice").await;
    assert_eq!(landing, "/login?sso_error=not_linked");

    // Test sign-in: claim preview (groups, the custom claim) and verified.
    let r = request(
        &admin,
        "POST",
        &server.url(&format!("/api/identity-providers/{id}/test-sign-in")),
        None,
        200,
    )
    .await;
    let url = r["authorize_url"].as_str().unwrap();
    assert!(url.contains("prompt=login") && url.contains("max_age=0"));
    let cb = kanidm_flow(&k, &admin, url, "alice", &server).await;
    assert_eq!(callback(&admin, &cb).await, "/settings/sso?sso_test=kanidm");
    let preview = request(
        &admin,
        "GET",
        &server.url("/api/identity-providers/test-result"),
        None,
        200,
    )
    .await;
    assert_eq!(preview["verified"], true, "{preview}");
    assert_eq!(preview["groups"]["state"], "present", "{preview}");
    assert!(
        preview["groups"]["sample"].to_string().contains("cg_users"),
        "{preview}"
    );
    assert_eq!(
        preview["roles"]["sample"],
        json!(["release-manager"]),
        "{preview}"
    );
    // Kanidm's sub is the person's UUID, the identity key.
    let key = preview["identity_key"].as_str().unwrap();
    assert_eq!(key.len(), 36, "{key}");

    // Explicit linking, with a fresh authentication at Kanidm (Kanidm asks
    // for TOTP and password again and sends auth_time).
    let link = request(
        &admin,
        "POST",
        &server.url("/api/account/identities/link"),
        Some(json!({ "provider": "kanidm" })),
        200,
    )
    .await;
    let cb = kanidm_flow(
        &k,
        &admin,
        link["authorize_url"].as_str().unwrap(),
        "alice",
        &server,
    )
    .await;
    assert_eq!(callback(&admin, &cb).await, "/account?sso_linked=kanidm");

    // Sign-in, verified with Kanidm's ES256 key.
    let (alice, landing) = sso_sign_in(&k, &server, "alice").await;
    assert_eq!(landing, "/flags");
    let who = request(&alice, "GET", &server.url("/api/auth/me"), None, 200).await;
    assert_eq!(who["email"], ADMIN_EMAIL);
    // Bob, also at Kanidm, is nobody here.
    let (_, landing) = sso_sign_in(&k, &server, "bob").await;
    assert_eq!(landing, "/login?sso_error=not_linked");

    // Key rotation, then revocation of the old key: the next sign-in uses
    // the new key (one rate-limited refresh for the unknown kid).
    let before = k.kids().await;
    k.cli(&[
        "system",
        "oauth2",
        "rotate-cryptographic-keys",
        "checkgate",
        "now",
    ]);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let after = k.kids().await;
    assert!(after.len() > before.len(), "{before:?} → {after:?}");
    for kid in &before {
        k.cli(&[
            "system",
            "oauth2",
            "revoke-cryptographic-key",
            "checkgate",
            kid,
        ]);
    }
    let (_, landing) = sso_sign_in(&k, &server, "alice").await;
    assert_eq!(landing, "/flags", "signed by the rotated key");

    // Outage: Kanidm stops answering after issuing a code. The callback
    // fails within the deadline; SDK traffic does not notice.
    let b = k.browser();
    let r = b
        .get(server.url("/api/auth/oidc/kanidm/start"))
        .send()
        .await
        .unwrap();
    let cb = kanidm_flow(&k, &b, &location(&r), "alice", &server).await;
    let paused = std::process::Command::new("docker")
        .args(["pause", "cg-kanidm"])
        .status()
        .unwrap();
    assert!(paused.success());
    let started = Instant::now();
    let landing = callback(&b, &cb).await;
    let elapsed = started.elapsed();
    let sdk = reqwest::Client::new()
        .get(server.url("/flags/snapshot"))
        .bearer_auth(&sdk_key)
        .send()
        .await
        .unwrap();
    let sdk_status = sdk.status().as_u16();
    let unpaused = std::process::Command::new("docker")
        .args(["unpause", "cg-kanidm"])
        .status()
        .unwrap();
    assert!(unpaused.success());
    assert_eq!(landing, "/login?sso_error=unavailable");
    assert!(elapsed < Duration::from_secs(11), "{elapsed:?}");
    assert_eq!(sdk_status, 200, "SDK snapshot during the outage ({env_id})");
    // Recovery.
    let (_, landing) = sso_sign_in(&k, &server, "alice").await;
    assert_eq!(landing, "/flags");

    // Enforcement with Kanidm as the verified provider.
    let admin_id = request(&admin, "GET", &server.url("/api/users"), None, 200).await[0]["id"]
        .as_i64()
        .unwrap();
    request(
        &admin,
        "PUT",
        &server.url(&format!("/api/users/{admin_id}/emergency-access")),
        Some(json!({ "enabled": true })),
        200,
    )
    .await;
    let r = request(
        &admin,
        "PUT",
        &server.url("/api/sso/policy"),
        Some(json!({ "mode": "required" })),
        200,
    )
    .await;
    assert_eq!(r["mode"], "required");
    assert_eq!(
        request(&alice, "GET", &server.url("/api/auth/me"), None, 200).await["email"],
        ADMIN_EMAIL
    );

    // Disabling the provider in Checkgate ends its sessions (after turning
    // enforcement off: the last verified provider cannot go while required).
    request(
        &admin,
        "PUT",
        &server.url("/api/sso/policy"),
        Some(json!({ "mode": "optional" })),
        200,
    )
    .await;
    request(
        &admin,
        "PATCH",
        &server.url(&format!("/api/identity-providers/{id}")),
        Some(json!({ "enabled": false })),
        200,
    )
    .await;
    assert_eq!(
        alice
            .get(server.url("/api/auth/me"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    request(
        &admin,
        "PATCH",
        &server.url(&format!("/api/identity-providers/{id}")),
        Some(json!({ "enabled": true })),
        200,
    )
    .await;

    // Removed from the client's group at Kanidm: Kanidm no longer grants
    // the scopes, and the sign-in fails (an open Checkgate session is not
    // ended by this: documented).
    k.cli(&["group", "remove-members", "cg_users", "alice"]);
    let b = k.browser();
    let r = b
        .get(server.url("/api/auth/oidc/kanidm/start"))
        .send()
        .await
        .unwrap();
    let to = kanidm_flow_or_error(&k, &b, &location(&r), "alice", &server).await;
    match to {
        Ok(cb) => {
            let landing = callback(&b, &cb).await;
            assert!(landing.starts_with("/login?sso_error="), "{landing}");
        }
        Err(page) => assert!(page.contains("rror") || page.contains("denied"), "{page}"),
    }
    k.cli(&["group", "add-members", "cg_users", "alice"]);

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
}
