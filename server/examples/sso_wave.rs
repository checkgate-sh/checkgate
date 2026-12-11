#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    dead_code,
    reason = "benchmark harness, not shipped code"
)]
//! Concurrent single sign-on and provider outage (v0.3.0 M1b; M0 gates G8, G9).
//!
//! Starts a server build against the in-repo mock provider and measures:
//!
//! 1. **baseline**: SDK `/flags/snapshot` latency with no sign-in traffic;
//! 2. **wave**: `--wave` concurrent SSO sign-ins (provider token latency
//!    `--token-latency-ms`) while the same snapshot load runs: sign-in
//!    successes, latency, server CPU per sign-in, and snapshot p50/p99;
//! 3. **outage**: the provider's token endpoint stops answering (black hole):
//!    another wave, how fast every sign-in fails, and snapshot latency.
//!
//! Usage:
//!
//!     cargo build --release -p server --bin server --example sso_wave
//!     target/release/examples/sso_wave --bin target/release/server \
//!         --database-url postgres://postgres:postgres@localhost:55432/postgres \
//!         --redis-url redis://localhost:56379 --wave 100 --out sso.json

#[path = "../tests/common/mock_idp.rs"]
mod mock_idp;

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mock_idp::{CLIENT_ID, CLIENT_SECRET, MockIdp, PUBLIC_URL, browser, finish, sign_in};
use serde_json::{Value, json};

struct Args {
    bin: String,
    database_url: String,
    redis_url: String,
    wave: usize,
    token_latency_ms: u64,
    out: Option<String>,
}

fn args() -> Args {
    let mut a = Args {
        bin: "target/release/server".into(),
        database_url: "postgres://postgres:postgres@localhost:5432/postgres".into(),
        redis_url: "redis://localhost:6379".into(),
        wave: 100,
        token_latency_ms: 50,
        out: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let v = it.next().expect("flag value");
        match flag.as_str() {
            "--bin" => a.bin = v,
            "--database-url" => a.database_url = v,
            "--redis-url" => a.redis_url = v,
            "--wave" => a.wave = v.parse().unwrap(),
            "--token-latency-ms" => a.token_latency_ms = v.parse().unwrap(),
            "--out" => a.out = Some(v),
            other => panic!("unknown flag {other}"),
        }
    }
    a
}

fn cpu_and_rss(pid: u32) -> (f64, u64) {
    let rss = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let rss = String::from_utf8_lossy(&rss.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    let t = Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let cpu = String::from_utf8_lossy(&t.stdout)
        .trim()
        .split(':')
        .fold(0.0, |acc, p| acc * 60.0 + p.parse::<f64>().unwrap_or(0.0));
    (cpu, rss)
}

fn percentile(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

struct Server {
    child: Child,
    base: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn fresh_db(admin_url: &str, name: &str) -> String {
    let pool = sqlx::PgPool::connect(admin_url).await.unwrap();
    sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(&format!("CREATE DATABASE \"{name}\""))
        .execute(&pool)
        .await
        .unwrap();
    let mut url = reqwest::Url::parse(admin_url).unwrap();
    url.set_path(&format!("/{name}"));
    url.to_string()
}

async fn start(a: &Args, db: &str) -> Server {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = std::env::temp_dir().join(format!("cg-sso-wave-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let child = Command::new(&a.bin)
        .env("DATABASE_URL", db)
        .env("REDIS_URL", &a.redis_url)
        .env("PORT", port.to_string())
        .env(
            "SESSION_SECRET",
            "bench-session-secret-0123456789-0123456789-0123",
        )
        .env("SETUP_TOKEN", "bench-setup-token-0123456789")
        .env("COOKIE_SECURE", "false")
        .env("RUST_LOG", "warn")
        .env("PUBLIC_DIR", &dir)
        .env("CHECKGATE_PUBLIC_URL", PUBLIC_URL)
        .env("OIDC_ALLOW_INSECURE_HTTP", "true")
        .env(
            "CHECKGATE_SECRET_KEY",
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
        )
        .env("RATE_LIMIT_AUTH_PER_MINUTE", "0")
        .env("RATE_LIMIT_API_PER_MINUTE", "0")
        .env("RATE_LIMIT_SDK_PER_MINUTE", "0")
        .current_dir(&dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Server {
        child,
        base: format!("http://127.0.0.1:{port}"),
    };
    for _ in 0..240 {
        if reqwest::get(format!("{}/health", server.base))
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("server did not start");
}

async fn post(c: &reqwest::Client, url: String, body: Value) -> Value {
    let r = c
        .post(url)
        .header("X-Checkgate-Request", "true")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    r.json().await.unwrap_or(Value::Null)
}

/// Closed-loop snapshot readers until `stop`; returns latencies in ms.
fn snapshot_load(
    base: String,
    key: String,
    stop: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<Vec<f64>> {
    tokio::spawn(async move {
        let client = reqwest::Client::new();
        let mut workers = Vec::new();
        for _ in 0..4 {
            let (client, base, key, stop) =
                (client.clone(), base.clone(), key.clone(), Arc::clone(&stop));
            workers.push(tokio::spawn(async move {
                let mut lat = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let t = Instant::now();
                    let r = client
                        .get(format!("{base}/flags/snapshot"))
                        .bearer_auth(&key)
                        .send()
                        .await
                        .unwrap();
                    assert!(r.status().is_success());
                    let _ = r.bytes().await;
                    lat.push(t.elapsed().as_secs_f64() * 1000.0);
                }
                lat
            }));
        }
        let mut all = Vec::new();
        for w in workers {
            all.extend(w.await.unwrap());
        }
        all
    })
}

async fn measure_snapshot(base: &str, key: &str, secs: u64) -> Value {
    let stop = Arc::new(AtomicBool::new(false));
    let h = snapshot_load(base.to_string(), key.to_string(), Arc::clone(&stop));
    tokio::time::sleep(Duration::from_secs(secs)).await;
    stop.store(true, Ordering::Relaxed);
    let mut lat = h.await.unwrap();
    json!({ "requests": lat.len(), "p50_ms": percentile(&mut lat, 0.5), "p99_ms": percentile(&mut lat, 0.99) })
}

async fn wave(base: &str, n: usize) -> (Vec<f64>, Vec<String>, f64) {
    let started = Instant::now();
    let mut tasks = Vec::new();
    for _ in 0..n {
        let base = base.to_string();
        tasks.push(tokio::spawn(async move {
            let b = browser();
            let t = Instant::now();
            let landing = sign_in(&b, &base, "mock").await;
            (
                t.elapsed().as_secs_f64() * 1000.0,
                landing.error().unwrap_or_else(|| "ok".into()),
            )
        }));
    }
    let mut lat = Vec::new();
    let mut outcomes = Vec::new();
    for t in tasks {
        let (l, o) = t.await.unwrap();
        lat.push(l);
        outcomes.push(o);
    }
    (lat, outcomes, started.elapsed().as_secs_f64())
}

fn tally(outcomes: &[String]) -> Value {
    let mut m = serde_json::Map::new();
    for o in outcomes {
        let e = m.entry(o.clone()).or_insert(json!(0));
        *e = json!(e.as_u64().unwrap() + 1);
    }
    Value::Object(m)
}

#[tokio::main]
async fn main() {
    let a = args();
    let db = fresh_db(&a.database_url, "cg_sso_wave").await;
    let idp = MockIdp::start("").await;
    let server = start(&a, &db).await;
    let pid = server.child.id();

    let key: Value = reqwest::Client::new()
        .get(format!("{}/api/setup/key", server.base))
        .header("X-Checkgate-Setup-Token", "bench-setup-token-0123456789")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sdk_key = key["key"].as_str().unwrap().to_string();
    let admin = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let r = admin
        .post(format!("{}/api/setup/complete", server.base))
        .header("X-Checkgate-Request", "true")
        .header("X-Checkgate-Setup-Token", "bench-setup-token-0123456789")
        .json(
            &json!({ "workspace_name": "Bench", "project_name": "Web", "name": "Admin",
                       "email": "admin@bench.test", "password": "benchpassword1" }),
        )
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    post(
        &admin,
        format!("{}/api/identity-providers", server.base),
        json!({
            "slug": "mock", "display_name": "Mock", "issuer": idp.issuer(), "client_id": CLIENT_ID,
            "client_secret": CLIENT_SECRET, "enabled": true, "signing_algs": ["ES256"],
        }),
    )
    .await;
    // Link the admin (the wave signs in as the same person, many browsers).
    let b = browser();
    let r = b
        .post(format!("{}/api/auth/login", server.base))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": "admin@bench.test", "password": "benchpassword1" }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    let link = post(
        &b,
        format!("{}/api/account/identities/link", server.base),
        json!({ "provider": "mock" }),
    )
    .await;
    finish(&b, &server.base, link["authorize_url"].as_str().unwrap()).await;

    let idle = cpu_and_rss(pid);
    let baseline = measure_snapshot(&server.base, &sdk_key, 5).await;

    // Wave.
    idp.set(|k| k.token_delay_ms = a.token_latency_ms);
    let (cpu0, _) = cpu_and_rss(pid);
    let stop = Arc::new(AtomicBool::new(false));
    let load = snapshot_load(server.base.clone(), sdk_key.clone(), Arc::clone(&stop));
    let (mut lat, outcomes, wall) = wave(&server.base, a.wave).await;
    stop.store(true, Ordering::Relaxed);
    let mut snap = load.await.unwrap();
    let (cpu1, rss_after_wave) = cpu_and_rss(pid);
    let ok = outcomes.iter().filter(|o| *o == "ok").count();
    let wave_result = json!({
        "sign_ins": a.wave, "outcomes": tally(&outcomes), "wall_s": wall,
        "sign_in_p50_ms": percentile(&mut lat, 0.5), "sign_in_p99_ms": percentile(&mut lat, 0.99),
        "server_cpu_ms_per_sign_in": (cpu1 - cpu0) * 1000.0 / ok.max(1) as f64,
        "snapshot_during": { "requests": snap.len(), "p50_ms": percentile(&mut snap, 0.5), "p99_ms": percentile(&mut snap, 0.99) },
        "rss_kib_after": rss_after_wave,
    });

    // Outage: the token endpoint black-holes.
    idp.set(|k| k.token_delay_ms = 60_000);
    let stop = Arc::new(AtomicBool::new(false));
    let load = snapshot_load(server.base.clone(), sdk_key.clone(), Arc::clone(&stop));
    let (mut lat, outcomes, wall) = wave(&server.base, a.wave).await;
    stop.store(true, Ordering::Relaxed);
    let mut snap = load.await.unwrap();
    let outage = json!({
        "sign_ins": a.wave, "outcomes": tally(&outcomes), "wall_s": wall,
        "fail_p50_ms": percentile(&mut lat, 0.5), "fail_p99_ms": percentile(&mut lat, 0.99),
        "snapshot_during": { "requests": snap.len(), "p50_ms": percentile(&mut snap, 0.5), "p99_ms": percentile(&mut snap, 0.99) },
    });
    // Password sign-in still works while the provider is down.
    let p = reqwest::Client::new()
        .post(format!("{}/api/auth/login", server.base))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": "admin@bench.test", "password": "benchpassword1" }))
        .send()
        .await
        .unwrap();

    let out = json!({
        "bin": a.bin, "token_latency_ms": a.token_latency_ms,
        "idle_rss_kib": idle.1, "baseline_snapshot": baseline,
        "wave": wave_result, "outage": outage,
        "password_login_during_outage": p.status().as_u16(),
        "load_average": String::from_utf8_lossy(&Command::new("uptime").output().unwrap().stdout).trim().to_string(),
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
    if let Some(path) = a.out {
        std::fs::write(path, serde_json::to_string_pretty(&out).unwrap()).unwrap();
    }
}
