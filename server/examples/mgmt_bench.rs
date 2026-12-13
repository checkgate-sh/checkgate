#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "benchmark harness, not shipped code"
)]
//! Authenticated management-API A/B: the same scenarios against several
//! server builds on one host, alternating builds every round.
//!
//! Each run starts the build on a fresh database, seeds a workspace (a
//! project editor, 50 flags, a `read_only` token, an SDK key), then measures
//! closed-loop scenarios: dashboard reads with a session cookie, the same
//! reads with a personal access token, a flag write, and the SDK snapshot
//! (which identity work must not touch). Per scenario it records throughput,
//! p50/p95/p99 latency, server CPU time per 1,000 requests and peak RSS
//! (sampled every 250 ms).
//!
//!     cargo build --release -p server --bin server --example mgmt_bench
//!     target/release/examples/mgmt_bench \
//!         --bin base=/path/to/v0.2.1/server --bin cand=target/release/server \
//!         --database-url postgres://postgres:postgres@localhost:55432/postgres \
//!         --redis-url redis://localhost:56379 \
//!         --rounds 3 --secs 10 --concurrency 8 --out mgmt.json
//!
//! The database role needs CREATEDB. Numbers from a busy host are not
//! evidence: the output records the host load average at every run.

use serde_json::{Value, json};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Args {
    bins: Vec<(String, String)>,
    database_url: String,
    redis_url: String,
    rounds: usize,
    secs: u64,
    warmup_secs: u64,
    concurrency: usize,
    out: Option<String>,
}

fn args() -> Args {
    let mut a = Args {
        bins: Vec::new(),
        database_url: "postgres://postgres:postgres@localhost:5432/postgres".into(),
        redis_url: "redis://localhost:6379".into(),
        rounds: 3,
        secs: 10,
        warmup_secs: 3,
        concurrency: 8,
        out: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut v = || it.next().expect("flag value");
        match flag.as_str() {
            "--bin" => {
                let spec = v();
                let (label, path) = spec.split_once('=').expect("--bin label=path");
                a.bins.push((label.into(), path.into()));
            }
            "--database-url" => a.database_url = v(),
            "--redis-url" => a.redis_url = v(),
            "--rounds" => a.rounds = v().parse().unwrap(),
            "--secs" => a.secs = v().parse().unwrap(),
            "--warmup-secs" => a.warmup_secs = v().parse().unwrap(),
            "--concurrency" => a.concurrency = v().parse().unwrap(),
            "--out" => a.out = Some(v()),
            other => panic!("unknown flag {other}"),
        }
    }
    assert!(!a.bins.is_empty(), "give at least one --bin label=path");
    a
}

/// Cumulative CPU seconds and resident set (KiB) of `pid`.
fn cpu_and_rss(pid: u32) -> (f64, u64) {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let rss = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    (cpu_seconds(pid), rss)
}

#[cfg(target_os = "linux")]
fn cpu_seconds(pid: u32) -> f64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // Fields after the command name, which may contain spaces.
    let rest = &stat[stat.rfind(')').unwrap() + 2..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    let ticks: f64 = f[11].parse::<f64>().unwrap() + f[12].parse::<f64>().unwrap();
    let hz: f64 = Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(100.0);
    ticks / hz
}

#[cfg(not(target_os = "linux"))]
fn cpu_seconds(pid: u32) -> f64 {
    // `ps -o time=` on macOS: [[hh:]mm:]ss.cc
    let out = Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .split(':')
        .fold(0.0, |acc, part| {
            acc * 60.0 + part.parse::<f64>().unwrap_or(0.0)
        })
}

fn load_average() -> String {
    let out = Command::new("uptime").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    text.rsplit("load average")
        .next()
        .unwrap_or("")
        .trim_start_matches(['s', ':'])
        .trim()
        .to_string()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Server {
    child: Child,
    base: String,
    _dir: std::path::PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start(bin: &str, db_url: &str, redis_url: &str, label: &str) -> Server {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("cg-mgmt-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let child = Command::new(bin)
        .env("DATABASE_URL", db_url)
        .env("REDIS_URL", redis_url)
        .env("PORT", port.to_string())
        .env(
            "SESSION_SECRET",
            "bench-session-secret-0123456789-0123456789-0123",
        )
        .env("SETUP_TOKEN", "bench-setup-token-0123456789")
        .env("COOKIE_SECURE", "false")
        .env("RUST_LOG", "warn")
        .env("PUBLIC_DIR", &dir)
        .env("RATE_LIMIT_AUTH_PER_MINUTE", "0")
        .env("RATE_LIMIT_API_PER_MINUTE", "0")
        .env("RATE_LIMIT_SDK_PER_MINUTE", "0")
        .env("RATE_LIMIT_SSE_PER_MINUTE", "0")
        .env("RATE_LIMIT_INGEST_PER_MINUTE", "0")
        .current_dir(&dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn server");
    // Owned by the guard at once: its Drop kills and reaps the process on
    // every path, the failed start below included.
    let server = Server {
        child,
        base: format!("http://127.0.0.1:{port}"),
        _dir: dir,
    };
    let client = reqwest::Client::new();
    for _ in 0..240 {
        if client
            .get(format!("{}/health", server.base))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{bin} did not become healthy");
}

async fn fresh_database(admin_url: &str, name: &str) -> String {
    let pool = sqlx::PgPool::connect(admin_url).await.unwrap();
    sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(&format!("CREATE DATABASE \"{name}\""))
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let mut url = reqwest::Url::parse(admin_url).unwrap();
    url.set_path(&format!("/{name}"));
    url.to_string()
}

async fn send(c: &reqwest::Client, method: &str, url: &str, body: Option<Value>) -> Value {
    let mut req = c
        .request(method.parse().unwrap(), url)
        .header("X-Checkgate-Request", "true");
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().await.unwrap();
    assert!(
        resp.status().is_success(),
        "{method} {url}: {}",
        resp.status()
    );
    resp.json().await.unwrap_or(Value::Null)
}

fn with_header(name: &str, value: &str) -> reqwest::Client {
    let mut h = reqwest::header::HeaderMap::new();
    h.insert(
        reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
        value.parse().unwrap(),
    );
    reqwest::Client::builder()
        .default_headers(h)
        .pool_max_idle_per_host(64)
        .build()
        .unwrap()
}

struct Seeded {
    session: reqwest::Client,
    pat: reqwest::Client,
    /// A service-account token with the editor role (v0.3.0 M5 builds only).
    service: Option<reqwest::Client>,
    sdk: reqwest::Client,
    project: String,
    env: String,
    /// One environment per worker, each with `flag-1` (M8).
    worker_envs: Vec<String>,
}

/// A workspace with a project editor (the measured identity), 50 flags, a
/// `read_only` token of the editor and an SDK key.
async fn seed(base: &str, workers: usize) -> Seeded {
    let anon = reqwest::Client::new();
    let setup_key = anon
        .get(format!("{base}/api/setup/key"))
        .header("X-Checkgate-Setup-Token", "bench-setup-token-0123456789")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let admin = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let r = admin
        .post(format!("{base}/api/setup/complete"))
        .header("X-Checkgate-Request", "true")
        .header("X-Checkgate-Setup-Token", "bench-setup-token-0123456789")
        .json(
            &json!({ "workspace_name": "Bench", "project_name": "Web", "name": "Admin",
                       "email": "admin@bench.test", "password": "bench-password-1" }),
        )
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    let env = setup_key["environment_id"].as_str().unwrap().to_string();
    let project = send(&admin, "GET", &format!("{base}/api/projects"), None).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let editor = send(
        &admin,
        "POST",
        &format!("{base}/api/users"),
        Some(
            json!({ "name": "Ed", "email": "editor@bench.test", "role": "viewer",
                     "password": "bench-password-1" }),
        ),
    )
    .await["id"]
        .as_i64()
        .unwrap();
    send(
        &admin,
        "POST",
        &format!("{base}/api/projects/{project}/members"),
        Some(json!({ "user_id": editor, "role": "editor" })),
    )
    .await;
    for i in 0..50 {
        send(
            &admin,
            "POST",
            &format!("{base}/api/environments/{env}/flags"),
            Some(
                json!({ "key": format!("flag-{i}"), "is_enabled": i % 2 == 0,
                         "rollout_percentage": 50, "rules": [] }),
            ),
        )
        .await;
    }
    let login = anon
        .post(format!("{base}/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": "editor@bench.test", "password": "bench-password-1" }))
        .send()
        .await
        .unwrap();
    let cookie = login
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
        // `cg_session` (v0.3.0+, COOKIE_SECURE=false) or `lg_session` (v0.2.x).
        .find(|v| v.starts_with("cg_session=") || v.starts_with("lg_session="))
        .unwrap();
    let session = with_header("cookie", &cookie);
    let token = send(
        &session,
        "POST",
        &format!("{base}/api/tokens"),
        Some(json!({ "name": "bench", "scope": "read_only" })),
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let service = seed_service_account(base, &admin, &project).await;
    let mut worker_envs = Vec::new();
    for i in 0..workers {
        let e = send(
            &admin,
            "POST",
            &format!("{base}/api/projects/{project}/environments"),
            Some(json!({ "name": format!("Bench {i}"), "slug": format!("bench-{i}") })),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_string();
        send(
            &admin,
            "POST",
            &format!("{base}/api/environments/{e}/flags"),
            Some(json!({ "key": "flag-1", "is_enabled": true, "rollout_percentage": 50, "rules": [] })),
        )
        .await;
        worker_envs.push(e);
    }
    Seeded {
        session,
        pat: with_header("authorization", &format!("Bearer {token}")),
        service,
        sdk: with_header(
            "authorization",
            &format!("Bearer {}", setup_key["key"].as_str().unwrap()),
        ),
        project,
        env,
        worker_envs,
    }
}

/// A service account with the Editor role and a `read_only` token, when the
/// build has service accounts (`None` for older builds).
async fn seed_service_account(
    base: &str,
    admin: &reqwest::Client,
    project: &str,
) -> Option<reqwest::Client> {
    let post = |path: String, body: Value, method: reqwest::Method| {
        admin
            .request(method, format!("{base}{path}"))
            .header("X-Checkgate-Request", "true")
            .json(&body)
            .send()
    };
    let r = post(
        "/api/service-accounts".into(),
        json!({ "name": "bench" }),
        reqwest::Method::POST,
    )
    .await
    .ok()?;
    if r.status().as_u16() != 201 {
        return None;
    }
    let id = r.json::<Value>().await.ok()?["id"].as_i64()?;
    let r = post(
        format!("/api/service-accounts/{id}/projects/{project}"),
        json!({ "role": "editor" }),
        reqwest::Method::PUT,
    )
    .await
    .ok()?;
    assert!(r.status().is_success(), "service-account role");
    let r = post(
        format!("/api/service-accounts/{id}/tokens"),
        json!({ "name": "bench", "scope": "read_only", "expires_in_days": 1 }),
        reqwest::Method::POST,
    )
    .await
    .ok()?;
    let token = r.json::<Value>().await.ok()?["token"].as_str()?.to_string();
    Some(with_header("authorization", &format!("Bearer {token}")))
}

struct Scenario {
    name: &'static str,
    method: &'static str,
    url: String,
    client: reqwest::Client,
    body: Option<Value>,
    /// When not empty, worker `w` sends `per_worker[w % len]` (method, URL,
    /// body) instead, with `{w}` in the URL replaced by `w`: several flags
    /// or environments, or a mix of reads and writes.
    per_worker: Vec<(&'static str, String, Option<Value>)>,
}

fn scenarios(base: &str, s: &Seeded) -> Vec<Scenario> {
    let env = &s.env;
    let project = &s.project;
    let mut list = vec![
        Scenario {
            name: "session GET /api/projects",
            method: "GET",
            url: format!("{base}/api/projects"),
            client: s.session.clone(),
            body: None,
            per_worker: Vec::new(),
        },
        Scenario {
            name: "session GET /api/projects/{id}/keys",
            method: "GET",
            url: format!("{base}/api/projects/{project}/keys"),
            client: s.session.clone(),
            body: None,
            per_worker: Vec::new(),
        },
        Scenario {
            name: "session GET /api/environments/{env}/flags",
            method: "GET",
            url: format!("{base}/api/environments/{env}/flags"),
            client: s.session.clone(),
            body: None,
            per_worker: Vec::new(),
        },
        Scenario {
            name: "PAT GET /api/environments/{env}/flags",
            method: "GET",
            url: format!("{base}/api/environments/{env}/flags"),
            client: s.pat.clone(),
            body: None,
            per_worker: Vec::new(),
        },
        Scenario {
            name: "PAT GET /api/tokens",
            method: "GET",
            url: format!("{base}/api/tokens"),
            client: s.pat.clone(),
            body: None,
            per_worker: Vec::new(),
        },
        Scenario {
            name: "session PATCH flag (audit write)",
            method: "PATCH",
            url: format!("{base}/api/environments/{env}/flags/flag-1"),
            client: s.session.clone(),
            body: Some(json!({ "description": "bench" })),
            per_worker: Vec::new(),
        },
        // M8 (G5): the same write without same-row contention, and across
        // environments, and mixed with reads.
        Scenario {
            name: "session PATCH distinct flags, one environment",
            method: "PATCH",
            url: String::new(),
            client: s.session.clone(),
            body: None,
            per_worker: vec![(
                "PATCH",
                format!("{base}/api/environments/{env}/flags/flag-{{w}}"),
                Some(json!({ "description": "bench" })),
            )],
        },
        Scenario {
            name: "session PATCH, one environment per worker",
            method: "PATCH",
            url: String::new(),
            client: s.session.clone(),
            body: None,
            per_worker: s
                .worker_envs
                .iter()
                .map(|e| {
                    (
                        "PATCH",
                        format!("{base}/api/environments/{e}/flags/flag-1"),
                        Some(json!({ "description": "bench" })),
                    )
                })
                .collect(),
        },
        Scenario {
            name: "mixed: 6 readers (flag list), 2 writers (distinct flags)",
            method: "GET",
            url: String::new(),
            client: s.session.clone(),
            body: None,
            per_worker: (0..8)
                .map(|w| {
                    if w < 6 {
                        ("GET", format!("{base}/api/environments/{env}/flags"), None)
                    } else {
                        (
                            "PATCH",
                            format!("{base}/api/environments/{env}/flags/flag-{{w}}"),
                            Some(json!({ "description": "bench" })),
                        )
                    }
                })
                .collect(),
        },
        Scenario {
            name: "SDK GET /flags/snapshot",
            method: "GET",
            url: format!("{base}/flags/snapshot"),
            client: s.sdk.clone(),
            body: None,
            per_worker: Vec::new(),
        },
    ];
    if let Some(service) = &s.service {
        list.push(Scenario {
            name: "service token GET /api/environments/{env}/flags",
            method: "GET",
            url: format!("{base}/api/environments/{env}/flags"),
            client: service.clone(),
            body: None,
            per_worker: Vec::new(),
        });
    }
    list
}

fn percentile(sorted: &[u64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx] as f64 / 1000.0
}

/// Closed loop: `concurrency` workers, each sending the next request when the
/// previous one completes. Returns (latencies in µs, each marked true for a
/// write, errors).
async fn drive(sc: &Scenario, concurrency: usize, dur: Duration) -> (Vec<(u64, bool)>, u64) {
    let deadline = Instant::now() + dur;
    let mut tasks = Vec::new();
    for w in 0..concurrency {
        let client = sc.client.clone();
        let (method, url, body) = if sc.per_worker.is_empty() {
            (sc.method, sc.url.clone(), sc.body.clone())
        } else {
            let (m, u, b) = &sc.per_worker[w % sc.per_worker.len()];
            (*m, u.replace("{w}", &w.to_string()), b.clone())
        };
        let write = method != "GET";
        let method: reqwest::Method = method.parse().unwrap();
        tasks.push(tokio::spawn(async move {
            let mut lat = Vec::new();
            let mut errors = 0_u64;
            while Instant::now() < deadline {
                let t = Instant::now();
                let mut req = client
                    .request(method.clone(), &url)
                    .header("X-Checkgate-Request", "true");
                if let Some(b) = &body {
                    req = req.json(b);
                }
                match req.send().await {
                    Ok(resp) if resp.status().is_success() => {
                        let _ = resp.bytes().await;
                        lat.push((t.elapsed().as_micros() as u64, write));
                    }
                    _ => errors += 1,
                }
            }
            (lat, errors)
        }));
    }
    let mut all = Vec::new();
    let mut errors = 0;
    for t in tasks {
        let (lat, e) = t.await.unwrap();
        all.extend(lat);
        errors += e;
    }
    (all, errors)
}

#[tokio::main]
async fn main() {
    let a = args();
    let mut runs = Vec::new();
    for round in 0..a.rounds {
        // Alternate the order every round so neither build always runs first.
        let mut order: Vec<&(String, String)> = a.bins.iter().collect();
        if round % 2 == 1 {
            order.reverse();
        }
        for (label, bin) in order {
            let db = fresh_database(&a.database_url, &format!("cg_mgmt_{label}_{round}")).await;
            let server = start(bin, &db, &a.redis_url, label).await;
            let pid = server.child.id();
            let seeded = seed(&server.base, a.concurrency).await;
            let (_, idle_rss) = cpu_and_rss(pid);
            for sc in scenarios(&server.base, &seeded) {
                drive(&sc, a.concurrency, Duration::from_secs(a.warmup_secs)).await;
                let (cpu0, _) = cpu_and_rss(pid);
                // Peak RSS: sampled every 250 ms while the scenario runs.
                let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let sampler = {
                    let stop = std::sync::Arc::clone(&stop);
                    tokio::task::spawn_blocking(move || {
                        let mut peak = 0_u64;
                        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                            peak = peak.max(cpu_and_rss(pid).1);
                            std::thread::sleep(Duration::from_millis(250));
                        }
                        peak
                    })
                };
                let started = Instant::now();
                let (tagged, errors) = drive(&sc, a.concurrency, Duration::from_secs(a.secs)).await;
                let mut lat: Vec<u64> = tagged.iter().map(|(l, _)| *l).collect();
                let mut writes: Vec<u64> =
                    tagged.iter().filter(|(_, w)| *w).map(|(l, _)| *l).collect();
                writes.sort_unstable();
                let elapsed = started.elapsed().as_secs_f64();
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                let peak_rss = sampler.await.unwrap();
                let (cpu1, rss) = cpu_and_rss(pid);
                lat.sort_unstable();
                let n = lat.len() as f64;
                let run = json!({
                    "round": round, "build": label, "scenario": sc.name,
                    "requests": lat.len(), "errors": errors,
                    "rps": n / elapsed,
                    "p50_ms": percentile(&lat, 0.50),
                    "p95_ms": percentile(&lat, 0.95),
                    "p99_ms": percentile(&lat, 0.99),
                    "server_cpu_ms_per_1k": if n > 0.0 { (cpu1 - cpu0) * 1000.0 / n * 1000.0 } else { 0.0 },
                    "rss_kib_after": rss, "peak_rss_kib": peak_rss.max(rss), "idle_rss_kib": idle_rss,
                    "load_average": load_average(),
                    "writes": writes.len(),
                    "write_rps": writes.len() as f64 / elapsed,
                    "write_p50_ms": if writes.is_empty() { 0.0 } else { percentile(&writes, 0.50) },
                    "write_p95_ms": if writes.is_empty() { 0.0 } else { percentile(&writes, 0.95) },
                    "write_p99_ms": if writes.is_empty() { 0.0 } else { percentile(&writes, 0.99) },
                });
                eprintln!("{run}");
                runs.push(run);
            }
            drop(server);
        }
    }
    let out = json!({
        "concurrency": a.concurrency, "secs": a.secs, "warmup_secs": a.warmup_secs,
        "rounds": a.rounds, "builds": a.bins.iter().map(|(l, b)| json!({"label": l, "bin": b})).collect::<Vec<_>>(),
        "runs": runs,
    });
    let text = serde_json::to_string_pretty(&out).unwrap();
    match a.out {
        Some(path) => std::fs::write(path, text).unwrap(),
        None => println!("{text}"),
    }
}
