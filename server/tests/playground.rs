#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! The evaluation playground (`POST /api/environments/{env}/flags/{key}/evaluate`):
//! it answers what the SDKs answer for the same configuration revision, it
//! respects project RBAC, it validates its input, and it changes nothing.

mod common;

use common::*;
use serde_json::{Value, json};

fn vectors() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../sdks/conformance/vectors/evaluation.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

async fn evaluate(
    client: &reqwest::Client,
    server: &Server,
    env: &str,
    key: &str,
    body: Value,
) -> reqwest::Response {
    client
        .post(server.url(&format!("/api/environments/{env}/flags/{key}/evaluate")))
        .header("X-Checkgate-Request", "true")
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn playground_matches_the_shared_vectors_and_changes_nothing() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_playground").await;
    let server = Server::spawn(&db, &env.redis_url, &[]).await;
    let (admin, sdk_key, env_id) = complete_setup(&server).await;

    let doc = vectors();
    for flag in doc["flags"].as_array().unwrap() {
        request(
            &admin,
            "POST",
            &server.url(&format!("/api/environments/{env_id}/flags")),
            Some(flag.clone()),
            200,
        )
        .await;
    }

    // Revisions as the SDK snapshot serves them.
    let snapshot: Value = bearer_client(&sdk_key)
        .get(server.url("/flags/snapshot?v=2"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let audit_before = request(
        &admin,
        "GET",
        &server.url(&format!("/api/environments/{env_id}/audit")),
        None,
        200,
    )
    .await;

    let mut checked = 0;
    for case in doc["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let flag = case["flag"].as_str().unwrap();
        let r = evaluate(
            &admin,
            &server,
            &env_id,
            flag,
            json!({ "targeting_key": case["user"], "attributes": case["attributes"] }),
        )
        .await;
        if case["expect"].is_null() {
            assert_eq!(r.status(), 404, "{name}");
            continue;
        }
        assert_eq!(r.status(), 200, "{name}");
        let got: Value = r.json().await.unwrap();
        let want = &case["expect"];
        for field in ["enabled", "value", "reason"] {
            assert_eq!(got[field], want[field], "{name}: {field}");
        }
        assert_eq!(
            got["matched_rule"]
                .get("source_index")
                .cloned()
                .unwrap_or(Value::Null),
            want.get("rule_index").cloned().unwrap_or(Value::Null),
            "{name}: rule (no segments, so expanded index == stored index)"
        );
        assert_eq!(
            got["rollout"].get("bucket").cloned().unwrap_or(Value::Null),
            want.get("rollout_bucket").cloned().unwrap_or(Value::Null),
            "{name}: bucket"
        );
        assert_eq!(
            got["variant"].get("index").cloned().unwrap_or(Value::Null),
            want.get("variant_index").cloned().unwrap_or(Value::Null),
            "{name}: variant"
        );
        assert_eq!(
            got["revision"], snapshot["revisions"][flag],
            "{name}: revision"
        );
        checked += 1;
    }
    assert!(checked > 80, "checked {checked}");

    // Prerequisites are reported with their outcome and revision.
    let r = evaluate(
        &admin,
        &server,
        &env_id,
        "needs-chain",
        json!({ "targeting_key": "u" }),
    )
    .await;
    let got: Value = r.json().await.unwrap();
    assert_eq!(got["reason"], "PREREQUISITE_FAILED");
    assert_eq!(got["prerequisites"][0]["flag_key"], "static-on");
    assert_eq!(got["prerequisites"][0]["outcome"], "satisfied");
    assert_eq!(got["prerequisites"][1]["outcome"], "unsatisfied");
    assert_eq!(
        got["prerequisites"][1]["revision"],
        snapshot["revisions"]["needs-base"]
    );
    assert_eq!(got["referenced_attributes"], json!(["beta"]));
    assert_eq!(got["missing_attributes"], json!(["beta"]));

    // Nothing changed: same revisions, no audit entries, no impressions.
    let snapshot_after: Value = bearer_client(&sdk_key)
        .get(server.url("/flags/snapshot?v=2"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["revisions"], snapshot_after["revisions"]);
    let audit_after = request(
        &admin,
        "GET",
        &server.url(&format!("/api/environments/{env_id}/audit")),
        None,
        200,
    )
    .await;
    assert_eq!(audit_before, audit_after);
    let stats = request(
        &admin,
        "GET",
        &server.url(&format!("/api/environments/{env_id}/impressions?limit=10")),
        None,
        200,
    )
    .await;
    assert_eq!(stats["total"], 0, "{stats}");
}

#[tokio::test]
async fn playground_traces_segment_rules_and_validates_input() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_playground_seg").await;
    let server = Server::spawn(&db, &env.redis_url, &[]).await;
    let (admin, sdk_key, env_id) = complete_setup(&server).await;

    request(
        &admin,
        "POST",
        &server.url(&format!("/api/environments/{env_id}/segments")),
        Some(json!({
            "name": "Beta", "key": "beta",
            "rules": [
                { "attribute": "email", "operator": "ends_with", "values": ["@acme.test"] },
                { "attribute": "tier", "operator": "equals", "values": ["beta"] }
            ]
        })),
        200,
    )
    .await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/environments/{env_id}/flags")),
        Some(json!({
            "key": "theme", "is_enabled": true, "rollout_percentage": 0, "description": null,
            "flag_type": "string", "default_value": "classic",
            "rules": [
                { "attribute": "country", "operator": "equals", "values": ["PH"], "variant": "local" },
                { "segment_key": "beta", "variant": "beta" }
            ]
        })),
        200,
    )
    .await;

    // The second segment rule is expanded rule 2, stored rule 1.
    let r = evaluate(
        &admin,
        &server,
        &env_id,
        "theme",
        json!({ "targeting_key": "u", "attributes": { "tier": "beta" } }),
    )
    .await;
    assert_eq!(r.status(), 200);
    let got: Value = r.json().await.unwrap();
    assert_eq!(got["value"], "beta");
    assert_eq!(got["reason"], "TARGETING_MATCH");
    assert_eq!(got["matched_rule"]["source_index"], 1);
    assert_eq!(got["matched_rule"]["segment_key"], "beta");
    assert_eq!(got["matched_rule"]["segment_rule_index"], 1);
    assert_eq!(got["matched_rule"]["rule"]["attribute"], "tier");
    assert_eq!(
        got["referenced_attributes"],
        json!(["country", "email", "tier"])
    );
    assert_eq!(got["missing_attributes"], json!(["country", "email"]));

    // Numbers and booleans are accepted as strings.
    let r = evaluate(
        &admin,
        &server,
        &env_id,
        "theme",
        json!({ "targeting_key": "u", "attributes": { "country": "PH", "age": 30, "vip": true } }),
    )
    .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap()["value"], "local");

    // Invalid input is refused with a message, never half-evaluated.
    for bad in [
        json!({ "targeting_key": "u", "attributes": { "o": { "a": 1 } } }),
        json!({ "targeting_key": "u", "attributes": { "n": null } }),
        json!({ "targeting_key": "u", "attributes": [1, 2] }),
        json!({ "attributes": {} }),
        json!({ "targeting_key": "u", "extra": 1 }),
        json!({ "targeting_key": "u".repeat(513) }),
        json!({ "targeting_key": "u", "attributes": (0..101).map(|i| (format!("a{i}"), json!("v"))).collect::<serde_json::Map<_, _>>() }),
    ] {
        let r = evaluate(&admin, &server, &env_id, "theme", bad.clone()).await;
        assert_eq!(r.status(), 422, "{bad}");
        assert!(
            r.json::<Value>().await.unwrap()["error"].is_string(),
            "{bad}"
        );
    }
    // Over the API body limit.
    let huge = json!({ "targeting_key": "u", "attributes": { "a": "x".repeat(70_000) } });
    assert_eq!(
        evaluate(&admin, &server, &env_id, "theme", huge)
            .await
            .status(),
        413
    );
    // Unknown and invalid keys.
    assert_eq!(
        evaluate(
            &admin,
            &server,
            &env_id,
            "nope",
            json!({ "targeting_key": "u" })
        )
        .await
        .status(),
        404
    );
    assert_eq!(
        evaluate(
            &admin,
            &server,
            &env_id,
            "bad%20key",
            json!({ "targeting_key": "u" })
        )
        .await
        .status(),
        404
    );

    // An SDK key cannot use it, even for its own environment.
    assert_eq!(
        bearer_client(&sdk_key)
            .post(server.url(&format!("/api/environments/{env_id}/flags/theme/evaluate")))
            .json(&json!({ "targeting_key": "u" }))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    // Unauthenticated.
    assert_eq!(
        evaluate(
            &reqwest::Client::new(),
            &server,
            &env_id,
            "theme",
            json!({ "targeting_key": "u" })
        )
        .await
        .status(),
        401
    );
}

#[tokio::test]
async fn playground_follows_project_membership() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_playground_rbac").await;
    let server = Server::spawn(&db, &env.redis_url, &[]).await;
    let (admin, _sdk_key, env_a) = complete_setup(&server).await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/environments/{env_a}/flags")),
        Some(json!({ "key": "secret-launch", "is_enabled": true, "rollout_percentage": null, "description": null })),
        200,
    )
    .await;

    let pool = sqlx::PgPool::connect(&db).await.unwrap();
    let project_a: String =
        sqlx::query_scalar("SELECT project_id::text FROM environments WHERE id = $1::uuid")
            .bind(&env_a)
            .fetch_one(&pool)
            .await
            .unwrap();
    pool.close().await;
    let project_b = request(
        &admin,
        "POST",
        &server.url("/api/projects"),
        Some(json!({ "name": "Other" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut ids = Vec::new();
    for (email, role) in [
        ("viewer-a@acme.test", "viewer"),
        ("editor-b@acme.test", "editor"),
        ("outsider@acme.test", "viewer"),
    ] {
        let user = request(
            &admin,
            "POST",
            &server.url("/api/users"),
            Some(
                json!({ "name": email, "email": email, "role": role, "password": ADMIN_PASSWORD }),
            ),
            200,
        )
        .await;
        ids.push(user["id"].as_i64().unwrap());
    }
    for (project, user, role) in [
        (&project_a, ids[0], "viewer"),
        (&project_b, ids[1], "editor"),
    ] {
        request(
            &admin,
            "POST",
            &server.url(&format!("/api/projects/{project}/members")),
            Some(json!({ "user_id": user, "role": role })),
            200,
        )
        .await;
    }
    let viewer_a = login(&server, "viewer-a@acme.test", ADMIN_PASSWORD).await;
    let editor_b = login(&server, "editor-b@acme.test", ADMIN_PASSWORD).await;
    let outsider = login(&server, "outsider@acme.test", ADMIN_PASSWORD).await;
    let body = json!({ "targeting_key": "u" });

    // A viewer of the project may debug it; a read_only token too.
    assert_eq!(
        evaluate(&viewer_a, &server, &env_a, "secret-launch", body.clone())
            .await
            .status(),
        200
    );
    let token = request(
        &viewer_a,
        "POST",
        &server.url("/api/tokens"),
        Some(json!({ "name": "ci", "scope": "read_only" })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let read_only = bearer_client(&token);
    let r = read_only
        .post(server.url(&format!(
            "/api/environments/{env_a}/flags/secret-launch/evaluate"
        )))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // Members of another project and users in no project cannot — and the
    // answer does not reveal whether the flag exists.
    for (who, client) in [("editor of B", &editor_b), ("outsider", &outsider)] {
        let existing = evaluate(client, &server, &env_a, "secret-launch", body.clone())
            .await
            .status();
        let missing = evaluate(client, &server, &env_a, "no-such-flag", body.clone())
            .await
            .status();
        assert!(existing == 403 || existing == 404, "{who}: {existing}");
        assert_eq!(existing, missing, "{who}: existence must not leak");
    }
}

// ── 0.2.1: narrow loading and the concurrency limit (#75) ──────────────────

/// Builds the store an SDK holds (the full `?v=2` snapshot, segments
/// expanded) so playground answers can be compared with the core's.
async fn sdk_store(server: &Server, sdk_key: &str) -> checkgate_core::store::FlagStore {
    let snap: Value = bearer_client(sdk_key)
        .get(server.url("/flags/snapshot?v=2"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let store = checkgate_core::store::FlagStore::new();
    for flag in snap["flags"].as_array().unwrap() {
        store.upsert_flag(serde_json::from_value(flag.clone()).unwrap());
    }
    store
}

#[tokio::test]
async fn narrow_loading_answers_what_the_whole_environment_answers() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_playground_narrow").await;
    let server = Server::spawn(&db, &env.redis_url, &[]).await;
    let (admin, sdk_key, env_id) = complete_setup(&server).await;
    let flags_url = server.url(&format!("/api/environments/{env_id}/flags"));
    let create = |body: Value| {
        let (admin, url) = (admin.clone(), flags_url.clone());
        async move { request(&admin, "POST", &url, Some(body), 200).await }
    };
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/environments/{env_id}/segments")),
        Some(json!({ "name": "Beta", "key": "beta",
            "rules": [{ "attribute": "tier", "operator": "equals", "values": ["beta"] }] })),
        200,
    )
    .await;
    // A chain deeper than the core's depth guard (c0 → c1 → … → c15), a
    // cycle (a ↔ b), segment rules on prerequisites, a multivariate flag, and
    // unrelated flags the narrow load must not need.
    for i in 0..16 {
        create(json!({ "key": format!("c{i}"), "is_enabled": i != 15 })).await;
    }
    for key in ["a", "b"] {
        create(json!({ "key": key, "is_enabled": true })).await;
    }
    create(
        json!({ "key": "seg-gate", "is_enabled": true, "rollout_percentage": 0,
        "rules": [{ "segment_key": "beta" }] }),
    )
    .await;
    create(json!({
        "key": "mv", "is_enabled": true, "flag_type": "string", "default_value": "off",
        "variants": [ { "value": "x", "weight": 30 }, { "value": "y", "weight": 70 } ],
    }))
    .await;
    create(
        json!({ "key": "top", "is_enabled": true, "rollout_percentage": 50,
        "rules": [{ "segment_key": "beta" }] }),
    )
    .await;
    for i in 0..200 {
        create(json!({ "key": format!("noise-{i}"), "is_enabled": i % 2 == 0 })).await;
    }
    // Prerequisites the write API would refuse (a cycle, a deep chain) are
    // stored directly, as data saved before those checks would be.
    let pool = sqlx::PgPool::connect(&db).await.unwrap();
    let set_prereqs = |key: String, prereqs: Value| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "UPDATE flags SET data = jsonb_set(data, '{prerequisites}', $1), revision = revision \
                 WHERE key = $2",
            )
            .bind(prereqs)
            .bind(key)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    for i in 0..15 {
        set_prereqs(
            format!("c{i}"),
            json!([{ "flag_key": format!("c{}", i + 1) }]),
        )
        .await;
    }
    set_prereqs("a".into(), json!([{ "flag_key": "b" }])).await;
    set_prereqs("b".into(), json!([{ "flag_key": "a" }])).await;
    set_prereqs(
        "top".into(),
        json!([{ "flag_key": "seg-gate" }, { "flag_key": "mv", "required_value": "y" }, { "flag_key": "a" }]),
    )
    .await;

    let store = sdk_store(&server, &sdk_key).await;
    let mut compared = 0;
    for key in [
        "c0", "c3", "c5", "c6", "c14", "a", "b", "top", "seg-gate", "mv", "noise-3",
    ] {
        for (user, attrs) in [
            ("u1", json!({})),
            ("u-beta", json!({ "tier": "beta" })),
            ("u42", json!({ "tier": "x" })),
        ] {
            let r = evaluate(
                &admin,
                &server,
                &env_id,
                key,
                json!({ "targeting_key": user, "attributes": attrs }),
            )
            .await;
            assert_eq!(r.status(), 200, "{key}");
            let got: Value = r.json().await.unwrap();
            let flag = store.get_flag(key).unwrap();
            let ctx = checkgate_core::evaluator::UserContext {
                key: user.into(),
                attributes: serde_json::from_value(attrs.clone()).unwrap(),
            };
            let want =
                serde_json::to_value(checkgate_core::evaluator::explain(&flag, &ctx, &store))
                    .unwrap();
            assert_eq!(got["enabled"], want["enabled"], "{key}/{user}");
            assert_eq!(got["value"], want["value"], "{key}/{user}");
            assert_eq!(got["reason"], want["reason"], "{key}/{user}");
            assert_eq!(
                got["variant"]["index"].as_u64(),
                want["variant_index"].as_u64(),
                "{key}/{user}"
            );
            assert_eq!(
                got["rollout"]["bucket"].as_u64(),
                want["rollout_bucket"].as_u64(),
                "{key}/{user}"
            );
            let mut prereqs = got["prerequisites"].clone();
            for p in prereqs.as_array_mut().unwrap() {
                p.as_object_mut().unwrap().remove("revision");
            }
            // The core omits an empty list when serializing.
            let want_prereqs = if want["prerequisites"].is_null() {
                json!([])
            } else {
                want["prerequisites"].clone()
            };
            assert_eq!(prereqs, want_prereqs, "{key}/{user}");
            compared += 1;
        }
    }
    eprintln!("#75 narrow vs full-environment explain: {compared} evaluations identical");
}

#[tokio::test]
async fn a_saturated_playground_refuses_at_once_and_spares_sdk_reads() {
    let Some(env) = test_env() else { return };
    let db = env.fresh_database("cg_playground_limit").await;
    let server = Server::spawn(
        &db,
        &env.redis_url,
        &[
            ("PLAYGROUND_MAX_CONCURRENT", Some("1")),
            ("METRICS_ADDR", Some("127.0.0.1:0")),
            ("RATE_LIMIT_API_PER_MINUTE", Some("0")),
        ],
    )
    .await;
    let (admin, sdk_key, env_id) = complete_setup(&server).await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/environments/{env_id}/flags")),
        Some(json!({ "key": "held", "is_enabled": true })),
        200,
    )
    .await;
    // Hold the only permit: a lock on `segments` stalls the playground's
    // read after it took the permit (flags are read first, so the snapshot
    // path, which reads both in one statement, is stalled too — it is
    // checked after the lock is released).
    let pool = sqlx::PgPool::connect(&db).await.unwrap();
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE segments IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    // The held request reads `segments` only if the flag has segment rules;
    // give it one so it blocks there.
    sqlx::query("UPDATE flags SET data = jsonb_set(data, '{rules}', '[{\"segment_key\":\"s\"}]') WHERE key = 'held'")
        .execute(&pool)
        .await
        .unwrap();
    let held = {
        let (admin, url) = (
            admin.clone(),
            server.url(&format!("/api/environments/{env_id}/flags/held/evaluate")),
        );
        tokio::spawn(async move {
            admin
                .post(url)
                .header("X-Checkgate-Request", "true")
                .json(&json!({ "targeting_key": "u" }))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let started = std::time::Instant::now();
    let refused = evaluate(
        &admin,
        &server,
        &env_id,
        "held",
        json!({ "targeting_key": "v" }),
    )
    .await;
    let refused_in = started.elapsed();
    assert_eq!(refused.status(), 503);
    assert_eq!(refused.headers()["retry-after"], "1");
    assert!(
        refused_in < std::time::Duration::from_secs(1),
        "refused at once, not queued: {refused_in:?}"
    );
    lock.rollback().await.unwrap();
    assert_eq!(held.await.unwrap(), 200, "the held evaluation completes");
    let after = evaluate(
        &admin,
        &server,
        &env_id,
        "held",
        json!({ "targeting_key": "w" }),
    )
    .await;
    assert_eq!(after.status(), 200, "the permit is released");
    let snap = bearer_client(&sdk_key)
        .get(server.url("/flags/snapshot?v=2"))
        .send()
        .await
        .unwrap();
    assert_eq!(snap.status(), 200);
    let metrics = reqwest::get(format!("http://{}/metrics", server.metrics_addr()))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics.contains("checkgate_playground_evaluations_total{outcome=\"rejected\"} 1"),
        "{}",
        metrics
            .lines()
            .filter(|l| l.contains("playground"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(metrics.contains("checkgate_playground_in_flight 0"));
    eprintln!("#75 saturated playground refused in {refused_in:?}");
}
