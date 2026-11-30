#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Regression tests for the low-severity findings of the v0.1.31 security
//! review that were remediated before release, against real servers:
//!
//! - N1: webhook and integration URLs may not target link-local addresses
//!   (cloud metadata services) or the unspecified address;
//! - N2: flag reads with an SDK key (public by design) no longer carry the
//!   flag owner's email address;
//! - N3: revoking an SDK key closes the streams already open with it, on
//!   every instance;
//! - N4: concurrent failed logins cannot exceed the lockout limit.
//!
//! And of 0.2.1 hardening:
//!
//! - #89: removing a project member closes that user's open streams for the
//!   project on every instance (and only theirs); a lost signal is caught by
//!   the stream's periodic access recheck.
//! - #90: login lockout is keyed on client and email: one client's failures
//!   do not lock another client out, and a per-account ceiling still bounds
//!   the passwords checked per window.
//! - #91: `WEBHOOK_ALLOW_PRIVATE_TARGETS=false` refuses loopback, private,
//!   CGNAT and ULA destinations on write and at delivery.

mod common;

use common::cluster::Cluster;
use common::*;
use serde_json::{Value, json};
use std::time::Duration;

// ── N1 ───────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn webhooks_and_integrations_refuse_link_local_destinations() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_sec_n1").await;
    let server = Server::spawn(&db, &env.redis_url, &[]).await;
    let (admin, _, env_id) = complete_setup(&server).await;
    let hooks = server.url(&format!("/api/environments/{env_id}/webhooks"));
    let chats = server.url(&format!("/api/environments/{env_id}/integrations"));

    let blocked = [
        "http://169.254.169.254/latest/meta-data/",
        "https://169.254.169.254/computeMetadata/v1/",
        "http://169.254.170.2/v2/credentials",
        "https://[fe80::1]/hook",
        "https://[fd00:ec2::254]/latest",
        "https://[::ffff:169.254.169.254]/x",
        "https://0.0.0.0/hook",
    ];
    let mut accepted = Vec::new();
    for url in blocked {
        let r = admin
            .post(&hooks)
            .header("X-Checkgate-Request", "true")
            .json(&json!({ "name": "meta", "url": url }))
            .send()
            .await
            .unwrap();
        if r.status() != 422 {
            accepted.push(format!("webhook {url}: {}", r.status()));
        }
        if url.starts_with("https://") {
            let r = admin
                .post(&chats)
                .header("X-Checkgate-Request", "true")
                .json(&json!({ "kind": "slack", "name": "meta", "webhook_url": url }))
                .send()
                .await
                .unwrap();
            if r.status() != 422 {
                accepted.push(format!("integration {url}: {}", r.status()));
            }
        }
    }

    // Ordinary destinations, including the loopback and private addresses
    // that self-hosted operators use for internal receivers, still work.
    for url in [
        "https://hooks.example.com/h",
        "http://127.0.0.1:9/h",
        "http://10.0.0.5/h",
    ] {
        request(
            &admin,
            "POST",
            &hooks,
            Some(json!({ "name": "ok", "url": url })),
            200,
        )
        .await;
    }
    let hook = request(
        &admin,
        "POST",
        &hooks,
        Some(json!({ "name": "patched", "url": "https://hooks.example.com/p" })),
        200,
    )
    .await;
    let r = admin
        .patch(format!("{hooks}/{}", hook["id"].as_str().unwrap()))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "url": "http://169.254.169.254/" }))
        .send()
        .await
        .unwrap();
    if r.status() != 422 {
        accepted.push(format!("webhook patch: {}", r.status()));
    }
    eprintln!("N1 accepted link-local destinations: {accepted:#?}");
    assert!(accepted.is_empty(), "{accepted:#?}");
}

// ── #91 ──────────────────────────────────────────────────────────────────────

/// A local receiver that counts the connections it accepts.
async fn counting_receiver() -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&hits);
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut sock, _)) = listener.accept().await {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                .await;
        }
    });
    (port, hits)
}

#[tokio::test]
async fn private_targets_are_refused_when_the_setting_is_off() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_sec_91").await;
    let server = Server::spawn(
        &db,
        &env.redis_url,
        &[("WEBHOOK_ALLOW_PRIVATE_TARGETS", Some("false"))],
    )
    .await;
    let (admin, _, env_id) = complete_setup(&server).await;
    let hooks = server.url(&format!("/api/environments/{env_id}/webhooks"));
    let chats = server.url(&format!("/api/environments/{env_id}/integrations"));
    let post = |url: String, body: Value| {
        let admin = admin.clone();
        async move {
            admin
                .post(url)
                .header("X-Checkgate-Request", "true")
                .json(&body)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };

    let mut accepted = Vec::new();
    for url in [
        "http://127.0.0.1:9/h",
        "http://localhost:9/h",
        "http://[::1]/h",
        "http://10.0.0.5/h",
        "http://172.16.0.1/h",
        "http://192.168.1.10/h",
        "https://100.64.0.1/h",
        "https://[fd00::1]/h",
        "https://[::ffff:10.0.0.5]/h",
        "https://[::ffff:127.0.0.1]/h",
        "http://2130706433/h",
        // Link-local stays refused.
        "http://169.254.169.254/",
    ] {
        let status = post(hooks.clone(), json!({ "name": "x", "url": url })).await;
        if status != 422 {
            accepted.push(format!("webhook {url}: {status}"));
        }
        let status = post(
            chats.clone(),
            json!({ "kind": "slack", "name": "x", "webhook_url": url }),
        )
        .await;
        if status != 422 {
            accepted.push(format!("integration {url}: {status}"));
        }
    }
    // Public destinations still work; patching one to a private address is refused.
    let hook = request(
        &admin,
        "POST",
        &hooks,
        Some(json!({ "name": "ok", "url": "https://hooks.example.com/h" })),
        200,
    )
    .await;
    let patched = admin
        .patch(format!("{hooks}/{}", hook["id"].as_str().unwrap()))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "url": "http://10.1.2.3/" }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    if patched != 422 {
        accepted.push(format!("webhook patch: {patched}"));
    }
    eprintln!("#91 accepted private destinations: {accepted:#?}");
    assert!(accepted.is_empty(), "{accepted:#?}");
    // Deliveries run one webhook after another; the public one above would
    // spend its retries on an unresolvable name first.
    request(
        &admin,
        "DELETE",
        &format!("{hooks}/{}", hook["id"].as_str().unwrap()),
        None,
        204,
    )
    .await;

    // At delivery: a row stored before the setting was turned off (inserted
    // directly) points at a live local receiver. The flag change must not
    // reach it, and the delivery log records the refusal.
    let (port, hits) = counting_receiver().await;
    let pool = sqlx::PgPool::connect(&db).await.unwrap();
    let id: String = sqlx::query_scalar(
        "INSERT INTO webhooks (environment_id, name, url) VALUES ($1::uuid, 'old', $2) RETURNING id::text",
    )
    .bind(&env_id)
    .bind(format!("http://127.0.0.1:{port}/hook"))
    .fetch_one(&pool)
    .await
    .unwrap();
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/environments/{env_id}/flags")),
        Some(json!({ "key": "egress", "is_enabled": true })),
        200,
    )
    .await;
    let mut error = None;
    for _ in 0..50 {
        error = sqlx::query_scalar::<_, Option<String>>(
            "SELECT error FROM webhook_deliveries WHERE webhook_id = $1::uuid LIMIT 1",
        )
        .bind(&id)
        .fetch_optional(&pool)
        .await
        .unwrap()
        .flatten();
        if error.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eprintln!("#91 delivery to a stored loopback row: {error:?}, receiver hits {hits:?}");
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(
        error.as_deref().is_some_and(|e| e.contains("private")),
        "{error:?}"
    );
}

/// Review finding 2 (0.2.1): a proxy from the environment resolves the
/// destination itself, outside the resolver check. With
/// `WEBHOOK_ALLOW_PRIVATE_TARGETS=false` the delivery client must ignore
/// `HTTP_PROXY`: a stored hook to an internal-only name (which only a proxy
/// on the inside could resolve, e.g. to a private address) must never be
/// handed to the proxy. With the default setting the proxy is still used
/// (behaviour unchanged).
#[tokio::test]
async fn private_targets_setting_is_not_bypassed_through_an_env_proxy() {
    let Some(env) = test_env() else { return };
    for (allow_private, label) in [("false", "off"), ("true", "default")] {
        let (proxy_port, proxy_hits) = counting_receiver().await;
        let (target_port, target_hits) = counting_receiver().await;
        let proxy = format!("http://127.0.0.1:{proxy_port}");
        let db = env.fresh_database(&format!("cg_sec_proxy_{label}")).await;
        let server = Server::spawn(
            &db,
            &env.redis_url,
            &[
                ("WEBHOOK_ALLOW_PRIVATE_TARGETS", Some(allow_private)),
                ("HTTP_PROXY", Some(proxy.as_str())),
                ("http_proxy", Some(proxy.as_str())),
                ("HTTPS_PROXY", None),
                ("https_proxy", None),
                ("ALL_PROXY", None),
                ("all_proxy", None),
                ("NO_PROXY", None),
                ("no_proxy", None),
            ],
        )
        .await;
        let (admin, _, env_id) = complete_setup(&server).await;
        // Stored directly: the write-time check refuses the name when the
        // setting is off, as tested above. Delivery must refuse it too.
        let pool = sqlx::PgPool::connect(&db).await.unwrap();
        let id: String = sqlx::query_scalar(
            "INSERT INTO webhooks (environment_id, name, url) VALUES ($1::uuid, 'via-proxy', $2) RETURNING id::text",
        )
        .bind(&env_id)
        // `.test` is reserved (RFC 2606): it never resolves for the server,
        // so only a proxy could deliver it.
        .bind(format!("http://checkgate-internal.test:{target_port}/hook"))
        .fetch_one(&pool)
        .await
        .unwrap();
        request(
            &admin,
            "POST",
            &server.url(&format!("/api/environments/{env_id}/flags")),
            Some(json!({ "key": "egress-proxy", "is_enabled": true })),
            200,
        )
        .await;
        let mut delivery: Option<(Option<String>, Option<i32>)> = None;
        for _ in 0..80 {
            delivery = sqlx::query_as::<_, (Option<String>, Option<i32>)>(
                "SELECT error, status_code FROM webhook_deliveries WHERE webhook_id = $1::uuid LIMIT 1",
            )
            .bind(&id)
            .fetch_optional(&pool)
            .await
            .unwrap();
            if delivery.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let proxied = proxy_hits.load(std::sync::atomic::Ordering::SeqCst);
        let direct = target_hits.load(std::sync::atomic::Ordering::SeqCst);
        eprintln!(
            "proxy check, WEBHOOK_ALLOW_PRIVATE_TARGETS={allow_private}: delivery {delivery:?}, proxy hits {proxied}, direct hits {direct}"
        );
        if allow_private == "false" {
            assert_eq!(proxied, 0, "the hook went through the proxy");
            assert_eq!(direct, 0, "the hook reached the receiver");
            let error = delivery.and_then(|(e, _)| e);
            assert!(error.is_some(), "the delivery should fail: {error:?}");
        } else {
            assert!(
                proxied >= 1,
                "default setting: the env proxy is no longer used"
            );
        }
    }
}

// ── N2 ───────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn sdk_key_flag_reads_omit_the_owner_email() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_sec_n2").await;
    let server = Server::spawn(&db, &env.redis_url, &[]).await;
    let (admin, sdk_key, env_id) = complete_setup(&server).await;
    let flags = server.url(&format!("/api/environments/{env_id}/flags"));
    request(
        &admin,
        "POST",
        &flags,
        Some(json!({
            "key": "owned",
            "is_enabled": true,
            "tags": ["checkout"],
            "owner_email": "owner@acme.test",
        })),
        200,
    )
    .await;

    let sdk = bearer_client(&sdk_key);
    let list: Value = sdk.get(&flags).send().await.unwrap().json().await.unwrap();
    let one: Value = sdk
        .get(format!("{flags}/owned"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let admin_one = request(&admin, "GET", &format!("{flags}/owned"), None, 200).await;
    let admin_list = request(&admin, "GET", &flags, None, 200).await;
    eprintln!("N2 SDK-key list: {list}");
    eprintln!("N2 SDK-key get:  {one}");

    for (label, flag) in [("list", &list[0]), ("get", &one)] {
        assert_eq!(flag["key"], "owned", "{label}");
        assert!(
            flag.get("owner_email").is_none(),
            "{label}: an SDK key must not read the owner's email: {flag}"
        );
        assert_eq!(flag["tags"], json!(["checkout"]), "{label}: tags are kept");
    }
    // Users still see it.
    assert_eq!(admin_one["owner_email"], "owner@acme.test");
    assert_eq!(admin_list[0]["owner_email"], "owner@acme.test");
}

// ── N3 ───────────────────────────────────────────────────────────────────────

/// Opens `GET /stream` with `key` and returns a task that resolves when the
/// server ends the stream (or the 30 s cap passes: `false`).
async fn open_stream(base: &str, key: &str) -> tokio::task::JoinHandle<bool> {
    open_stream_as(&bearer_client(key), base).await
}

/// [`open_stream`] with any authenticated client (session cookie, token).
async fn open_stream_as(client: &reqwest::Client, base: &str) -> tokio::task::JoinHandle<bool> {
    let mut response = client.get(format!("{base}/stream")).send().await.unwrap();
    assert_eq!(response.status(), 200, "stream with valid credentials");
    // Read up to the bootstrap's `ready` event so the stream is established.
    let mut seen = String::new();
    while !seen.contains("event: ready") {
        let chunk = tokio::time::timeout(Duration::from_secs(10), response.chunk())
            .await
            .expect("bootstrap within 10 s")
            .unwrap()
            .expect("stream open");
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
    tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(30), async {
            while let Ok(Some(_)) = response.chunk().await {}
        })
        .await
        .is_ok()
    })
}

#[tokio::test]
async fn revoking_a_key_closes_its_open_streams_on_every_instance() {
    let Some(env) = test_env() else { return };
    let c = Cluster::start(&env, "cg_sec_n3", 2, &[]).await;
    let projects = request(
        &c.admin,
        "GET",
        &c.server(0).url("/api/projects"),
        None,
        200,
    )
    .await;
    let project = projects[0]["id"].as_str().unwrap().to_string();
    let keys = c.server(0).url(&format!("/api/projects/{project}/keys"));
    let doomed = request(
        &c.admin,
        "POST",
        &keys,
        Some(json!({ "name": "doomed", "environment_id": c.env_id })),
        200,
    )
    .await;
    let doomed_key = doomed["key"].as_str().unwrap().to_string();

    let on_a = open_stream(&c.base(0), &doomed_key).await;
    let on_b = open_stream(&c.base(1), &doomed_key).await;
    let survivor = open_stream(&c.base(1), &c.sdk_key).await;

    let revoked_at = std::time::Instant::now();
    request(
        &c.admin,
        "DELETE",
        &format!("{keys}/{}", doomed["id"]),
        None,
        204,
    )
    .await;

    // Both streams of the revoked key end; the cluster's resync spread is
    // 200 ms, the cap here is 10 s.
    let wait = |h: tokio::task::JoinHandle<bool>| async move {
        tokio::time::timeout(Duration::from_secs(10), h)
            .await
            .map(|r| r.unwrap())
            .unwrap_or(false)
    };
    let (closed_a, closed_b) = (wait(on_a).await, wait(on_b).await);
    let elapsed = revoked_at.elapsed();
    let reconnect = bearer_client(&doomed_key)
        .get(format!("{}/stream", c.base(1)))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    // Streams of other keys in the environment are resynced too (the
    // documented cost); they reconnect and bootstrap as usual.
    let survivor_closed = wait(survivor).await;
    let again = open_stream(&c.base(1), &c.sdk_key).await;
    again.abort();

    eprintln!(
        "N3 after revocation: closed on A {closed_a}, on B {closed_b} ({elapsed:?}); \
         reconnect {reconnect}; other key's stream resynced {survivor_closed}"
    );
    assert!(
        closed_a,
        "the revoked key's stream on the instance that revoked it"
    );
    assert!(closed_b, "the revoked key's stream on another instance");
    assert_eq!(reconnect, 401);
}

// ── #89 ──────────────────────────────────────────────────────────────────────

async fn scrape(addr: &str) -> String {
    reqwest::get(format!("http://{addr}/metrics"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

fn metric(text: &str, series: &str) -> f64 {
    text.lines()
        .find(|l| l.starts_with(series) && l[series.len()..].starts_with(' '))
        .unwrap_or_else(|| panic!("series {series} missing"))
        .rsplit(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

/// Creates a viewer, adds them to the setup project and logs them in on
/// instance 0. Returns (user id, project id, logged-in session client).
async fn member(c: &Cluster, email: &str) -> (i64, String, reqwest::Client) {
    let user = request(
        &c.admin,
        "POST",
        &c.server(0).url("/api/users"),
        Some(
            json!({ "name": email, "email": email, "role": "viewer", "password": "supersecret1" }),
        ),
        200,
    )
    .await;
    let user_id = user["id"].as_i64().unwrap();
    let projects = request(
        &c.admin,
        "GET",
        &c.server(0).url("/api/projects"),
        None,
        200,
    )
    .await;
    let project = projects[0]["id"].as_str().unwrap().to_string();
    request(
        &c.admin,
        "POST",
        &c.server(0).url(&format!("/api/projects/{project}/members")),
        Some(json!({ "user_id": user_id, "role": "viewer" })),
        200,
    )
    .await;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("X-Checkgate-Request", "true".parse().unwrap());
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .default_headers(headers)
        .build()
        .unwrap();
    request(
        &client,
        "POST",
        &c.server(0).url("/api/auth/login"),
        Some(json!({ "email": email, "password": "supersecret1" })),
        200,
    )
    .await;
    (user_id, project, client)
}

async fn ended_within(h: tokio::task::JoinHandle<bool>, within: Duration) -> bool {
    tokio::time::timeout(within, h)
        .await
        .map(|r| r.unwrap())
        .unwrap_or(false)
}

#[tokio::test]
async fn removing_a_member_closes_their_streams_on_every_instance() {
    let Some(env) = test_env() else { return };
    // The recheck backstop is pushed out of the way, so only the signal can
    // close the streams within the deadline.
    let c = Cluster::start(
        &env,
        "cg_sec_89",
        2,
        &[
            ("SSE_SESSION_RECHECK_SECS", Some("3600")),
            ("METRICS_ADDR", Some("127.0.0.1:0")),
        ],
    )
    .await;
    let (alice_id, project, alice) = member(&c, "alice@acme.test").await;
    let (_, _, bob) = member(&c, "bob@acme.test").await;

    let alice_a = open_stream_as(&alice, &c.base(0)).await;
    let alice_b = open_stream_as(&alice, &c.base(1)).await;
    let bob_b = open_stream_as(&bob, &c.base(1)).await;
    let sdk_b = open_stream(&c.base(1), &c.sdk_key).await;

    let removed_at = std::time::Instant::now();
    request(
        &c.admin,
        "DELETE",
        &c.server(0)
            .url(&format!("/api/projects/{project}/members/{alice_id}")),
        None,
        204,
    )
    .await;
    let closed_a = ended_within(alice_a, Duration::from_secs(10)).await;
    let closed_b = ended_within(alice_b, Duration::from_secs(10)).await;
    let elapsed = removed_at.elapsed();
    // Nobody else's stream is touched: still open 2 s later.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (bob_open, sdk_open) = (!bob_b.is_finished(), !sdk_b.is_finished());
    bob_b.abort();
    sdk_b.abort();
    let reconnect = alice
        .get(format!("{}/stream", c.base(1)))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    let m0 = scrape(&c.server(0).metrics_addr()).await;
    let m1 = scrape(&c.server(1).metrics_addr()).await;
    eprintln!(
        "#89 removal: closed on A {closed_a}, on B {closed_b} ({elapsed:?}); \
         bob open {bob_open}, sdk open {sdk_open}; reconnect {reconnect}"
    );
    assert!(
        closed_a,
        "the removed member's stream on the instance that removed them"
    );
    assert!(closed_b, "the removed member's stream on another instance");
    assert!(elapsed < Duration::from_secs(10));
    assert!(bob_open, "another member's stream stays open");
    assert!(
        sdk_open,
        "SDK-key streams of the project's environments stay open"
    );
    assert_eq!(reconnect, 403, "the reconnect is refused");
    assert_eq!(
        metric(
            &m0,
            "checkgate_resync_requests_total{trigger=\"member_removed\"}"
        ),
        1.0
    );
    for m in [&m0, &m1] {
        assert_eq!(
            metric(
                m,
                "checkgate_sse_disconnects_total{reason=\"access_revoked\"}"
            ),
            1.0
        );
    }
    assert!(metric(&m1, "checkgate_sse_rejections_total{reason=\"forbidden\"}") >= 1.0);
}

/// Redis Pub/Sub is at-most-once: a membership that ends without a signal
/// reaching an instance (here: removed in SQL, so no signal at all) still
/// ends the stream at the next access recheck.
#[tokio::test]
async fn a_stream_whose_access_ends_without_a_signal_closes_at_the_recheck() {
    let Some(env) = test_env() else { return };
    let c = Cluster::start(
        &env,
        "cg_sec_89_backstop",
        1,
        &[("SSE_SESSION_RECHECK_SECS", Some("2"))],
    )
    .await;
    let (alice_id, _, alice) = member(&c, "alice@acme.test").await;
    let (_, _, bob) = member(&c, "bob@acme.test").await;
    let alice_stream = open_stream_as(&alice, &c.base(0)).await;
    let bob_stream = open_stream_as(&bob, &c.base(0)).await;
    // Several rechecks pass with access intact: nothing closes.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!alice_stream.is_finished() && !bob_stream.is_finished());

    sqlx::query("DELETE FROM project_members WHERE user_id = $1")
        .bind(alice_id)
        .execute(&c.pool)
        .await
        .unwrap();
    let removed_at = std::time::Instant::now();
    let closed = ended_within(alice_stream, Duration::from_secs(10)).await;
    let elapsed = removed_at.elapsed();
    let bob_open = !bob_stream.is_finished();
    bob_stream.abort();
    eprintln!("#89 backstop: closed {closed} after {elapsed:?}, bob open {bob_open}");
    assert!(closed, "closed by the recheck");
    assert!(
        elapsed <= Duration::from_secs(4),
        "within one recheck interval (+ slack)"
    );
    assert!(bob_open);
}

// ── N4 ───────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn concurrent_failed_logins_cannot_exceed_the_lockout_limit() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_sec_n4").await;
    // Per-IP auth rate limiting off: every request here comes from 127.0.0.1,
    // and the per-email lockout is what is under test.
    let server = Server::spawn(
        &db,
        &env.redis_url,
        &[("RATE_LIMIT_AUTH_PER_MINUTE", Some("0"))],
    )
    .await;
    complete_setup(&server).await;
    let login = server.url("/api/auth/login");
    let pool = sqlx::PgPool::connect(&db).await.unwrap();
    let recorded = |email: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM login_attempts WHERE email = $1")
                .bind(email)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };

    // Sequential behaviour is unchanged: 4 failures leave 1 attempt, and a
    // correct password then succeeds and clears the history.
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("X-Checkgate-Request", "true".parse().unwrap());
    let client = reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap();
    for expected_remaining in [4, 3, 2, 1] {
        let r = client
            .post(&login)
            .json(&json!({ "email": ADMIN_EMAIL, "password": "wrong-password" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
        let body: Value = r.json().await.unwrap();
        assert_eq!(body["attempts_remaining"], expected_remaining);
    }
    let r = client
        .post(&login)
        .json(&json!({ "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "correct password before the limit");
    assert_eq!(recorded(ADMIN_EMAIL).await, 0, "success clears the history");

    // 20 concurrent wrong passwords for one account. A checked password logs
    // "Login failed: invalid credentials"; a refused attempt does not.
    let checked = || {
        server
            .log()
            .matches("Login failed: invalid credentials")
            .count()
    };
    let checked_before = checked();
    let attempts: Vec<_> = (0..20)
        .map(|_| {
            let client = client.clone();
            let login = login.clone();
            tokio::spawn(async move {
                let r = client
                    .post(&login)
                    .json(&json!({ "email": ADMIN_EMAIL, "password": "wrong-password" }))
                    .send()
                    .await
                    .unwrap();
                r.status().as_u16()
            })
        })
        .collect();
    let mut statuses = Vec::new();
    for a in attempts {
        statuses.push(a.await.unwrap());
    }
    statuses.sort_unstable();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let passwords_checked = checked() - checked_before;
    let failures_recorded = recorded(ADMIN_EMAIL).await;
    let locked = client
        .post(&login)
        .json(&json!({ "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    eprintln!(
        "N4 concurrent statuses {statuses:?}; passwords checked {passwords_checked}; \
         attempts recorded {failures_recorded}; correct password afterwards: {locked}"
    );
    assert!(
        passwords_checked <= 5,
        "at most MAX_ATTEMPTS passwords may be checked per window, got {passwords_checked}"
    );
    assert!(
        failures_recorded >= 5,
        "the burst is recorded: {failures_recorded}"
    );
    assert!(
        statuses.iter().all(|s| [401, 429].contains(s)),
        "{statuses:?}"
    );
    assert_eq!(locked, 429, "the account is locked after the burst");
}

// ── #90 ──────────────────────────────────────────────────────────────────────

/// A client that presents as `ip` to a server trusting 127.0.0.1 as a proxy.
fn client_from(ip: &str) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("X-Checkgate-Request", "true".parse().unwrap());
    headers.insert("X-Forwarded-For", ip.parse().unwrap());
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap()
}

async fn try_login(client: &reqwest::Client, url: &str, password: &str) -> (u16, Value) {
    let r = client
        .post(url)
        .json(&json!({ "email": ADMIN_EMAIL, "password": password }))
        .send()
        .await
        .unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn one_clients_failures_do_not_lock_out_another_client() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_sec_90").await;
    let server = Server::spawn(
        &db,
        &env.redis_url,
        &[
            ("RATE_LIMIT_AUTH_PER_MINUTE", Some("0")),
            ("TRUSTED_PROXIES", Some("127.0.0.1")),
            ("LOGIN_MAX_FAILURES_PER_ACCOUNT", Some("12")),
        ],
    )
    .await;
    complete_setup(&server).await;
    let login = server.url("/api/auth/login");
    let attacker = client_from("203.0.113.7");
    let user = client_from("198.51.100.20");

    // Client A: the sequential semantics are those of 0.2.0, per client.
    for expected_remaining in [4, 3, 2, 1] {
        let (status, body) = try_login(&attacker, &login, "wrong-password").await;
        assert_eq!(status, 401);
        assert_eq!(body["attempts_remaining"], expected_remaining);
    }
    let (status, _) = try_login(&attacker, &login, "wrong-password").await;
    assert_eq!(status, 429, "the fifth failure locks client A out");
    let (status, body) = try_login(&attacker, &login, ADMIN_PASSWORD).await;
    assert_eq!(status, 429, "A stays locked, even with the right password");
    assert!(body["retry_after_seconds"].as_i64().unwrap() > 0);

    // Client B is unaffected: full allowance, and the right password works.
    let (status, body) = try_login(&user, &login, "wrong-password").await;
    assert_eq!(
        (status, body["attempts_remaining"].as_i64()),
        (401, Some(4))
    );
    let (status, _) = try_login(&user, &login, ADMIN_PASSWORD).await;
    assert_eq!(status, 200, "client B logs in while A is locked out");
    // B's success clears only B's failures; A is still locked.
    let (status, _) = try_login(&attacker, &login, ADMIN_PASSWORD).await;
    assert_eq!(status, 429);

    // The per-account ceiling (12 here) still bounds the passwords checked
    // across many clients: 5 (A) + 5 + 2 more from new clients reach it, and
    // then every client, B included, is refused.
    for i in 0..7 {
        let (status, _) = try_login(&client_from(&format!("192.0.2.{i}")), &login, "nope").await;
        assert!(status == 401 || status == 429, "{status}");
    }
    let (status, body) = try_login(&user, &login, ADMIN_PASSWORD).await;
    assert_eq!(status, 429, "account ceiling reached: {body}");
    let checked = server
        .log()
        .matches("Login failed: invalid credentials")
        .count();
    // 5 (A) + 1 (B, then cleared by B's success) + 7 others = 13 checked;
    // the failures standing in the window never exceed the ceiling.
    let pool = sqlx::PgPool::connect(&db).await.unwrap();
    let standing: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM login_attempts WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(checked, 13, "every password check accounted for");
    assert!(
        standing <= 12,
        "failures in the window bounded by the ceiling: {standing}"
    );
}

// ── 0.2.1 review follow-ups ──────────────────────────────────────────────────

/// An IPv6 client usually controls a whole /64, so the per-client login
/// allowance is per /64, as the rate limiter's budget is.
#[tokio::test]
async fn ipv6_addresses_in_one_64_share_a_login_allowance() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_sec_90_v6").await;
    let server = Server::spawn(
        &db,
        &env.redis_url,
        &[
            ("RATE_LIMIT_AUTH_PER_MINUTE", Some("0")),
            ("TRUSTED_PROXIES", Some("127.0.0.1")),
        ],
    )
    .await;
    complete_setup(&server).await;
    let login = server.url("/api/auth/login");
    // Five failures spread over five addresses of one /64 ...
    for i in 1..=4 {
        let (status, body) =
            try_login(&client_from(&format!("2001:db8:0:1::{i}")), &login, "wrong").await;
        assert_eq!(
            (status, body["attempts_remaining"].as_i64()),
            (401, Some(5 - i))
        );
    }
    let (status, _) = try_login(&client_from("2001:db8:0:1::5"), &login, "wrong").await;
    assert_eq!(status, 429, "the fifth failure from the /64 locks it out");
    // ... lock out every address of that /64, even with the right password ...
    let (status, _) = try_login(&client_from("2001:db8:0:1::ffff"), &login, ADMIN_PASSWORD).await;
    assert_eq!(status, 429);
    // ... but not another /64.
    let (status, _) = try_login(&client_from("2001:db8:0:2::1"), &login, ADMIN_PASSWORD).await;
    assert_eq!(status, 200);
}

/// A stream opened with a personal access token closes once the token is
/// revoked (at the next access recheck).
#[tokio::test]
async fn a_revoked_tokens_open_stream_closes_at_the_recheck() {
    let Some(env) = test_env() else { return };
    let c = Cluster::start(
        &env,
        "cg_sec_pat_revoke",
        1,
        &[("SSE_SESSION_RECHECK_SECS", Some("2"))],
    )
    .await;
    let token = request(
        &c.admin,
        "POST",
        &c.server(0).url("/api/tokens"),
        Some(json!({ "name": "leaked", "scope": "read_only" })),
        200,
    )
    .await;
    let keep = request(
        &c.admin,
        "POST",
        &c.server(0).url("/api/tokens"),
        Some(json!({ "name": "kept", "scope": "read_only" })),
        200,
    )
    .await;
    let revoked_stream = open_stream(&c.base(0), token["token"].as_str().unwrap()).await;
    let kept_stream = open_stream(&c.base(0), keep["token"].as_str().unwrap()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !revoked_stream.is_finished(),
        "a valid token's stream stays open"
    );
    request(
        &c.admin,
        "DELETE",
        &c.server(0).url(&format!("/api/tokens/{}", token["id"])),
        None,
        204,
    )
    .await;
    let revoked_at = std::time::Instant::now();
    let closed = ended_within(revoked_stream, Duration::from_secs(10)).await;
    let elapsed = revoked_at.elapsed();
    let kept_open = !kept_stream.is_finished();
    kept_stream.abort();
    eprintln!(
        "PAT revocation: stream closed {closed} after {elapsed:?}; other token's stream open {kept_open}"
    );
    assert!(closed);
    assert!(elapsed <= Duration::from_secs(4), "{elapsed:?}");
    assert!(kept_open);
}
