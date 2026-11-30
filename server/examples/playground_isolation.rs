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
//! Does evaluation-playground load slow down SDK traffic? (issue #75)
//!
//! Against an already running server whose setup is complete: seeds an
//! environment with `--flags` flags (default 10 000; once, idempotent), then
//! alternates rounds without and with playground saturation (`--rounds`
//! pairs, `--secs` each). In every round it measures:
//!
//! - `GET /flags/snapshot?v=2` latency, `--snapshot-clients` closed loops;
//! - SSE propagation: `--streams` open `/stream` connections, one flag
//!   patched every 250 ms, time from the PATCH response to the event on each
//!   stream.
//!
//! "With playground" adds `--playground-clients` closed loops calling
//! `POST …/flags/{key}/evaluate` on a flag with prerequisites, enough to keep
//! the playground limit saturated (a refused client waits `Retry-After`, as
//! the dashboard and well-behaved scripts do); their 200/503 counts are
//! reported. Against a server without a limit (0.2.0) every call is served.
//!
//!     playground_isolation --url http://127.0.0.1:3000 \
//!         --email admin@acme.test --password supersecret1 \
//!         --sdk-key <key> --env <environment id> --out result.json

use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct Args {
    url: String,
    email: String,
    password: String,
    sdk_key: String,
    env: String,
    flags: usize,
    rounds: usize,
    secs: u64,
    snapshot_clients: usize,
    streams: usize,
    playground_clients: usize,
    out: Option<String>,
}

fn args() -> Args {
    let mut a = Args {
        url: "http://127.0.0.1:3000".into(),
        email: String::new(),
        password: String::new(),
        sdk_key: String::new(),
        env: String::new(),
        flags: 10_000,
        rounds: 3,
        secs: 20,
        snapshot_clients: 4,
        streams: 50,
        playground_clients: 32,
        out: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().expect("missing value");
        match k.as_str() {
            "--url" => a.url = v(),
            "--email" => a.email = v(),
            "--password" => a.password = v(),
            "--sdk-key" => a.sdk_key = v(),
            "--env" => a.env = v(),
            "--flags" => a.flags = v().parse().unwrap(),
            "--rounds" => a.rounds = v().parse().unwrap(),
            "--secs" => a.secs = v().parse().unwrap(),
            "--snapshot-clients" => a.snapshot_clients = v().parse().unwrap(),
            "--streams" => a.streams = v().parse().unwrap(),
            "--playground-clients" => a.playground_clients = v().parse().unwrap(),
            "--out" => a.out = Some(v()),
            other => panic!("unknown argument {other}"),
        }
    }
    a
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let idx = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[idx]
}

fn summary(mut v: Vec<f64>) -> Value {
    v.sort_by(f64::total_cmp);
    json!({
        "n": v.len(),
        "p50_ms": quantile(&v, 0.50),
        "p95_ms": quantile(&v, 0.95),
        "p99_ms": quantile(&v, 0.99),
    })
}

async fn admin_client(a: &Args) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("X-Checkgate-Request", "true".parse().unwrap());
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .default_headers(headers)
        .build()
        .unwrap();
    let r = client
        .post(format!("{}/api/auth/login", a.url))
        .json(&json!({ "email": a.email, "password": a.password }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "login: {}", r.status());
    client
}

/// Creates `noise-0…` flags up to `n` (with a few segment rules), plus the
/// playground target `pg-top` with a chain of prerequisites and the
/// propagation probe flag. Skips what exists.
async fn seed(a: &Args, admin: &reqwest::Client) {
    let flags_url = format!("{}/api/environments/{}/flags", a.url, a.env);
    let _ = admin
        .post(format!("{}/api/environments/{}/segments", a.url, a.env))
        .json(&json!({ "name": "Beta", "key": "beta",
            "rules": [{ "attribute": "tier", "operator": "equals", "values": ["beta"] }] }))
        .send()
        .await
        .unwrap();
    // An SDK-key read: the admin client's session cookie would take priority.
    let existing: Value = reqwest::Client::new()
        .get(format!("{}/flags/snapshot?v=2", a.url))
        .bearer_auth(&a.sdk_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let have = existing["flags"].as_array().map_or(0, Vec::len);
    eprintln!("seed: {have} flags present, target {}", a.flags);
    let next = Arc::new(AtomicU64::new(0));
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let (admin, url, next, n) = (admin.clone(), flags_url.clone(), Arc::clone(&next), a.flags);
        tasks.push(tokio::spawn(async move {
            loop {
                let i = next.fetch_add(1, Ordering::SeqCst) as usize;
                if i >= n {
                    break;
                }
                let mut body = json!({
                    "key": format!("noise-{i}"), "is_enabled": !i.is_multiple_of(3),
                    "rollout_percentage": (i % 100) as u32,
                    "rules": [{ "attribute": "country", "operator": "equals", "values": ["PH", "SG", "US"] }],
                });
                if i.is_multiple_of(10) {
                    body["rules"] = json!([{ "segment_key": "beta" }]);
                }
                let r = admin.post(&url).json(&body).send().await.unwrap();
                // 409: already there from an earlier run.
                assert!(r.status().is_success() || r.status() == 409, "{}", r.status());
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    for (key, prereqs) in [
        ("pg-c3", json!([])),
        ("pg-c2", json!([{ "flag_key": "pg-c3" }])),
        ("pg-c1", json!([{ "flag_key": "pg-c2" }])),
        ("pg-top", json!([{ "flag_key": "pg-c1" }])),
        ("probe", json!([])),
    ] {
        let _ = admin
            .post(&flags_url)
            .json(
                &json!({ "key": key, "is_enabled": true, "prerequisites": prereqs,
                "rules": [{ "segment_key": "beta" }] }),
            )
            .send()
            .await
            .unwrap();
    }
}

struct Round {
    reconnects: u64,
    snapshot_ms: Vec<f64>,
    propagation_ms: Vec<f64>,
    playground_ok: u64,
    playground_busy: u64,
    playground_other: u64,
}

async fn round(a: &Args, admin: &reqwest::Client, with_playground: bool, nonce_base: u64) -> Round {
    let stop = Arc::new(AtomicBool::new(false));
    let sdk = reqwest::Client::new();

    // SSE streams; each records the arrival of every probe nonce. A stream
    // the server ends (a resync, say) reconnects, as an SDK would, and is
    // counted.
    let sent: Arc<std::sync::Mutex<std::collections::HashMap<u64, Instant>>> = Arc::default();
    let arrivals: Arc<std::sync::Mutex<Vec<f64>>> = Arc::default();
    let reconnects = Arc::new(AtomicU64::new(0));
    let ready = Arc::new(tokio::sync::Barrier::new(a.streams + 1));
    let mut streams = Vec::new();
    for _ in 0..a.streams {
        let (sdk, url, key) = (sdk.clone(), format!("{}/stream", a.url), a.sdk_key.clone());
        let (sent, arrivals, stop) = (Arc::clone(&sent), Arc::clone(&arrivals), Arc::clone(&stop));
        let (reconnects, ready) = (Arc::clone(&reconnects), Arc::clone(&ready));
        streams.push(tokio::spawn(async move {
            let mut first = true;
            let mut newest: u64 = 0;
            while !stop.load(Ordering::Relaxed) {
                let Ok(mut resp) = sdk.get(&url).bearer_auth(&key).send().await else {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                };
                let mut tail = String::new();
                let mut bootstrapped = false;
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let chunk = match tokio::time::timeout(Duration::from_millis(500), resp.chunk())
                        .await
                    {
                        Err(_) => continue,
                        Ok(Ok(Some(chunk))) => chunk,
                        Ok(_) => break, // ended or failed: reconnect
                    };
                    let now = Instant::now();
                    tail.push_str(&String::from_utf8_lossy(&chunk));
                    if !bootstrapped && tail.contains("event: ready") {
                        bootstrapped = true;
                        if first {
                            first = false;
                            ready.wait().await;
                        }
                    }
                    while let Some(at) = tail.find("probe-nonce-") {
                        let rest = &tail[at + 12..];
                        let end = rest
                            .find(|c: char| !c.is_ascii_digit())
                            .unwrap_or(rest.len());
                        if end == rest.len() {
                            break; // nonce split across chunks
                        }
                        if let Ok(n) = rest[..end].parse::<u64>()
                            && n > newest
                        {
                            newest = n;
                            if let Some(t) = sent.lock().unwrap().get(&n) {
                                arrivals
                                    .lock()
                                    .unwrap()
                                    .push(now.duration_since(*t).as_secs_f64() * 1e3);
                            }
                        }
                        tail.drain(..at + 12 + end);
                    }
                    if tail.len() > 4096 {
                        let keep = tail.len() - 64;
                        tail.drain(..keep);
                    }
                }
                reconnects.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }));
    }
    // Every stream has bootstrapped once before measuring.
    ready.wait().await;

    // Snapshot closed loops.
    let snapshot_ms: Arc<std::sync::Mutex<Vec<f64>>> = Arc::default();
    let mut tasks = Vec::new();
    for _ in 0..a.snapshot_clients {
        let (sdk, url, key, stop, out) = (
            sdk.clone(),
            format!("{}/flags/snapshot?v=2", a.url),
            a.sdk_key.clone(),
            Arc::clone(&stop),
            Arc::clone(&snapshot_ms),
        );
        tasks.push(tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                let r = sdk.get(&url).bearer_auth(&key).send().await.unwrap();
                assert_eq!(r.status(), 200);
                let _ = r.bytes().await.unwrap();
                out.lock().unwrap().push(t.elapsed().as_secs_f64() * 1e3);
            }
        }));
    }

    // Playground saturation.
    let counts = Arc::new([AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)]);
    if with_playground {
        for i in 0..a.playground_clients {
            let (admin, url, stop, counts) = (
                admin.clone(),
                format!("{}/api/environments/{}/flags/pg-top/evaluate", a.url, a.env),
                Arc::clone(&stop),
                Arc::clone(&counts),
            );
            tasks.push(tokio::spawn(async move {
                while !stop.load(Ordering::Relaxed) {
                    let r = admin
                        .post(&url)
                        .json(&json!({ "targeting_key": format!("u{i}"), "attributes": { "tier": "beta" } }))
                        .send()
                        .await
                        .unwrap();
                    let slot = match r.status().as_u16() {
                        200 => 0,
                        503 | 429 => 1,
                        _ => 2,
                    };
                    counts[slot].fetch_add(1, Ordering::Relaxed);
                    let _ = r.bytes().await;
                    // A well-behaved client honours Retry-After (1 s): the
                    // limit stays saturated without a flood of retries.
                    if slot == 1 {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }));
        }
    }

    // Propagation probes.
    let patch_url = format!("{}/api/environments/{}/flags/probe", a.url, a.env);
    let deadline = Instant::now() + Duration::from_secs(a.secs);
    let mut n = nonce_base;
    while Instant::now() < deadline {
        n += 1;
        let nonce = n.to_string();
        // From the start of the write: an event can arrive before the PATCH
        // response does.
        sent.lock().unwrap().insert(n, Instant::now());
        let r = admin
            .patch(&patch_url)
            .json(&json!({ "description": format!("probe-nonce-{nonce}") }))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "probe patch: {}", r.status());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // Let the last events arrive.
    tokio::time::sleep(Duration::from_secs(2)).await;
    stop.store(true, Ordering::Relaxed);
    for t in tasks {
        t.await.unwrap();
    }
    for s in streams {
        s.abort();
    }
    let probes = sent.lock().unwrap().len();
    let reconnects = reconnects.load(Ordering::Relaxed);
    let propagation_ms = std::mem::take(&mut *arrivals.lock().unwrap());
    let expected = probes * a.streams;
    if propagation_ms.len() < expected {
        eprintln!(
            "  warning: {} of {expected} probe deliveries observed",
            propagation_ms.len()
        );
    }
    Round {
        reconnects,
        snapshot_ms: std::mem::take(&mut *snapshot_ms.lock().unwrap()),
        propagation_ms,
        playground_ok: counts[0].load(Ordering::Relaxed),
        playground_busy: counts[1].load(Ordering::Relaxed),
        playground_other: counts[2].load(Ordering::Relaxed),
    }
}

#[tokio::main]
async fn main() {
    let a = args();
    let admin = admin_client(&a).await;
    seed(&a, &admin).await;
    let mut rounds = Vec::new();
    let (mut base_snap, mut base_prop, mut load_snap, mut load_prop) =
        (vec![], vec![], vec![], vec![]);
    for r in 0..a.rounds {
        for with in [false, true] {
            eprintln!("round {r}: playground load {with}");
            let res = round(
                &a,
                &admin,
                with,
                (r as u64 * 2 + u64::from(with)) * 1_000_000,
            )
            .await;
            let entry = json!({
                "round": r,
                "playground_load": with,
                "snapshot": summary(res.snapshot_ms.clone()),
                "propagation": summary(res.propagation_ms.clone()),
                "stream_reconnects": res.reconnects,
                "playground": { "ok": res.playground_ok, "busy": res.playground_busy, "other": res.playground_other },
            });
            eprintln!("  {entry}");
            rounds.push(entry);
            if with {
                load_snap.extend(res.snapshot_ms);
                load_prop.extend(res.propagation_ms);
            } else {
                base_snap.extend(res.snapshot_ms);
                base_prop.extend(res.propagation_ms);
            }
        }
    }
    let (bs, bp, ls, lp) = (
        summary(base_snap),
        summary(base_prop),
        summary(load_snap),
        summary(load_prop),
    );
    let ratio =
        |l: &Value, b: &Value| l["p99_ms"].as_f64().unwrap() / b["p99_ms"].as_f64().unwrap();
    let result = json!({
        "flags": a.flags,
        "rounds": rounds,
        "pooled": {
            "baseline": { "snapshot": bs, "propagation": bp },
            "playground_load": { "snapshot": ls, "propagation": lp },
            "snapshot_p99_ratio": ratio(&ls, &bs),
            "propagation_p99_ratio": ratio(&lp, &bp),
        },
    });
    println!("{}", serde_json::to_string_pretty(&result).unwrap());
    if let Some(out) = a.out {
        std::fs::write(out, serde_json::to_string_pretty(&result).unwrap()).unwrap();
    }
}
