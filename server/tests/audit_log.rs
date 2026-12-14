#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Enterprise audit logging (v0.3.0 M6), against a real server.
//!
//! - **Coverage.** [`COVERAGE`] names, for every mutating route the server
//!   has, the audit action it writes, or why it writes none. It is checked
//!   against the routes in the source and the action catalog (no
//!   database), and [`every_audited_route_writes_its_event`] calls each
//!   route and finds its event. Events written by a provider round trip are
//!   checked by the named OpenID Connect test instead.
//! - **Atomicity.** A change whose audit write fails is rolled back.
//! - **Access.** Workspace events: administrators only. Project events:
//!   `audit.read` in that project through the permission engine; no event
//!   of another project, by search, id or export; other people's client
//!   details withheld from non-administrators.
//! - **Privacy.** No password, token, SDK key, client secret, webhook URL
//!   path or link code reaches `audit_events` or an export; CSV cells are
//!   defused against formula injection.
//! - **Pagination and export** bounds; **retention** in batches, on one
//!   instance at a time, without changing any authorization; attribution
//!   after renaming and deletion; service-account incident response;
//!   administrator bootstrap lifecycle.

mod common;

use common::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

// ---------------------------------------------------------------------------
// Coverage table (no database needed)
// ---------------------------------------------------------------------------

/// What a mutating route leaves in `audit_events`.
#[derive(Debug, Clone, Copy)]
enum Cover {
    /// Each successful call writes (at least) these actions; checked by
    /// [`every_audited_route_writes_its_event`].
    Event(&'static [&'static str]),
    /// The route starts a round trip with an identity provider; the event
    /// is written when it completes, and the named test asserts it:
    /// `(test file, test function, actions)`.
    Elsewhere(&'static str, &'static str, &'static [&'static str]),
    /// No event, and why.
    Exempt(&'static str),
}

use Cover::{Elsewhere, Event, Exempt};

const PROVIDER_ROUND_TRIP: &str =
    "starts a provider round trip; nothing is written until it completes";

/// Every mutating route (`METHOD`, path as routed), as found by
/// `common::routes::scan_routes`.
const COVERAGE: &[(&str, &str, Cover)] = &[
    // Sign-in and first run.
    ("POST", "/login", Event(&["auth.login"])),
    ("POST", "/logout", Event(&["auth.logout"])),
    ("POST", "/setup/complete", Event(&["auth.setup"])),
    (
        "POST",
        "/sso-invite/start",
        Elsewhere(
            "oidc_m2.rs",
            "enforcement_end_to_end",
            &["auth.sso.invite.redeem"],
        ),
    ),
    // My account.
    (
        "DELETE",
        "/account/sessions/{id}",
        Event(&["auth.session.revoke"]),
    ),
    (
        "POST",
        "/account/sessions/revoke-all",
        Event(&["auth.sessions.revoke_all"]),
    ),
    (
        "POST",
        "/account/password",
        Event(&["auth.password.change"]),
    ),
    (
        "POST",
        "/account/identities/link",
        Elsewhere("oidc.rs", "sign_in_after_explicit_link", &["auth.sso.link"]),
    ),
    (
        "DELETE",
        "/account/identities/{id}",
        Event(&["auth.sso.unlink"]),
    ),
    (
        "POST",
        "/account/reauthenticate",
        Event(&["auth.reauthenticate"]),
    ),
    (
        "POST",
        "/account/reauthenticate/sso",
        Exempt(PROVIDER_ROUND_TRIP),
    ),
    ("POST", "/tokens", Event(&["token.create"])),
    ("DELETE", "/tokens/{id}", Event(&["token.revoke"])),
    // Accounts and administrators.
    ("POST", "/users", Event(&["admin.user.create"])),
    ("DELETE", "/users/{id}", Event(&["admin.user.delete"])),
    ("PATCH", "/users/{id}", Event(&["admin.user.role.update"])),
    (
        "POST",
        "/users/{id}/disable",
        Event(&["admin.user.disable"]),
    ),
    ("POST", "/users/{id}/enable", Event(&["admin.user.enable"])),
    (
        "DELETE",
        "/users/{id}/sessions",
        Event(&["admin.user.sessions.revoke"]),
    ),
    (
        "DELETE",
        "/users/{id}/sessions/{session_id}",
        Event(&["admin.user.sessions.revoke"]),
    ),
    (
        "DELETE",
        "/users/{id}/tokens",
        Event(&["admin.user.token.revoke"]),
    ),
    (
        "DELETE",
        "/users/{id}/tokens/{token_id}",
        Event(&["admin.user.token.revoke"]),
    ),
    (
        "PUT",
        "/users/{id}/emergency-access",
        Event(&["admin.admin_grant.request"]),
    ),
    (
        "POST",
        "/users/{id}/sso-invites",
        Event(&["admin.sso.invite.create"]),
    ),
    (
        "DELETE",
        "/users/{id}/external-groups",
        Event(&["admin.user.external_groups.clear"]),
    ),
    (
        "POST",
        "/admin-grant-requests/{id}/approve",
        Event(&["admin.admin_grant.approve"]),
    ),
    (
        "POST",
        "/admin-grant-requests/{id}/reject",
        Event(&["admin.admin_grant.reject"]),
    ),
    (
        "POST",
        "/sso-recovery-requests/{id}/approve",
        Event(&["admin.sso_recovery.approve"]),
    ),
    (
        "POST",
        "/sso-recovery-requests/{id}/reject",
        Event(&["admin.sso_recovery.reject"]),
    ),
    // Identity providers and single sign-on.
    ("POST", "/identity-providers", Event(&["admin.idp.create"])),
    (
        "PATCH",
        "/identity-providers/{id}",
        Event(&["admin.idp.update"]),
    ),
    (
        "DELETE",
        "/identity-providers/{id}",
        Event(&["admin.idp.delete"]),
    ),
    (
        "POST",
        "/identity-providers/{id}/test",
        Event(&["admin.idp.test"]),
    ),
    (
        "POST",
        "/identity-providers/{id}/test-sign-in",
        Elsewhere(
            "oidc_m2.rs",
            "enforcement_end_to_end",
            &["admin.idp.test_sign_in"],
        ),
    ),
    (
        "PUT",
        "/identity-providers/{id}/provisioning",
        Event(&["admin.idp.provisioning.update"]),
    ),
    (
        "POST",
        "/identity-providers/{id}/group-mappings",
        Event(&["admin.idp.group_mapping.create"]),
    ),
    (
        "DELETE",
        "/identity-providers/{id}/group-mappings/{mapping_id}",
        Event(&["admin.idp.group_mapping.delete"]),
    ),
    ("PUT", "/sso/policy", Event(&["admin.sso.policy.update"])),
    // Roles and groups.
    ("POST", "/roles", Event(&["admin.role.create"])),
    ("PATCH", "/roles/{id}", Event(&["admin.role.update"])),
    ("DELETE", "/roles/{id}", Event(&["admin.role.delete"])),
    (
        "POST",
        "/roles/{id}/duplicate",
        Event(&["admin.role.create"]),
    ),
    ("POST", "/groups", Event(&["admin.group.create"])),
    ("PATCH", "/groups/{id}", Event(&["admin.group.update"])),
    ("DELETE", "/groups/{id}", Event(&["admin.group.delete"])),
    (
        "POST",
        "/groups/{id}/members",
        Event(&["admin.group.member.add"]),
    ),
    (
        "DELETE",
        "/groups/{id}/members/{user_id}",
        Event(&["admin.group.member.remove"]),
    ),
    // Service accounts.
    (
        "POST",
        "/service-accounts",
        Event(&["admin.service_account.create"]),
    ),
    (
        "PATCH",
        "/service-accounts/{id}",
        Event(&["admin.service_account.update"]),
    ),
    (
        "DELETE",
        "/service-accounts/{id}",
        Event(&["admin.service_account.delete"]),
    ),
    (
        "POST",
        "/service-accounts/{id}/disable",
        Event(&["admin.service_account.disable"]),
    ),
    (
        "POST",
        "/service-accounts/{id}/enable",
        Event(&["admin.service_account.enable"]),
    ),
    (
        "PUT",
        "/service-accounts/{id}/projects/{project_id}",
        Event(&["admin.service_account.grant.set"]),
    ),
    (
        "DELETE",
        "/service-accounts/{id}/projects/{project_id}",
        Event(&["admin.service_account.grant.remove"]),
    ),
    (
        "POST",
        "/service-accounts/{id}/tokens",
        Event(&["admin.service_account.token.create"]),
    ),
    (
        "DELETE",
        "/service-accounts/{id}/tokens",
        Event(&["admin.service_account.token.revoke"]),
    ),
    (
        "DELETE",
        "/service-accounts/{id}/tokens/{token_id}",
        Event(&["admin.service_account.token.revoke"]),
    ),
    (
        "POST",
        "/service-accounts/{id}/tokens/{token_id}/rotate",
        Event(&["admin.service_account.token.rotate"]),
    ),
    // Projects, members, environments, SDK keys.
    ("POST", "/projects", Event(&["project.create"])),
    ("PATCH", "/projects/{id}", Event(&["project.rename"])),
    ("DELETE", "/projects/{id}", Event(&["project.delete"])),
    (
        "POST",
        "/projects/{id}/members",
        Event(&["project.member.add"]),
    ),
    (
        "PATCH",
        "/projects/{id}/members/{user_id}",
        Event(&["project.member.update"]),
    ),
    (
        "DELETE",
        "/projects/{id}/members/{user_id}",
        Event(&["project.member.remove"]),
    ),
    (
        "PUT",
        "/projects/{id}/groups/{group_id}",
        Event(&["project.group_grant.set"]),
    ),
    (
        "DELETE",
        "/projects/{id}/groups/{group_id}",
        Event(&["project.group_grant.remove"]),
    ),
    (
        "POST",
        "/projects/{project_id}/environments",
        Event(&["env.create"]),
    ),
    (
        "DELETE",
        "/projects/{project_id}/environments/{env_id}",
        Event(&["env.delete"]),
    ),
    (
        "POST",
        "/projects/{project_id}/environments/{env_id}/default",
        Event(&["env.default"]),
    ),
    (
        "POST",
        "/projects/{project_id}/environments/{env_id}/require-approval",
        Event(&["env.policy.update"]),
    ),
    (
        "POST",
        "/projects/{project_id}/environments/{env_id}/protected",
        Event(&["env.policy.update"]),
    ),
    (
        "POST",
        "/projects/{project_id}/keys",
        Event(&["sdk_key.create"]),
    ),
    (
        "DELETE",
        "/projects/{project_id}/keys/{id}",
        Event(&["sdk_key.revoke"]),
    ),
    // Flags and what changes them.
    (
        "POST",
        "/environments/{env_id}/flags",
        Event(&["flag.create"]),
    ),
    (
        "PATCH",
        "/environments/{env_id}/flags/{key}",
        Event(&["flag.update"]),
    ),
    (
        "DELETE",
        "/environments/{env_id}/flags/{key}",
        Event(&["flag.delete"]),
    ),
    (
        "POST",
        "/environments/{env_id}/flags/{key}/promote",
        Event(&["flag.promote"]),
    ),
    (
        "POST",
        "/environments/{env_id}/flags/{key}/archive",
        Event(&["flag.archive"]),
    ),
    (
        "POST",
        "/environments/{env_id}/flags/{key}/unarchive",
        Event(&["flag.unarchive"]),
    ),
    (
        "POST",
        "/environments/{env_id}/flags/{key}/scheduled-changes",
        Event(&["schedule.create"]),
    ),
    (
        "DELETE",
        "/environments/{env_id}/scheduled-changes/{id}",
        Event(&["schedule.delete"]),
    ),
    (
        "POST",
        "/environments/{env_id}/change-requests/{id}/approve",
        Event(&["change_request.approve", "flag.update"]),
    ),
    (
        "POST",
        "/environments/{env_id}/change-requests/{id}/reject",
        Event(&["change_request.reject"]),
    ),
    (
        "DELETE",
        "/environments/{env_id}/change-requests/{id}",
        Event(&["change_request.cancel"]),
    ),
    (
        "POST",
        "/environments/{env_id}/segments",
        Event(&["segment.create"]),
    ),
    (
        "PATCH",
        "/environments/{env_id}/segments/{key}",
        Event(&["segment.update"]),
    ),
    (
        "DELETE",
        "/environments/{env_id}/segments/{key}",
        Event(&["segment.delete"]),
    ),
    (
        "POST",
        "/environments/{env_id}/experiments",
        Event(&["experiment.create"]),
    ),
    (
        "PATCH",
        "/environments/{env_id}/experiments/{key}",
        Event(&["experiment.update"]),
    ),
    (
        "DELETE",
        "/environments/{env_id}/experiments/{key}",
        Event(&["experiment.delete"]),
    ),
    // Webhooks and chat integrations.
    (
        "POST",
        "/environments/{env_id}/webhooks",
        Event(&["webhook.create"]),
    ),
    (
        "PATCH",
        "/environments/{env_id}/webhooks/{id}",
        Event(&["webhook.update"]),
    ),
    (
        "DELETE",
        "/environments/{env_id}/webhooks/{id}",
        Event(&["webhook.delete"]),
    ),
    (
        "POST",
        "/environments/{env_id}/integrations",
        Event(&["integration.create"]),
    ),
    (
        "PATCH",
        "/environments/{env_id}/integrations/{id}",
        Event(&["integration.update"]),
    ),
    (
        "DELETE",
        "/environments/{env_id}/integrations/{id}",
        Event(&["integration.delete"]),
    ),
    (
        "POST",
        "/environments/{env_id}/integrations/{id}/test",
        Event(&["integration.test"]),
    ),
    ("PUT", "/audit/settings", Event(&["audit.retention.update"])),
    // Data, not configuration or access.
    (
        "POST",
        "/environments/{env_id}/impressions",
        Exempt("SDK analytics ingestion: evaluation data, not a change of configuration or access"),
    ),
    (
        "POST",
        "/environments/{env_id}/events",
        Exempt("SDK goal-event ingestion: analytics data, not a change of configuration or access"),
    ),
    (
        "POST",
        "/environments/{env_id}/flags/{key}/evaluate",
        Exempt("the playground evaluates a flag and changes nothing"),
    ),
];

/// Actions written by something other than a mutating route of their own,
/// and where.
const NOT_ROUTED: &[(&str, &str)] = &[
    (
        "auth.sso.login",
        "GET /api/auth/oidc/{slug}/callback (oidc.rs)",
    ),
    (
        "auth.sso.link",
        "GET /api/auth/oidc/{slug}/callback (oidc.rs)",
    ),
    (
        "auth.sso.invite.redeem",
        "GET /api/auth/oidc/{slug}/callback (oidc_m2.rs)",
    ),
    ("auth.sso.group_sync", "sign-in (oidc_groups.rs)"),
    ("auth.sso.provision", "sign-in (oidc_groups.rs)"),
    (
        "auth.sso.recovery_override",
        "startup with CHECKGATE_SSO_RECOVERY (oidc_m2.rs)",
    ),
    (
        "admin.admin_grant.bootstrap_rearm",
        "startup with CHECKGATE_ADMIN_BOOTSTRAP_REARM (audit_log.rs)",
    ),
    (
        "admin.idp.test_sign_in",
        "GET /api/auth/oidc/{slug}/callback (oidc_m2.rs)",
    ),
    (
        "admin.sso_recovery.request",
        "POST /api/users/{id}/sso-invites for an administrator",
    ),
    (
        "admin.user.emergency_access",
        "an approved administrator grant",
    ),
    (
        "admin.admin_grant.bootstrap",
        "CHECKGATE_ADMIN_BOOTSTRAP=allow (credential_lifecycle.rs)",
    ),
    (
        "change_request.create",
        "POST/PATCH of a flag in an approval environment",
    ),
    ("audit.export", "GET /api/audit/export"),
    (
        "audit.search",
        "GET /api/audit/events and /events/{id}, refused",
    ),
    ("audit.retention.purge", "the retention pass (system)"),
];

/// The action catalog, read from the server's source.
fn catalog() -> BTreeSet<String> {
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/audit_events.rs"),
    )
    .unwrap();
    let start = src.find("actions! {").expect("catalog macro");
    let body = &src[start..src[start..].find("\n}\n").unwrap() + start];
    body.lines()
        .filter_map(|l| {
            let (_, rest) = l.split_once("=> \"")?;
            Some(rest.split('"').next()?.to_string())
        })
        .collect()
}

fn mutating_routes() -> BTreeSet<(String, String)> {
    // `rate_limit.rs` unit tests build throwaway routers.
    common::routes::scan_routes()
        .into_iter()
        .filter(|(m, _, f)| m != "GET" && f != "rate_limit.rs")
        .map(|(m, p, _)| (m, p))
        .collect()
}

#[test]
fn every_mutating_route_is_audited_or_exempt() {
    let routes = mutating_routes();
    let table: BTreeSet<(String, String)> = COVERAGE
        .iter()
        .map(|(m, p, _)| ((*m).to_string(), (*p).to_string()))
        .collect();
    assert_eq!(table.len(), COVERAGE.len(), "duplicate COVERAGE rows");
    let missing: Vec<_> = routes.difference(&table).collect();
    let stale: Vec<_> = table.difference(&routes).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "audit coverage table out of date.\n  routes without a row (say which event they write, or why none): {missing:?}\n  rows without a route: {stale:?}"
    );
    assert!(
        routes.len() >= 95,
        "scanner found only {} mutating routes",
        routes.len()
    );
}

#[test]
fn every_action_is_written_somewhere_and_every_named_action_exists() {
    let catalog = catalog();
    assert!(
        catalog.len() >= 100,
        "catalog parse found {}",
        catalog.len()
    );
    let mut named: BTreeSet<&str> = BTreeSet::new();
    for (m, p, cover) in COVERAGE {
        let actions: &[&str] = match cover {
            Event(a) | Elsewhere(_, _, a) => a,
            Exempt(why) => {
                assert!(why.len() > 20, "{m} {p}: say why it writes no event");
                &[]
            }
        };
        for a in actions {
            assert!(catalog.contains(*a), "{m} {p}: {a} is not in the catalog");
            named.insert(a);
        }
        if let Elsewhere(file, test, actions) = cover {
            let text = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests")
                    .join(file),
            )
            .unwrap();
            assert!(
                text.contains(&format!("async fn {test}(")),
                "{file} has no {test}"
            );
            for a in *actions {
                assert!(
                    text.contains(&format!("\"{a}\"")),
                    "{file} never checks {a}"
                );
            }
        }
    }
    for (a, _) in NOT_ROUTED {
        assert!(catalog.contains(*a), "{a} is not in the catalog");
        named.insert(a);
    }
    let unaccounted: Vec<_> = catalog
        .iter()
        .filter(|a| !named.contains(a.as_str()))
        .collect();
    assert!(
        unaccounted.is_empty(),
        "catalog actions no route or NOT_ROUTED entry writes: {unaccounted:?}"
    );
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

const PASSWORD: &str = "a-long-password-1";

struct Fx {
    server: Server,
    db: sqlx::PgPool,
    db_url: String,
    redis_url: String,
    admin: reqwest::Client,
    /// A second, tenured administrator (approves two-person requests).
    admin2: reqwest::Client,
    project: String,
    /// Production (seeded): approval required in some tests.
    prod: String,
    /// Staging: no approval, not protected.
    env: String,
    other_project: String,
    other_env: String,
}

impl Fx {
    fn url(&self, path: &str) -> String {
        self.server.url(path)
    }

    async fn new(name: &str, extra: &[(&str, Option<&str>)]) -> Option<Self> {
        let env = test_env()?;
        let db_url = env.fresh_database(name).await;
        let mut vars: Vec<(&str, Option<&str>)> = vec![
            ("RATE_LIMIT_AUTH_PER_MINUTE", Some("0")),
            ("RATE_LIMIT_API_PER_MINUTE", Some("0")),
            ("CHECKGATE_PUBLIC_URL", Some("https://checkgate.test")),
        ];
        vars.extend_from_slice(extra);
        let server = Server::spawn(&db_url, &env.redis_url, &vars).await;
        let (admin, _, prod) = complete_setup(&server).await;
        let db = sqlx::PgPool::connect(&db_url).await.unwrap();
        let project =
            request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
                .as_str()
                .unwrap()
                .to_string();
        let env_id = request(
            &admin,
            "POST",
            &server.url(&format!("/api/projects/{project}/environments")),
            Some(json!({ "name": "Audit staging", "slug": "audit-staging" })),
            200,
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let other_project = request(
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
        let other_env = request(
            &admin,
            "POST",
            &server.url(&format!("/api/projects/{other_project}/environments")),
            Some(json!({ "name": "Other env", "slug": "other-env" })),
            200,
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let admin2_id = request(
            &admin,
            "POST",
            &server.url("/api/users"),
            Some(json!({ "name": "Second", "email": "second@acme.test",
                         "role": "viewer", "password": PASSWORD })),
            200,
        )
        .await["id"]
            .as_i64()
            .unwrap();
        grant_admin(&db_url, admin2_id).await;
        let admin2 = login(&server, "second@acme.test", PASSWORD).await;
        Some(Self {
            server,
            db,
            db_url,
            redis_url: env.redis_url,
            admin,
            admin2,
            project,
            prod,
            env: env_id,
            other_project,
            other_env,
        })
    }

    async fn user(&self, email: &str) -> i64 {
        request(
            &self.admin,
            "POST",
            &self.url("/api/users"),
            Some(json!({ "name": "U", "email": email, "role": "viewer", "password": PASSWORD })),
            200,
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }

    async fn member(&self, project: &str, user: i64, role: Value) {
        let mut body = json!({ "user_id": user });
        if let (Value::Object(b), Value::Object(r)) = (&mut body, role) {
            b.extend(r);
        }
        let r = self
            .admin
            .post(self.url(&format!("/api/projects/{project}/members")))
            .header("X-Checkgate-Request", "true")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    }

    async fn mark(&self) -> i64 {
        sqlx::query_scalar("SELECT COALESCE(max(id), 0) FROM audit_events")
            .fetch_one(&self.db)
            .await
            .unwrap()
    }

    /// `(action, outcome)` of events after `mark`, in order.
    async fn since(&self, mark: i64) -> Vec<(String, String)> {
        sqlx::query_as("SELECT action, outcome FROM audit_events WHERE id > $1 ORDER BY id")
            .bind(mark)
            .fetch_all(&self.db)
            .await
            .unwrap()
    }

    async fn flag(&self, env: &str, key: &str) {
        request(
            &self.admin,
            "POST",
            &self.url(&format!("/api/environments/{env}/flags")),
            Some(json!({ "key": key, "is_enabled": false, "rollout_percentage": 0, "rules": [] })),
            200,
        )
        .await;
    }
}

fn id_of(v: &Value) -> String {
    match &v["id"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => panic!("no id in {v} ({other})"),
    }
}

/// Calls routes and checks each writes its [`COVERAGE`] actions.
struct Probe<'a> {
    fx: &'a Fx,
    exercised: BTreeSet<(String, String)>,
}

impl Probe<'_> {
    /// Sends `method path` (`route` is its [`COVERAGE`] row) and asserts the
    /// status and that every expected action appears among the new events.
    async fn call(
        &mut self,
        client: &reqwest::Client,
        (method, route): (&str, &str),
        path: &str,
        body: Option<Value>,
        status: u16,
    ) -> Value {
        let expected = COVERAGE
            .iter()
            .find(|(m, p, _)| *m == method && *p == route)
            .unwrap_or_else(|| panic!("{method} {route} has no COVERAGE row"));
        let Event(actions) = expected.2 else {
            panic!("{method} {route} is not an Event row");
        };
        let mark = self.fx.mark().await;
        let out = request(client, method, &self.fx.url(path), body, status).await;
        let got = self.fx.since(mark).await;
        for a in actions {
            assert!(
                got.iter().any(|(action, _)| action == a),
                "{method} {route}: expected {a}, got {got:?}"
            );
        }
        // A successful change is a `success` event (a connection test and a
        // test message may fail to reach their target: `failure`).
        if !matches!(*actions, ["admin.idp.test"] | ["integration.test"]) {
            assert!(
                got.iter()
                    .filter(|(a, _)| actions.contains(&a.as_str()))
                    .all(|(_, o)| o == "success"),
                "{method} {route}: {got:?}"
            );
        }
        self.exercised
            .insert((method.to_string(), route.to_string()));
        out
    }
}

// ---------------------------------------------------------------------------
// Coverage against a real server
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_audited_route_writes_its_event() {
    let Some(fx) = Fx::new("cg_audit_coverage", &[]).await else {
        return;
    };
    let mut p = Probe {
        fx: &fx,
        exercised: BTreeSet::new(),
    };
    let a = fx.admin.clone();
    let (proj, env, prod) = (fx.project.clone(), fx.env.clone(), fx.prod.clone());

    // --- Sign-in, account ----------------------------------------------------
    let anon = session_client();
    p.call(
        &anon,
        ("POST", "/login"),
        "/api/auth/login",
        Some(json!({ "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD })),
        200,
    )
    .await;
    p.call(&anon, ("POST", "/logout"), "/api/auth/logout", None, 204)
        .await;
    let me = login(&fx.server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    p.call(
        &me,
        ("POST", "/account/reauthenticate"),
        "/api/account/reauthenticate",
        Some(json!({ "password": ADMIN_PASSWORD })),
        204,
    )
    .await;
    let other = login(&fx.server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let sessions = request(&other, "GET", &fx.url("/api/account/sessions"), None, 200).await;
    let not_current = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["current"] == json!(false))
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    p.call(
        &other,
        ("DELETE", "/account/sessions/{id}"),
        &format!("/api/account/sessions/{not_current}"),
        None,
        204,
    )
    .await;
    let tok = p
        .call(
            &a,
            ("POST", "/tokens"),
            "/api/tokens",
            Some(json!({ "name": "audit", "scope": "read_only" })),
            200,
        )
        .await;
    p.call(
        &a,
        ("DELETE", "/tokens/{id}"),
        &format!("/api/tokens/{}", id_of(&tok)),
        None,
        204,
    )
    .await;

    // A person with an identity to unlink (written directly: linking needs
    // a provider round trip, oidc.rs).
    let idp = request(
        &a,
        "POST",
        &fx.url("/api/identity-providers"),
        Some(json!({ "slug": "corp", "display_name": "Corp",
                     "issuer": "https://127.0.0.1:9/corp", "client_id": "c",
                     "groups_claim": "groups" })),
        201,
    )
    .await;
    let idp_id = id_of(&idp);
    let pat = fx.user("pat@acme.test").await;
    let identity: i64 = sqlx::query_scalar(
        "INSERT INTO user_identities (user_id, provider_id, issuer, subject) \
         VALUES ($1, $2::bigint, 'https://127.0.0.1:9/corp', 'pat') RETURNING id",
    )
    .bind(pat)
    .bind(&idp_id)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    let pat_client = login(&fx.server, "pat@acme.test", PASSWORD).await;
    request(
        &pat_client,
        "POST",
        &fx.url("/api/account/reauthenticate"),
        Some(json!({ "password": PASSWORD })),
        204,
    )
    .await;
    p.call(
        &pat_client,
        ("DELETE", "/account/identities/{id}"),
        &format!("/api/account/identities/{identity}"),
        None,
        204,
    )
    .await;
    let pat_fresh = login(&fx.server, "pat@acme.test", PASSWORD).await;
    p.call(
        &pat_fresh,
        ("POST", "/account/password"),
        "/api/account/password",
        Some(json!({ "current_password": PASSWORD, "new_password": "another-password-2" })),
        200,
    )
    .await;
    let pat_again = login(&fx.server, "pat@acme.test", "another-password-2").await;
    p.call(
        &pat_again,
        ("POST", "/account/sessions/revoke-all"),
        "/api/account/sessions/revoke-all",
        None,
        200,
    )
    .await;

    // --- Accounts ------------------------------------------------------------
    let made = p
        .call(
            &a,
            ("POST", "/users"),
            "/api/users",
            Some(json!({ "name": "N", "email": "n@acme.test", "role": "viewer", "password": PASSWORD })),
            200,
        )
        .await;
    let n = made["id"].as_i64().unwrap();
    p.call(
        &a,
        ("PATCH", "/users/{id}"),
        &format!("/api/users/{n}"),
        Some(json!({ "role": "editor" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("POST", "/users/{id}/disable"),
        &format!("/api/users/{n}/disable"),
        Some(json!({})),
        200,
    )
    .await;
    p.call(
        &a,
        ("POST", "/users/{id}/enable"),
        &format!("/api/users/{n}/enable"),
        Some(json!({})),
        200,
    )
    .await;
    let n_client = login(&fx.server, "n@acme.test", PASSWORD).await;
    p.call(
        &a,
        ("DELETE", "/users/{id}/sessions"),
        &format!("/api/users/{n}/sessions"),
        None,
        200,
    )
    .await;
    drop(n_client);
    login(&fx.server, "n@acme.test", PASSWORD).await;
    let listed = request(
        &a,
        "GET",
        &fx.url(&format!("/api/users/{n}/sessions")),
        None,
        200,
    )
    .await;
    let sid = listed.as_array().unwrap()[0]["id"].as_i64().unwrap();
    p.call(
        &a,
        ("DELETE", "/users/{id}/sessions/{session_id}"),
        &format!("/api/users/{n}/sessions/{sid}"),
        None,
        204,
    )
    .await;
    let n_client = login(&fx.server, "n@acme.test", PASSWORD).await;
    let t1 = request(
        &n_client,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "x", "scope": "read_only" })),
        200,
    )
    .await;
    request(
        &n_client,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "y", "scope": "read_only" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/users/{id}/tokens/{token_id}"),
        &format!("/api/users/{n}/tokens/{}", id_of(&t1)),
        None,
        204,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/users/{id}/tokens"),
        &format!("/api/users/{n}/tokens"),
        None,
        204,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/users/{id}/external-groups"),
        &format!("/api/users/{n}/external-groups"),
        None,
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/users/{id}"),
        &format!("/api/users/{n}"),
        None,
        204,
    )
    .await;

    // Two-person administrator grants: a promotion asked by one
    // administrator, approved by another; then emergency access for the new
    // administrator, asked and rejected the same way.
    let cy = fx.user("cy@acme.test").await;
    let req = request(
        &a,
        "PATCH",
        &fx.url(&format!("/api/users/{cy}")),
        Some(json!({ "role": "admin" })),
        202,
    )
    .await;
    let grant = req["admin_grant_request"]["id"].as_i64().unwrap();
    p.call(
        &fx.admin2,
        ("POST", "/admin-grant-requests/{id}/approve"),
        &format!("/api/admin-grant-requests/{grant}/approve"),
        None,
        204,
    )
    .await;
    let req = p
        .call(
            &a,
            ("PUT", "/users/{id}/emergency-access"),
            &format!("/api/users/{cy}/emergency-access"),
            Some(json!({ "enabled": true })),
            202,
        )
        .await;
    let grant = req["admin_grant_request"]["id"].as_i64().unwrap();
    p.call(
        &fx.admin2,
        ("POST", "/admin-grant-requests/{id}/reject"),
        &format!("/api/admin-grant-requests/{grant}/reject"),
        None,
        204,
    )
    .await;
    // Sign-in invites; for an administrator, a recovery request.
    let inv = fx.user("inv@acme.test").await;
    p.call(
        &a,
        ("POST", "/users/{id}/sso-invites"),
        &format!("/api/users/{inv}/sso-invites"),
        None,
        201,
    )
    .await;
    let rec = request(
        &a,
        "POST",
        &fx.url(&format!("/api/users/{cy}/sso-invites")),
        None,
        202,
    )
    .await;
    p.call(
        &fx.admin2,
        ("POST", "/sso-recovery-requests/{id}/reject"),
        &format!("/api/sso-recovery-requests/{}/reject", rec["request_id"]),
        None,
        204,
    )
    .await;
    let rec = request(
        &a,
        "POST",
        &fx.url(&format!("/api/users/{cy}/sso-invites")),
        None,
        202,
    )
    .await;
    p.call(
        &fx.admin2,
        ("POST", "/sso-recovery-requests/{id}/approve"),
        &format!("/api/sso-recovery-requests/{}/approve", rec["request_id"]),
        None,
        204,
    )
    .await;

    // --- Identity providers --------------------------------------------------
    let made = p
        .call(
            &a,
            ("POST", "/identity-providers"),
            "/api/identity-providers",
            Some(json!({ "slug": "second", "display_name": "Second",
                         "issuer": "https://127.0.0.1:9/second", "client_id": "c" })),
            201,
        )
        .await;
    let second = id_of(&made);
    p.call(
        &a,
        ("PATCH", "/identity-providers/{id}"),
        &format!("/api/identity-providers/{second}"),
        Some(json!({ "display_name": "Renamed" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("POST", "/identity-providers/{id}/test"),
        &format!("/api/identity-providers/{second}/test"),
        None,
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/identity-providers/{id}"),
        &format!("/api/identity-providers/{second}"),
        None,
        204,
    )
    .await;
    p.call(
        &a,
        ("PUT", "/identity-providers/{id}/provisioning"),
        &format!("/api/identity-providers/{idp_id}/provisioning"),
        Some(json!({ "jit_mode": "off", "group_grant_hours": 12 })),
        200,
    )
    .await;
    let group = request(
        &a,
        "POST",
        &fx.url("/api/groups"),
        Some(json!({ "name": "Mapped" })),
        201,
    )
    .await;
    let mapping = p
        .call(
            &a,
            ("POST", "/identity-providers/{id}/group-mappings"),
            &format!("/api/identity-providers/{idp_id}/group-mappings"),
            Some(json!({ "claim": "groups", "value": "/eng", "group_id": group["id"] })),
            201,
        )
        .await;
    p.call(
        &a,
        (
            "DELETE",
            "/identity-providers/{id}/group-mappings/{mapping_id}",
        ),
        &format!(
            "/api/identity-providers/{idp_id}/group-mappings/{}",
            id_of(&mapping)
        ),
        None,
        204,
    )
    .await;
    p.call(
        &a,
        ("PUT", "/sso/policy"),
        "/api/sso/policy",
        Some(json!({ "pat_idle_days": 45 })),
        200,
    )
    .await;

    // --- Roles and groups ----------------------------------------------------
    let role = p
        .call(
            &a,
            ("POST", "/roles"),
            "/api/roles",
            Some(json!({ "name": "Flagger", "permissions": ["flag.write"] })),
            201,
        )
        .await;
    let role_id = id_of(&role);
    p.call(
        &a,
        ("PATCH", "/roles/{id}"),
        &format!("/api/roles/{role_id}"),
        Some(json!({ "description": "x" })),
        200,
    )
    .await;
    let copy = p
        .call(
            &a,
            ("POST", "/roles/{id}/duplicate"),
            &format!("/api/roles/{role_id}/duplicate"),
            Some(json!({ "name": "Flagger copy" })),
            201,
        )
        .await;
    p.call(
        &a,
        ("DELETE", "/roles/{id}"),
        &format!("/api/roles/{}", id_of(&copy)),
        None,
        204,
    )
    .await;
    let g = p
        .call(
            &a,
            ("POST", "/groups"),
            "/api/groups",
            Some(json!({ "name": "Eng" })),
            201,
        )
        .await;
    let gid = id_of(&g);
    p.call(
        &a,
        ("PATCH", "/groups/{id}"),
        &format!("/api/groups/{gid}"),
        Some(json!({ "description": "d" })),
        204,
    )
    .await;
    let gm = fx.user("gm@acme.test").await;
    p.call(
        &a,
        ("POST", "/groups/{id}/members"),
        &format!("/api/groups/{gid}/members"),
        Some(json!({ "user_id": gm })),
        204,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/groups/{id}/members/{user_id}"),
        &format!("/api/groups/{gid}/members/{gm}"),
        None,
        204,
    )
    .await;
    p.call(
        &a,
        ("PUT", "/projects/{id}/groups/{group_id}"),
        &format!("/api/projects/{proj}/groups/{gid}"),
        Some(json!({ "role": "viewer" })),
        204,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/projects/{id}/groups/{group_id}"),
        &format!("/api/projects/{proj}/groups/{gid}"),
        None,
        204,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/groups/{id}"),
        &format!("/api/groups/{gid}"),
        None,
        204,
    )
    .await;

    // --- Service accounts ----------------------------------------------------
    let sa = p
        .call(
            &a,
            ("POST", "/service-accounts"),
            "/api/service-accounts",
            Some(json!({ "name": "deployer" })),
            201,
        )
        .await;
    let sa = id_of(&sa);
    p.call(
        &a,
        ("PATCH", "/service-accounts/{id}"),
        &format!("/api/service-accounts/{sa}"),
        Some(json!({ "description": "CI" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("PUT", "/service-accounts/{id}/projects/{project_id}"),
        &format!("/api/service-accounts/{sa}/projects/{proj}"),
        Some(json!({ "role": "viewer" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/service-accounts/{id}/projects/{project_id}"),
        &format!("/api/service-accounts/{sa}/projects/{proj}"),
        None,
        204,
    )
    .await;
    let st = p
        .call(
            &a,
            ("POST", "/service-accounts/{id}/tokens"),
            &format!("/api/service-accounts/{sa}/tokens"),
            Some(json!({ "name": "t", "scope": "read_only", "expires_in_days": 1 })),
            201,
        )
        .await;
    let st_id = id_of(&st);
    let rotated = p
        .call(
            &a,
            ("POST", "/service-accounts/{id}/tokens/{token_id}/rotate"),
            &format!("/api/service-accounts/{sa}/tokens/{st_id}/rotate"),
            Some(json!({})),
            201,
        )
        .await;
    p.call(
        &a,
        ("DELETE", "/service-accounts/{id}/tokens/{token_id}"),
        &format!("/api/service-accounts/{sa}/tokens/{}", id_of(&rotated)),
        None,
        204,
    )
    .await;
    request(
        &a,
        "POST",
        &fx.url(&format!("/api/service-accounts/{sa}/tokens")),
        Some(json!({ "name": "u", "scope": "read_only", "expires_in_days": 1 })),
        201,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/service-accounts/{id}/tokens"),
        &format!("/api/service-accounts/{sa}/tokens"),
        None,
        204,
    )
    .await;
    p.call(
        &a,
        ("POST", "/service-accounts/{id}/disable"),
        &format!("/api/service-accounts/{sa}/disable"),
        Some(json!({})),
        200,
    )
    .await;
    p.call(
        &a,
        ("POST", "/service-accounts/{id}/enable"),
        &format!("/api/service-accounts/{sa}/enable"),
        Some(json!({})),
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/service-accounts/{id}"),
        &format!("/api/service-accounts/{sa}"),
        None,
        204,
    )
    .await;

    // --- Projects, members, environments, keys -------------------------------
    let pr = p
        .call(
            &a,
            ("POST", "/projects"),
            "/api/projects",
            Some(json!({ "name": "Audited" })),
            200,
        )
        .await;
    let pr = id_of(&pr);
    p.call(
        &a,
        ("PATCH", "/projects/{id}"),
        &format!("/api/projects/{pr}"),
        Some(json!({ "name": "Audited 2" })),
        200,
    )
    .await;
    let mm = fx.user("mm@acme.test").await;
    p.call(
        &a,
        ("POST", "/projects/{id}/members"),
        &format!("/api/projects/{proj}/members"),
        Some(json!({ "user_id": mm, "role": "viewer" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("PATCH", "/projects/{id}/members/{user_id}"),
        &format!("/api/projects/{proj}/members/{mm}"),
        Some(json!({ "role": "editor" })),
        204,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/projects/{id}/members/{user_id}"),
        &format!("/api/projects/{proj}/members/{mm}"),
        None,
        204,
    )
    .await;
    let e2 = p
        .call(
            &a,
            ("POST", "/projects/{project_id}/environments"),
            &format!("/api/projects/{pr}/environments"),
            Some(json!({ "name": "QA", "slug": "qa" })),
            200,
        )
        .await;
    let e2 = id_of(&e2);
    p.call(
        &a,
        (
            "POST",
            "/projects/{project_id}/environments/{env_id}/require-approval",
        ),
        &format!("/api/projects/{pr}/environments/{e2}/require-approval"),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    p.call(
        &a,
        (
            "POST",
            "/projects/{project_id}/environments/{env_id}/protected",
        ),
        &format!("/api/projects/{pr}/environments/{e2}/protected"),
        Some(json!({ "protected": true })),
        200,
    )
    .await;
    p.call(
        &a,
        (
            "POST",
            "/projects/{project_id}/environments/{env_id}/default",
        ),
        &format!("/api/projects/{pr}/environments/{e2}/default"),
        None,
        200,
    )
    .await;
    let e3 = request(
        &a,
        "POST",
        &fx.url(&format!("/api/projects/{pr}/environments")),
        Some(json!({ "name": "Tmp", "slug": "tmp" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/projects/{project_id}/environments/{env_id}"),
        &format!("/api/projects/{pr}/environments/{}", id_of(&e3)),
        None,
        204,
    )
    .await;
    let key = p
        .call(
            &a,
            ("POST", "/projects/{project_id}/keys"),
            &format!("/api/projects/{proj}/keys"),
            Some(json!({ "name": "k", "environment_id": env })),
            200,
        )
        .await;
    p.call(
        &a,
        ("DELETE", "/projects/{project_id}/keys/{id}"),
        &format!("/api/projects/{proj}/keys/{}", id_of(&key)),
        None,
        204,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/projects/{id}"),
        &format!("/api/projects/{pr}"),
        None,
        204,
    )
    .await;

    // --- Flags and their workflow --------------------------------------------
    let flags = format!("/api/environments/{env}/flags");
    p.call(
        &a,
        ("POST", "/environments/{env_id}/flags"),
        &flags,
        Some(json!({ "key": "checkout", "is_enabled": true, "rollout_percentage": 100, "rules": [] })),
        200,
    )
    .await;
    p.call(
        &a,
        ("PATCH", "/environments/{env_id}/flags/{key}"),
        &format!("{flags}/checkout"),
        Some(json!({ "description": "patched" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("POST", "/environments/{env_id}/flags/{key}/promote"),
        &format!("{flags}/checkout/promote"),
        Some(json!({ "target_env_id": fx.other_env })),
        200,
    )
    .await;
    p.call(
        &a,
        ("POST", "/environments/{env_id}/flags/{key}/archive"),
        &format!("{flags}/checkout/archive"),
        None,
        200,
    )
    .await;
    p.call(
        &a,
        ("POST", "/environments/{env_id}/flags/{key}/unarchive"),
        &format!("{flags}/checkout/unarchive"),
        None,
        200,
    )
    .await;
    let sc = p
        .call(
            &a,
            ("POST", "/environments/{env_id}/flags/{key}/scheduled-changes"),
            &format!("{flags}/checkout/scheduled-changes"),
            Some(json!({ "scheduled_at": "2099-01-01T00:00:00Z", "patch": { "description": "later" } })),
            200,
        )
        .await;
    p.call(
        &a,
        ("DELETE", "/environments/{env_id}/scheduled-changes/{id}"),
        &format!("/api/environments/{env}/scheduled-changes/{}", id_of(&sc)),
        None,
        204,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/environments/{env_id}/flags/{key}"),
        &format!("{flags}/checkout"),
        None,
        204,
    )
    .await;

    // Change requests in Production (approval required).
    request(
        &a,
        "POST",
        &fx.url(&format!(
            "/api/projects/{proj}/environments/{prod}/require-approval"
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    fx.flag(&prod, "gate").await;
    let mut pending = Vec::new();
    for i in 0..3 {
        let mark = fx.mark().await;
        let cr = request(
            &a,
            "PATCH",
            &fx.url(&format!("/api/environments/{prod}/flags/gate")),
            Some(json!({ "description": format!("v{i}") })),
            202,
        )
        .await;
        assert!(
            fx.since(mark)
                .await
                .iter()
                .any(|(a, _)| a == "change_request.create")
        );
        pending.push(cr["id"].as_i64().unwrap());
    }
    let cr_base = format!("/api/environments/{prod}/change-requests");
    p.call(
        &fx.admin2,
        (
            "POST",
            "/environments/{env_id}/change-requests/{id}/approve",
        ),
        &format!("{cr_base}/{}/approve", pending[0]),
        None,
        200,
    )
    .await;
    p.call(
        &fx.admin2,
        ("POST", "/environments/{env_id}/change-requests/{id}/reject"),
        &format!("{cr_base}/{}/reject", pending[1]),
        Some(json!({ "reason": "no" })),
        204,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/environments/{env_id}/change-requests/{id}"),
        &format!("{cr_base}/{}", pending[2]),
        None,
        204,
    )
    .await;

    // Segments and experiments.
    let segs = format!("/api/environments/{env}/segments");
    p.call(
        &a,
        ("POST", "/environments/{env_id}/segments"),
        &segs,
        Some(json!({ "name": "S", "key": "beta", "rules": [] })),
        200,
    )
    .await;
    p.call(
        &a,
        ("PATCH", "/environments/{env_id}/segments/{key}"),
        &format!("{segs}/beta"),
        Some(json!({ "name": "Beta" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/environments/{env_id}/segments/{key}"),
        &format!("{segs}/beta"),
        None,
        204,
    )
    .await;
    fx.flag(&env, "exp-flag").await;
    let exps = format!("/api/environments/{env}/experiments");
    p.call(
        &a,
        ("POST", "/environments/{env_id}/experiments"),
        &exps,
        Some(
            json!({ "name": "E", "key": "e1", "flag_key": "exp-flag", "goal_event_key": "signup" }),
        ),
        200,
    )
    .await;
    p.call(
        &a,
        ("PATCH", "/environments/{env_id}/experiments/{key}"),
        &format!("{exps}/e1"),
        Some(json!({ "name": "Renamed" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/environments/{env_id}/experiments/{key}"),
        &format!("{exps}/e1"),
        None,
        204,
    )
    .await;

    // --- Webhooks and integrations -------------------------------------------
    let hooks = format!("/api/environments/{env}/webhooks");
    let hook = p
        .call(
            &a,
            ("POST", "/environments/{env_id}/webhooks"),
            &hooks,
            Some(json!({ "name": "w", "url": "http://127.0.0.1:9/hook", "secret": "s3cr3t-signing" })),
            200,
        )
        .await;
    p.call(
        &a,
        ("PATCH", "/environments/{env_id}/webhooks/{id}"),
        &format!("{hooks}/{}", id_of(&hook)),
        Some(json!({ "name": "w2" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/environments/{env_id}/webhooks/{id}"),
        &format!("{hooks}/{}", id_of(&hook)),
        None,
        204,
    )
    .await;
    let ints = format!("/api/environments/{env}/integrations");
    let int = p
        .call(
            &a,
            ("POST", "/environments/{env_id}/integrations"),
            &ints,
            Some(json!({ "kind": "slack", "name": "i", "webhook_url": "http://127.0.0.1:9/T0/B0/XXXX" })),
            200,
        )
        .await;
    let int = id_of(&int);
    p.call(
        &a,
        ("PATCH", "/environments/{env_id}/integrations/{id}"),
        &format!("{ints}/{int}"),
        Some(json!({ "name": "i2" })),
        200,
    )
    .await;
    p.call(
        &a,
        ("POST", "/environments/{env_id}/integrations/{id}/test"),
        &format!("{ints}/{int}/test"),
        None,
        200,
    )
    .await;
    p.call(
        &a,
        ("DELETE", "/environments/{env_id}/integrations/{id}"),
        &format!("{ints}/{int}"),
        None,
        204,
    )
    .await;
    // A longer period applies at once (a shorter one is a request: see
    // `shorter_retention_needs_a_second_administrator`).
    sqlx::query("INSERT INTO settings (key, value) VALUES ('audit_retention_days', '30')")
        .execute(&fx.db)
        .await
        .unwrap();
    p.call(
        &a,
        ("PUT", "/audit/settings"),
        "/api/audit/settings",
        Some(json!({ "retention_days": 400 })),
        200,
    )
    .await;

    // --- First-run setup, on a database of its own ---------------------------
    let env2 = test_env().unwrap();
    let url2 = env2.fresh_database("cg_audit_coverage_setup").await;
    let s2 = Server::spawn(&url2, &env2.redis_url, &[]).await;
    complete_setup(&s2).await;
    let db2 = sqlx::PgPool::connect(&url2).await.unwrap();
    let setup: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action = 'auth.setup' AND outcome = 'success'",
    )
    .fetch_one(&db2)
    .await
    .unwrap();
    assert_eq!(setup, 1);
    p.exercised
        .insert(("POST".into(), "/setup/complete".into()));

    // Every Event row was called.
    let wanted: BTreeSet<(String, String)> = COVERAGE
        .iter()
        .filter(|(_, _, c)| matches!(c, Event(_)))
        .map(|(m, r, _)| ((*m).to_string(), (*r).to_string()))
        .collect();
    let missed: Vec<_> = wanted.difference(&p.exercised).collect();
    assert!(missed.is_empty(), "Event rows never called: {missed:?}");

    // Every event of the run carries an actor and a well-formed record.
    let bad: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events \
         WHERE outcome = 'success' AND actor_type IN ('user', 'service') AND actor_id IS NULL",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(bad, 0, "successful events by people and services name them");
}

// ---------------------------------------------------------------------------
// Atomicity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_change_whose_audit_write_fails_is_rolled_back() {
    let Some(fx) = Fx::new("cg_audit_atomic", &[]).await else {
        return;
    };
    fx.flag(&fx.env, "atomic").await;
    let flag_rows = |db: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM flag_audit_log WHERE flag_key = 'atomic'",
        )
        .fetch_one(&db)
        .await
        .unwrap()
    };
    let before_log = flag_rows(fx.db.clone()).await;
    // Make the workspace audit insert of this one action fail.
    sqlx::query(
        "ALTER TABLE audit_events ADD CONSTRAINT m6_fail CHECK (action <> 'flag.update') NOT VALID",
    )
    .execute(&fx.db)
    .await
    .unwrap();
    let path = fx.url(&format!("/api/environments/{}/flags/atomic", fx.env));
    let r = fx
        .admin
        .patch(&path)
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "description": "must not stick" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 500);
    let flag = request(&fx.admin, "GET", &path, None, 200).await;
    assert_ne!(flag["description"], "must not stick", "change rolled back");
    assert_eq!(
        flag_rows(fx.db.clone()).await,
        before_log,
        "no flag history row either"
    );
    // Same for a workspace change (a segment).
    sqlx::query(
        "ALTER TABLE audit_events ADD CONSTRAINT m6_fail2 CHECK (action <> 'segment.create') NOT VALID",
    )
    .execute(&fx.db)
    .await
    .unwrap();
    let r = fx
        .admin
        .post(fx.url(&format!("/api/environments/{}/segments", fx.env)))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "name": "S", "key": "ghost", "rules": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 500);
    let ghosts: i64 = sqlx::query_scalar("SELECT count(*) FROM segments WHERE key = 'ghost'")
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert_eq!(ghosts, 0);
    sqlx::query("ALTER TABLE audit_events DROP CONSTRAINT m6_fail, DROP CONSTRAINT m6_fail2")
        .execute(&fx.db)
        .await
        .unwrap();
    // With the audit write working again, the change and both records land.
    let mark = fx.mark().await;
    request(
        &fx.admin,
        "PATCH",
        &path,
        Some(json!({ "description": "sticks" })),
        200,
    )
    .await;
    assert_eq!(flag_rows(fx.db.clone()).await, before_log + 1);
    let (details, project): (Value, Option<String>) = sqlx::query_as(
        "SELECT details, project_id::text FROM audit_events WHERE id > $1 AND action = 'flag.update'",
    )
    .bind(mark)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(details["after"]["description"], "sticks");
    assert!(details["flag_audit_id"].as_i64().is_some());
    assert_eq!(
        project.as_deref(),
        Some(fx.project.as_str()),
        "project derived from the environment"
    );
}

/// Exports end a minute before now (events must have committed): moves every
/// event of the test two minutes back so an export includes it.
async fn settle(db: &sqlx::PgPool) {
    sqlx::query("UPDATE audit_events SET occurred_at = occurred_at - interval '2 minutes'")
        .execute(db)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// Access
// ---------------------------------------------------------------------------

async fn get(client: &reqwest::Client, url: &str) -> (u16, Value) {
    let r = client.get(url).send().await.unwrap();
    let s = r.status().as_u16();
    let text = r.text().await.unwrap();
    (
        s,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

#[tokio::test]
async fn audit_visibility_follows_the_permission_engine() {
    let Some(fx) = Fx::new("cg_audit_access", &[]).await else {
        return;
    };
    // Activity in both projects and at workspace level.
    fx.flag(&fx.env, "mine").await;
    fx.flag(&fx.other_env, "theirs").await;
    let viewer = fx.user("viewer@acme.test").await;
    fx.member(&fx.project, viewer, json!({ "role": "viewer" }))
        .await;
    let viewer_c = login(&fx.server, "viewer@acme.test", PASSWORD).await;
    // A custom role without audit.read.
    let role = request(
        &fx.admin,
        "POST",
        &fx.url("/api/roles"),
        Some(json!({ "name": "Flags only", "permissions": ["project.read", "flag.write"] })),
        201,
    )
    .await;
    let noaudit = fx.user("noaudit@acme.test").await;
    fx.member(&fx.project, noaudit, json!({ "role_id": role["id"] }))
        .await;
    let noaudit_c = login(&fx.server, "noaudit@acme.test", PASSWORD).await;
    // An audit.read through a group only.
    let group = request(
        &fx.admin,
        "POST",
        &fx.url("/api/groups"),
        Some(json!({ "name": "Auditors" })),
        201,
    )
    .await;
    let gid = id_of(&group);
    let via_group = fx.user("group@acme.test").await;
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/groups/{gid}/members")),
        Some(json!({ "user_id": via_group })),
        204,
    )
    .await;
    request(
        &fx.admin,
        "PUT",
        &fx.url(&format!("/api/projects/{}/groups/{gid}", fx.project)),
        Some(json!({ "role": "viewer" })),
        204,
    )
    .await;
    let group_c = login(&fx.server, "group@acme.test", PASSWORD).await;
    // A service account: viewer role (holds audit.read within its ceiling).
    let sa = request(
        &fx.admin,
        "POST",
        &fx.url("/api/service-accounts"),
        Some(json!({ "name": "siem" })),
        201,
    )
    .await;
    let sa = id_of(&sa);
    request(
        &fx.admin,
        "PUT",
        &fx.url(&format!(
            "/api/service-accounts/{sa}/projects/{}",
            fx.project
        )),
        Some(json!({ "role": "viewer" })),
        200,
    )
    .await;
    let st = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{sa}/tokens")),
        Some(json!({ "name": "pull", "scope": "read_only", "expires_in_days": 1 })),
        201,
    )
    .await;
    let sa_c = bearer_client(st["token"].as_str().unwrap());
    let admin_pat = request(
        &fx.admin,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "siem", "scope": "read_only" })),
        200,
    )
    .await;
    let admin_pat_c = bearer_client(admin_pat["token"].as_str().unwrap());

    let workspace = fx.url("/api/audit/events");
    let mine = fx.url(&format!("/api/audit/events?project_id={}", fx.project));
    let theirs = fx.url(&format!(
        "/api/audit/events?project_id={}",
        fx.other_project
    ));

    // Workspace scope: administrators (session or token) only.
    let (s, body) = get(&fx.admin, &workspace).await;
    assert_eq!(s, 200);
    assert!(
        body["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "auth.setup")
    );
    assert_eq!(get(&admin_pat_c, &workspace).await.0, 200);
    for c in [&viewer_c, &noaudit_c, &group_c, &sa_c] {
        let (s, body) = get(c, &workspace).await;
        assert_eq!(s, 403, "{body}");
    }
    assert_eq!(
        get(&viewer_c, &workspace).await.1["code"],
        "project_required"
    );
    // Project scope: audit.read through a role, a group or a service role.
    for c in [&viewer_c, &group_c, &sa_c, &fx.admin] {
        let (s, body) = get(c, &mine).await;
        assert_eq!(s, 200, "{body}");
        let events = body["events"].as_array().unwrap();
        assert!(!events.is_empty());
        assert!(
            events
                .iter()
                .all(|e| e["project"]["id"] == json!(fx.project)),
            "{body}"
        );
        assert!(events.iter().any(|e| e["target"]["id"] == "mine"));
        assert!(!events.iter().any(|e| e["target"]["id"] == "theirs"));
    }
    // No audit.read, or another project: refused, whatever the filters.
    assert_eq!(get(&noaudit_c, &mine).await.0, 403);
    for c in [&viewer_c, &group_c, &sa_c] {
        assert_eq!(get(c, &theirs).await.0, 403);
        assert_eq!(
            get(c, &fx.url("/api/audit/events?project_id=not-a-uuid"))
                .await
                .0,
            404
        );
    }
    // An event of the other project by id: not found (no disclosure),
    // through a project the caller can read.
    let their_event: i64 = sqlx::query_scalar(
        "SELECT id FROM audit_events WHERE project_id = $1::uuid ORDER BY id DESC LIMIT 1",
    )
    .bind(&fx.other_project)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    let workspace_event: i64 = sqlx::query_scalar(
        "SELECT id FROM audit_events WHERE project_id IS NULL ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    for id in [their_event, workspace_event] {
        let (s, _) = get(
            &viewer_c,
            &fx.url(&format!("/api/audit/events/{id}?project_id={}", fx.project)),
        )
        .await;
        assert_eq!(s, 404);
        assert_eq!(
            get(&viewer_c, &fx.url(&format!("/api/audit/events/{id}")))
                .await
                .0,
            403
        );
    }
    let (s, e) = get(
        &fx.admin,
        &fx.url(&format!("/api/audit/events/{their_event}")),
    )
    .await;
    assert_eq!(s, 200);
    assert!(e.get("details").is_some());
    settle(&fx.db).await;
    // Exports: the same rule.
    let day = time::OffsetDateTime::now_utc() - time::Duration::days(1);
    let from = day
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let q = |p: &str| fx.url(&format!("/api/audit/export?format=ndjson&from={from}{p}"));
    assert_eq!(get(&viewer_c, &q("")).await.0, 403);
    assert_eq!(
        get(&viewer_c, &q(&format!("&project_id={}", fx.other_project)))
            .await
            .0,
        403
    );
    assert_eq!(
        get(&noaudit_c, &q(&format!("&project_id={}", fx.project)))
            .await
            .0,
        403
    );
    let r = viewer_c
        .get(q(&format!("&project_id={}", fx.project)))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let text = r.text().await.unwrap();
    assert!(
        text.lines().count() > 0,
        "the project export has the project's events"
    );
    for line in text.lines() {
        let e: Value = serde_json::from_str(line).unwrap();
        assert_eq!(e["project_id"], json!(fx.project));
    }
    // Losing audit.read takes effect at once.
    request(
        &fx.admin,
        "DELETE",
        &fx.url(&format!("/api/projects/{}/members/{viewer}", fx.project)),
        None,
        204,
    )
    .await;
    assert_eq!(get(&viewer_c, &mine).await.0, 403);
    // Settings: readable by any signed-in principal; editable by admins.
    let (s, settings) = get(&viewer_c, &fx.url("/api/audit/settings")).await;
    assert_eq!(s, 200);
    assert_eq!(settings["workspace_access"], false);
    assert_eq!(settings["editable"], false);
    assert!(settings["categories"].as_array().unwrap().len() >= 9);
    let r = viewer_c
        .put(fx.url("/api/audit/settings"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "retention_days": 90 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
}

#[tokio::test]
async fn project_viewers_never_see_other_peoples_client_details() {
    let Some(fx) = Fx::new("cg_audit_client", &[]).await else {
        return;
    };
    let viewer = fx.user("v@acme.test").await;
    fx.member(&fx.project, viewer, json!({ "role": "editor" }))
        .await;
    let v = fx.server.url("/api/auth/login");
    let vc = session_client();
    vc.post(&v)
        .header("X-Checkgate-Request", "true")
        .header("User-Agent", "viewer-agent/1")
        .json(&json!({ "email": "v@acme.test", "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    // The administrator and the viewer each change a flag of the project.
    fx.flag(&fx.env, "by-admin").await;
    vc.post(fx.url(&format!("/api/environments/{}/flags", fx.env)))
        .header("X-Checkgate-Request", "true")
        .header("User-Agent", "viewer-agent/1")
        .json(&json!({ "key": "by-viewer", "is_enabled": false, "rollout_percentage": 0, "rules": [] }))
        .send()
        .await
        .unwrap();
    let (_, body) = get(
        &vc,
        &fx.url(&format!(
            "/api/audit/events?project_id={}&category=flags",
            fx.project
        )),
    )
    .await;
    let events = body["events"].as_array().unwrap();
    let by = |key: &str| {
        events
            .iter()
            .find(|e| e["target"]["id"] == key)
            .unwrap()
            .clone()
    };
    assert_eq!(
        by("by-admin")["client"],
        Value::Null,
        "another person's address withheld"
    );
    assert_eq!(by("by-admin")["actor"]["credential_id"], Value::Null);
    assert_eq!(
        by("by-viewer")["client"]["user_agent"],
        "viewer-agent/1",
        "their own is shown"
    );
    // Details of the administrator's event: also without client fields.
    let id = by("by-admin")["id"].as_i64().unwrap();
    let (_, e) = get(
        &vc,
        &fx.url(&format!("/api/audit/events/{id}?project_id={}", fx.project)),
    )
    .await;
    assert_eq!(e["client"], Value::Null);
    assert_eq!(
        e["details"]["after"]["key"], "by-admin",
        "before/after are project data"
    );
    // The administrator sees everything.
    let (_, e) = get(&fx.admin, &fx.url(&format!("/api/audit/events/{id}"))).await;
    assert!(e["client"]["ip"].as_str().is_some());
}

// ---------------------------------------------------------------------------
// Privacy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn secrets_never_reach_the_audit_log_or_an_export() {
    let Some(fx) = Fx::new(
        "cg_audit_secrets",
        &[(
            "CHECKGATE_SECRET_KEY",
            Some("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="),
        )],
    )
    .await
    else {
        return;
    };
    let env = fx.env.clone();
    let mut secrets: Vec<String> = vec![ADMIN_PASSWORD.into(), PASSWORD.into()];
    // A personal access token, a service token, an SDK key.
    let pat = request(
        &fx.admin,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "p", "scope": "read_only" })),
        200,
    )
    .await;
    secrets.push(pat["token"].as_str().unwrap().into());
    let sa = request(
        &fx.admin,
        "POST",
        &fx.url("/api/service-accounts"),
        Some(json!({ "name": "s" })),
        201,
    )
    .await;
    let st = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{}/tokens", id_of(&sa))),
        Some(json!({ "name": "t", "scope": "read_only", "expires_in_days": 1 })),
        201,
    )
    .await;
    secrets.push(st["token"].as_str().unwrap().into());
    let key = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/projects/{}/keys", fx.project)),
        Some(json!({ "name": "k", "environment_id": env })),
        200,
    )
    .await;
    secrets.push(key["key"].as_str().unwrap().into());
    // A webhook secret and URL path; a chat webhook URL; a provider secret.
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/environments/{env}/webhooks")),
        Some(
            json!({ "name": "w", "url": "http://127.0.0.1:9/hooks/pathsecret?sig=querysecret",
                     "secret": "webhook-signing-secret" }),
        ),
        200,
    )
    .await;
    secrets.extend([
        "pathsecret".into(),
        "querysecret".into(),
        "webhook-signing-secret".into(),
    ]);
    let int = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/environments/{env}/integrations")),
        Some(json!({ "kind": "slack", "name": "i", "webhook_url": "http://127.0.0.1:9/T0/B0/chatsecret" })),
        200,
    )
    .await;
    request(
        &fx.admin,
        "PATCH",
        &fx.url(&format!(
            "/api/environments/{env}/integrations/{}",
            id_of(&int)
        )),
        Some(json!({ "webhook_url": "http://127.0.0.1:9/T0/B0/chatsecret2" })),
        200,
    )
    .await;
    secrets.extend(["chatsecret".into(), "chatsecret2".into()]);
    request(
        &fx.admin,
        "POST",
        &fx.url("/api/identity-providers"),
        Some(
            json!({ "slug": "corp", "display_name": "Corp", "issuer": "https://127.0.0.1:9/corp",
                     "client_id": "c", "client_secret": "provider-client-secret" }),
        ),
        201,
    )
    .await;
    secrets.push("provider-client-secret".into());
    // A sign-in invite (the link carries a code) and a failed sign-in.
    let u = fx.user("invitee@acme.test").await;
    let invite = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/users/{u}/sso-invites")),
        None,
        201,
    )
    .await;
    if let Some(link) = invite["link"].as_str() {
        secrets.push(link.rsplit(['#', '=']).next().unwrap().to_string());
    }
    let r = session_client()
        .post(fx.url("/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": ADMIN_EMAIL, "password": "guessed-wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    secrets.push("guessed-wrong-password".into());
    // Password change.
    let pc = login(&fx.server, "invitee@acme.test", PASSWORD).await;
    request(
        &pc,
        "POST",
        &fx.url("/api/account/password"),
        Some(json!({ "current_password": PASSWORD, "new_password": "brand-new-password-9" })),
        200,
    )
    .await;
    secrets.push("brand-new-password-9".into());

    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT concat_ws(' ', actor_display, target_id, user_agent, details::text) FROM audit_events",
    )
    .fetch_all(&fx.db)
    .await
    .unwrap();
    settle(&fx.db).await;
    let from = (time::OffsetDateTime::now_utc() - time::Duration::hours(1))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let mut exported = String::new();
    for format in ["csv", "ndjson"] {
        let r = fx
            .admin
            .get(fx.url(&format!("/api/audit/export?format={format}&from={from}")))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        exported.push_str(&r.text().await.unwrap());
    }
    assert!(
        exported.lines().count() > 20,
        "the exports contain the events"
    );
    for s in &secrets {
        assert!(s.len() >= 6, "{s}");
        for (i, row) in stored.iter().enumerate() {
            assert!(
                !row.contains(s.as_str()),
                "stored event {i} contains a secret: {row}"
            );
        }
        assert!(!exported.contains(s.as_str()), "an export contains {s}");
    }
    // What is kept instead: the host, and that a secret exists.
    assert!(
        stored
            .iter()
            .any(|r| r.contains("\"host\": \"127.0.0.1\"") || r.contains("\"host\":\"127.0.0.1\""))
    );
}

#[tokio::test]
async fn csv_exports_are_defused_and_exports_are_bounded_and_audited() {
    let Some(fx) = Fx::new("cg_audit_export", &[]).await else {
        return;
    };
    // An attacker-chosen value that reaches the log: the user agent of a
    // failed sign-in (the attempted address itself is never stored).
    let r = session_client()
        .post(fx.url("/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .header("User-Agent", "=HYPERLINK(\"http://evil\",\"x\")")
        .json(&json!({ "email": "nobody@acme.test", "password": "nope-nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    // A flag key and a display name starting with formula characters.
    fx.flag(&fx.env, "plus-one").await;
    sqlx::query("UPDATE audit_events SET target_id = '+1+cmd|calc', actor_display = '@SUM(A1)' WHERE target_id = 'plus-one'")
        .execute(&fx.db)
        .await
        .unwrap();
    settle(&fx.db).await;
    let now = time::OffsetDateTime::now_utc();
    let fmt = |t: time::OffsetDateTime| {
        t.format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    };
    let from = fmt(now - time::Duration::hours(1));
    let url = |q: &str| fx.url(&format!("/api/audit/export?{q}"));
    let r = fx
        .admin
        .get(url(&format!("format=csv&from={from}")))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    assert!(
        r.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .contains("attachment")
    );
    assert_eq!(r.headers()["cache-control"], "no-store");
    // The window ends a minute before now (events of transactions still
    // running are not settled); the header says where, for the next export.
    let until = time::OffsetDateTime::parse(
        r.headers()["x-checkgate-export-to"].to_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let lag = time::OffsetDateTime::now_utc() - until;
    assert!(
        lag >= time::Duration::seconds(59) && lag < time::Duration::seconds(120),
        "{lag}"
    );
    let csv = r.text().await.unwrap();
    assert!(csv.starts_with("\"id\",\"occurred_at\",\"category\""));
    // Every cell is quoted; none starts with a formula character.
    for line in csv.lines().skip(1) {
        let mut in_quotes = false;
        let mut cell_start = true;
        for ch in line.chars() {
            if cell_start && ch == '"' {
                in_quotes = true;
                cell_start = false;
                continue;
            }
            if in_quotes && cell_start {
                cell_start = false;
            }
            assert!(!(cell_start && "=+-@".contains(ch)), "{line}");
            if ch == ',' && !in_quotes {
                cell_start = true;
            }
            if ch == '"' {
                in_quotes = !in_quotes;
            }
        }
    }
    assert!(csv.contains("\"'=HYPERLINK"), "{csv}");
    assert!(csv.contains("\"'+1+cmd|calc\""));
    assert!(csv.contains("\"'@SUM(A1)\""));
    // Oldest first, every event of the window.
    let ids: Vec<i64> = csv
        .lines()
        .skip(1)
        .map(|l| {
            l.trim_start_matches('"')
                .split('"')
                .next()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "ascending");
    // JSON Lines: one object per line.
    let ndjson = fx
        .admin
        .get(url(&format!("format=ndjson&from={from}&category=flags")))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!ndjson.is_empty());
    for line in ndjson.lines() {
        let e: Value = serde_json::from_str(line).unwrap();
        assert_eq!(e["category"], "flags");
    }
    // Bounds.
    for (q, code) in [
        ("format=csv".to_string(), "range_required"),
        (
            format!("format=csv&from={}", fmt(now - time::Duration::days(40))),
            "range_too_long",
        ),
        (format!("format=xls&from={from}"), "invalid_format"),
        (
            format!(
                "format=csv&from={from}&to={}",
                fmt(now - time::Duration::days(1))
            ),
            "invalid_date",
        ),
        (
            format!("format=csv&from={from}&category=nope"),
            "invalid_filter",
        ),
    ] {
        let (s, body) = get(&fx.admin, &url(&q)).await;
        assert_eq!((s, body["code"].as_str()), (422, Some(code)), "{q}");
    }
    // Each export is itself an audit event (with its filters, never a secret).
    let exports: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM audit_events WHERE action = 'audit.export' ORDER BY id",
    )
    .fetch_all(&fx.db)
    .await
    .unwrap();
    assert_eq!(exports.len(), 2);
    assert_eq!(exports[1]["format"], "ndjson");
    assert_eq!(exports[1]["filters"]["category"], "flags");
}

// ---------------------------------------------------------------------------
// Pagination
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pagination_is_complete_ordered_and_bounded() {
    let Some(fx) = Fx::new("cg_audit_pages", &[]).await else {
        return;
    };
    // 450 events, many sharing one timestamp (one transaction writes them
    // all with the same occurred_at).
    sqlx::query(
        "INSERT INTO audit_events (actor_type, action, outcome, target_type, target_id) \
         SELECT 'system', 'audit.retention.purge', 'success', 'page', g::text \
         FROM generate_series(1, 450) g",
    )
    .execute(&fx.db)
    .await
    .unwrap();
    let mut seen: Vec<i64> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let mut url = fx.url("/api/audit/events?category=audit&limit=100");
        if let Some(c) = &cursor {
            url.push_str(&format!("&cursor={c}"));
        }
        let (s, body) = get(&fx.admin, &url).await;
        assert_eq!(s, 200, "{body}");
        let events = body["events"].as_array().unwrap();
        assert!(events.len() <= 100);
        assert!(
            events.iter().all(|e| e.get("details").is_none()),
            "lists omit details"
        );
        seen.extend(events.iter().map(|e| e["id"].as_i64().unwrap()));
        pages += 1;
        match body["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
    }
    assert_eq!(pages, 5);
    assert_eq!(seen.len(), 450);
    let unique: BTreeSet<i64> = seen.iter().copied().collect();
    assert_eq!(unique.len(), 450, "no event twice");
    assert!(
        seen.windows(2).all(|w| w[0] > w[1]),
        "newest first, ties by id"
    );
    // The limit is clamped; garbage cursors are refused.
    let (_, body) = get(&fx.admin, &fx.url("/api/audit/events?limit=100000")).await;
    assert!(body["events"].as_array().unwrap().len() <= 200);
    for bad in ["zzz", "%27%3B--", "MTIzOmFiYw"] {
        let (s, body) = get(
            &fx.admin,
            &fx.url(&format!("/api/audit/events?cursor={bad}")),
        )
        .await;
        assert_eq!(
            (s, body["code"].as_str()),
            (422, Some("invalid_cursor")),
            "{bad}"
        );
    }
    // Filters combine: actor, outcome, date range.
    let (_, body) = get(
        &fx.admin,
        &fx.url("/api/audit/events?outcome=success&actor_type=system&limit=200"),
    )
    .await;
    assert!(
        body["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["actor"]["type"] == "system")
    );
    let future = "2099-01-01T00:00:00Z";
    let (_, body) = get(
        &fx.admin,
        &fx.url(&format!("/api/audit/events?from={future}")),
    )
    .await;
    assert!(body["events"].as_array().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Attribution
// ---------------------------------------------------------------------------

#[tokio::test]
async fn attribution_survives_renaming_and_deletion() {
    let Some(fx) = Fx::new("cg_audit_attribution", &[]).await else {
        return;
    };
    let ed = fx.user("ed@acme.test").await;
    fx.member(&fx.project, ed, json!({ "role": "editor" }))
        .await;
    let edc = login(&fx.server, "ed@acme.test", PASSWORD).await;
    request(
        &edc,
        "POST",
        &fx.url(&format!("/api/environments/{}/flags", fx.env)),
        Some(json!({ "key": "eds", "is_enabled": false, "rollout_percentage": 0, "rules": [] })),
        200,
    )
    .await;
    let find = || async {
        let (_, body) = get(
            &fx.admin,
            &fx.url(&format!("/api/audit/events?actor_id={ed}&category=flags")),
        )
        .await;
        body["events"][0].clone()
    };
    let e = find().await;
    assert_eq!(e["actor"]["type"], "user");
    assert_eq!(e["actor"]["display"], "ed@acme.test");
    assert_eq!(e["actor"]["auth_method"], "session");
    // Renamed: the event keeps who it was then and shows who it is now.
    sqlx::query("UPDATE users SET email = 'edward@acme.test' WHERE id = $1")
        .bind(ed)
        .execute(&fx.db)
        .await
        .unwrap();
    let e = find().await;
    assert_eq!(e["actor"]["display"], "ed@acme.test");
    assert_eq!(e["actor"]["current"], "edward@acme.test");
    assert_eq!(e["actor"]["deleted"], false);
    // Deleted: still attributed by id and snapshot.
    request(
        &fx.admin,
        "DELETE",
        &fx.url(&format!("/api/users/{ed}")),
        None,
        204,
    )
    .await;
    let e = find().await;
    assert_eq!(e["actor"]["id"], ed);
    assert_eq!(e["actor"]["display"], "ed@acme.test");
    assert_eq!(e["actor"]["deleted"], true);
    // Token, service token and the server itself are told apart.
    let pat = request(
        &fx.admin,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "p", "scope": "read_write" })),
        200,
    )
    .await;
    request(
        &bearer_client(pat["token"].as_str().unwrap()),
        "POST",
        &fx.url(&format!("/api/environments/{}/flags", fx.env)),
        Some(json!({ "key": "by-pat", "is_enabled": false, "rollout_percentage": 0, "rules": [] })),
        200,
    )
    .await;
    let sa = request(
        &fx.admin,
        "POST",
        &fx.url("/api/service-accounts"),
        Some(json!({ "name": "bot" })),
        201,
    )
    .await;
    let sa = id_of(&sa);
    request(
        &fx.admin,
        "PUT",
        &fx.url(&format!(
            "/api/service-accounts/{sa}/projects/{}",
            fx.project
        )),
        Some(json!({ "role": "editor" })),
        200,
    )
    .await;
    let st = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{sa}/tokens")),
        Some(json!({ "name": "t", "scope": "read_write", "expires_in_days": 1 })),
        201,
    )
    .await;
    request(
        &bearer_client(st["token"].as_str().unwrap()),
        "POST",
        &fx.url(&format!("/api/environments/{}/flags", fx.env)),
        Some(json!({ "key": "by-bot", "is_enabled": false, "rollout_percentage": 0, "rules": [] })),
        200,
    )
    .await;
    // A due scheduled change, applied by the scheduler (system).
    fx.flag(&fx.env, "timed").await;
    let soon = (time::OffsetDateTime::now_utc() + time::Duration::seconds(1))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/environments/{}/flags/timed/scheduled-changes",
            fx.env
        )),
        Some(json!({ "scheduled_at": soon, "patch": { "description": "applied" } })),
        200,
    )
    .await;
    let mut system = None;
    for _ in 0..90 {
        system = sqlx::query_as::<_, (String, Option<String>, Value)>(
            "SELECT actor_type, auth_method, details FROM audit_events \
             WHERE action = 'flag.update' AND target_id = 'timed'",
        )
        .fetch_optional(&fx.db)
        .await
        .unwrap();
        if system.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let (kind, method, details) = system.expect("the scheduler applied the change within 90 s");
    assert_eq!(
        (kind.as_str(), method.as_deref()),
        ("system", Some("system"))
    );
    assert!(details["scheduled_change_id"].is_string());
    assert!(details["scheduled_by_user_id"].as_i64().is_some());
    let kinds: BTreeMap<String, (String, Option<String>)> =
        sqlx::query_as::<_, (String, String, Option<String>)>(
            "SELECT target_id, actor_type, auth_method FROM audit_events \
         WHERE action = 'flag.create' AND target_id IN ('by-pat', 'by-bot')",
        )
        .fetch_all(&fx.db)
        .await
        .unwrap()
        .into_iter()
        .map(|(t, k, m)| (t, (k, m)))
        .collect();
    assert_eq!(kinds["by-pat"], ("user".into(), Some("pat".into())));
    assert_eq!(
        kinds["by-bot"],
        ("service".into(), Some("service_token".into()))
    );
}

// ---------------------------------------------------------------------------
// Retention
// ---------------------------------------------------------------------------

async fn old_events(db: &sqlx::PgPool, n: i64, days_ago: i64) {
    sqlx::query(
        "INSERT INTO audit_events (occurred_at, actor_type, action, outcome, target_id) \
         SELECT NOW() - make_interval(days => $2::int), 'system', 'auth.login', 'success', g::text \
         FROM generate_series(1, $1) g",
    )
    .bind(n)
    .bind(days_ago as i32)
    .execute(db)
    .await
    .unwrap();
}

#[tokio::test]
async fn retention_purges_old_events_once_and_changes_no_access() {
    let Some(fx) = Fx::new(
        "cg_audit_retention",
        &[
            ("ANALYTICS_RETENTION_INTERVAL_SECS", Some("1")),
            ("ANALYTICS_RETENTION_BATCH_SIZE", Some("100")),
        ],
    )
    .await
    else {
        return;
    };
    // Settings: bounds, token refused, audited.
    let put = |c: &reqwest::Client, v: Value| {
        c.put(fx.url("/api/audit/settings"))
            .header("X-Checkgate-Request", "true")
            .json(&v)
            .send()
    };
    for bad in [
        json!({ "retention_days": 7 }),
        json!({ "retention_days": 4000 }),
        json!({ "retention_days": "x" }),
        json!({ "days": 40 }),
    ] {
        let s = put(&fx.admin, bad.clone()).await.unwrap().status().as_u16();
        assert!(s == 422 || s == 400, "{bad}: {s}");
    }
    let pat = request(
        &fx.admin,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "p", "scope": "read_write" })),
        200,
    )
    .await;
    let r = put(
        &bearer_client(pat["token"].as_str().unwrap()),
        json!({ "retention_days": 30 }),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 403, "session only");

    // State that must survive the purge: a pending change request, a revoked
    // token, administrator tenure, a pending administrator grant.
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/projects/{}/environments/{}/require-approval",
            fx.project, fx.prod
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    fx.flag(&fx.prod, "kept").await;
    let cr = request(
        &fx.admin,
        "PATCH",
        &fx.url(&format!("/api/environments/{}/flags/kept", fx.prod)),
        Some(json!({ "description": "after purge" })),
        202,
    )
    .await;
    let revoked = request(
        &fx.admin,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "r", "scope": "read_only" })),
        200,
    )
    .await;
    request(
        &fx.admin,
        "DELETE",
        &fx.url(&format!("/api/tokens/{}", id_of(&revoked))),
        None,
        204,
    )
    .await;
    let cy = fx.user("cy@acme.test").await;
    let grant = request(
        &fx.admin,
        "PATCH",
        &fx.url(&format!("/api/users/{cy}")),
        Some(json!({ "role": "admin" })),
        202,
    )
    .await;
    let grant = grant["admin_grant_request"]["id"].as_i64().unwrap();
    // Every event so far is made old, plus a backlog.
    sqlx::query("UPDATE audit_events SET occurred_at = occurred_at - interval '400 days'")
        .execute(&fx.db)
        .await
        .unwrap();
    old_events(&fx.db, 1_050, 45).await;
    old_events(&fx.db, 20, 5).await; // recent: kept

    // A second instance on the same database: the passes never overlap.
    let other = Server::spawn(
        &fx.db_url,
        &fx.redis_url,
        &[
            ("ANALYTICS_RETENTION_INTERVAL_SECS", Some("1")),
            ("ANALYTICS_RETENTION_BATCH_SIZE", Some("100")),
        ],
    )
    .await;
    // Shorter than forever: a request, approved by the second administrator
    // (M7), which writes the setting.
    let r = put(&fx.admin, json!({ "retention_days": 30 }))
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    let filed: Value = r.json().await.unwrap();
    assert_eq!(filed["retention_days"], Value::Null, "not applied yet");
    let req = filed["retention_request"]["id"].as_i64().unwrap();
    request(
        &fx.admin2,
        "POST",
        &fx.url(&format!("/api/admin-grant-requests/{req}/approve")),
        None,
        204,
    )
    .await;
    let (_, settings) = get(&fx.admin, &fx.url("/api/audit/settings")).await;
    assert_eq!(
        (
            settings["retention_days"].as_i64(),
            settings["source"].as_str()
        ),
        (Some(30), Some("workspace"))
    );

    let mut purged = 0;
    for _ in 0..60 {
        purged = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_events WHERE action = 'audit.retention.purge'",
        )
        .fetch_one(&fx.db)
        .await
        .unwrap();
        if purged > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(purged, 1, "one pass across both instances");
    let old: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE occurred_at < NOW() - interval '30 days'",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(old, 0);
    let recent: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE occurred_at > NOW() - interval '30 days' AND action = 'auth.login' AND actor_type = 'system'")
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert_eq!(recent, 20);
    let (details, actor): (Value, String) = sqlx::query_as(
        "SELECT details, actor_type FROM audit_events WHERE action = 'audit.retention.purge'",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(actor, "system");
    assert!(details["deleted"].as_i64().unwrap() >= 1_050);
    assert_eq!(details["retention_days"], 30);
    // A few seconds later: no second pass within the hour.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let again: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action = 'audit.retention.purge'",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(again, 1);
    let (_, settings) = get(&fx.admin, &fx.url("/api/audit/settings")).await;
    assert!(settings["last_purge_at"].is_string());

    // Nothing that decides access changed.
    let r = bearer_client(revoked["token"].as_str().unwrap())
        .get(fx.url("/api/projects"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "a revoked token stays revoked");
    request(
        &fx.admin2,
        "POST",
        &fx.url(&format!(
            "/api/environments/{}/change-requests/{}/approve",
            fx.prod, cr["id"]
        )),
        None,
        200,
    )
    .await;
    // Tenure is users.privileged_since: admin2 (tenured) still approves.
    request(
        &fx.admin2,
        "POST",
        &fx.url(&format!("/api/admin-grant-requests/{grant}/approve")),
        None,
        204,
    )
    .await;
    let role: String = sqlx::query_scalar("SELECT role FROM users WHERE id = $1")
        .bind(cy)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    assert_eq!(role, "admin");
    drop(other);
}

/// `(outcome, decided_by)` of an administrator request.
async fn request_outcome(db: &sqlx::PgPool, id: i64) -> (Option<String>, Option<i64>) {
    sqlx::query_as("SELECT outcome, decided_by FROM admin_grant_requests WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

/// M7 (owner-approved follow-up to M6 review L5): a shorter retention period
/// waits for a second administrator; a longer one applies at once; one
/// request at a time; approvals are cluster-safe and audited; a single
/// administrator is pointed to the operator setting.
#[tokio::test]
async fn shorter_retention_needs_a_second_administrator() {
    let Some(fx) = Fx::new("cg_audit_retention_approval", &[]).await else {
        return;
    };
    let put = |c: &reqwest::Client, v: Value| {
        let c = c.clone();
        let url = fx.url("/api/audit/settings");
        async move {
            let r = c
                .put(url)
                .header("X-Checkgate-Request", "true")
                .json(&v)
                .send()
                .await
                .unwrap();
            let status = r.status().as_u16();
            (status, r.json::<Value>().await.unwrap_or(Value::Null))
        }
    };
    let approve = |c: &reqwest::Client, base: String, id: i64| {
        let c = c.clone();
        async move {
            c.post(format!("{base}/api/admin-grant-requests/{id}/approve"))
                .header("X-Checkgate-Request", "true")
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    let base = fx.url("");
    let setting = || async {
        get(&fx.admin, &fx.url("/api/audit/settings")).await.1["retention_days"].clone()
    };

    // Forever → 90 days: a request; nothing changes yet.
    let mark = fx.mark().await;
    let (s, body) = put(&fx.admin, json!({ "retention_days": 90 })).await;
    assert_eq!(s, 202, "{body}");
    assert_eq!(body["retention_days"], Value::Null);
    assert_eq!(body["reduction_needs_approval"], true);
    assert_eq!(body["pending_reduction"]["retention_days"], 90);
    let first = body["retention_request"]["id"].as_i64().unwrap();
    let events = fx.since(mark).await;
    assert!(
        events.iter().any(|(a, _)| a == "admin.admin_grant.request"),
        "{events:?}"
    );
    assert!(!events.iter().any(|(a, _)| a == "audit.retention.update"));

    // The requester cannot approve it; members never see it.
    assert_eq!(approve(&fx.admin, base.clone(), first).await, 403);
    let (_, list) = get(&fx.admin2, &fx.url("/api/admin-grant-requests")).await;
    let row = list
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == first)
        .unwrap()
        .clone();
    assert_eq!(
        (
            row["kind"].as_str(),
            row["user_id"].clone(),
            row["retention_days"].as_i64(),
            row["status"].as_str()
        ),
        (
            Some("audit_retention"),
            Value::Null,
            Some(90),
            Some("pending")
        )
    );

    // Asking again for the same period reuses it; another period replaces it.
    let mark = fx.mark().await;
    let (s, body) = put(&fx.admin, json!({ "retention_days": 90 })).await;
    assert_eq!(
        (s, body["retention_request"]["id"].as_i64()),
        (202, Some(first))
    );
    assert!(fx.since(mark).await.is_empty(), "nothing new to audit");
    let (s, body) = put(&fx.admin, json!({ "retention_days": 60 })).await;
    assert_eq!(s, 202);
    let second = body["retention_request"]["id"].as_i64().unwrap();
    assert_ne!(second, first);
    assert_eq!(
        request_outcome(&fx.db, first).await.0.as_deref(),
        Some("cancelled")
    );
    assert_eq!(approve(&fx.admin2, base.clone(), first).await, 409);

    // Approved on ANOTHER instance by the other (tenured) administrator: the
    // setting is written there, under the same lock, and audited twice.
    let other = Server::spawn(&fx.db_url, &fx.redis_url, &[]).await;
    let admin2_on_other = login(&other, "second@acme.test", PASSWORD).await;
    let admin_on_other = login(&other, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let mark = fx.mark().await;
    assert_eq!(approve(&admin2_on_other, other.url(""), second).await, 204);
    assert_eq!(setting().await, 60);
    let approved: Vec<(String, Value)> =
        sqlx::query_as("SELECT action, details FROM audit_events WHERE id > $1 ORDER BY id")
            .bind(mark)
            .fetch_all(&fx.db)
            .await
            .unwrap();
    let actions: Vec<&str> = approved.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(
        actions,
        ["admin.admin_grant.approve", "audit.retention.update"]
    );
    assert_eq!(approved[1].1["before"], Value::Null);
    assert_eq!(approved[1].1["after"], 60);
    assert_eq!(approved[1].1["request_id"], second);
    let (_, s) = get(&fx.admin, &fx.url("/api/audit/settings")).await;
    assert_eq!(s["pending_reduction"], Value::Null);

    // Longer applies at once (M6 behaviour).
    let (s, body) = put(&fx.admin, json!({ "retention_days": 365 })).await;
    assert_eq!((s, body["retention_days"].as_i64()), (200, Some(365)));

    // A direct change cancels a pending shorter period (it was based on the
    // old value), and the race between the two never fails or splits.
    for round in 0..4 {
        sqlx::query("UPDATE settings SET value = '400' WHERE key = 'audit_retention_days'")
            .execute(&fx.db)
            .await
            .unwrap();
        let (s, body) = put(&fx.admin, json!({ "retention_days": 30 })).await;
        assert_eq!(s, 202, "round {round}: {body}");
        let id = body["retention_request"]["id"].as_i64().unwrap();
        let (a, (b, _)) = tokio::join!(
            approve(&admin2_on_other, other.url(""), id),
            put(&admin_on_other, json!({ "retention_days": 500 })),
        );
        assert_eq!(b, 200, "round {round}");
        assert!(a == 204 || a == 409, "round {round}: approve {a}");
        // Either order ends at 500: the increase came after the approval
        // (30 → 500), or it cancelled the request first.
        assert_eq!(setting().await, 500, "round {round}");
        let (outcome, _) = request_outcome(&fx.db, id).await;
        assert_eq!(
            outcome.as_deref(),
            Some(if a == 204 { "approved" } else { "cancelled" }),
            "round {round}"
        );
    }

    // A pinned instance refuses to approve (it would ignore the value).
    let (s, body) = put(&fx.admin, json!({ "retention_days": 45 })).await;
    assert_eq!(s, 202);
    let pinned_id = body["retention_request"]["id"].as_i64().unwrap();
    let mut pinned = Server::spawn(
        &fx.db_url,
        &fx.redis_url,
        &[("CHECKGATE_AUDIT_RETENTION_DAYS", Some("0"))],
    )
    .await;
    let admin2_pinned = login(&pinned, "second@acme.test", PASSWORD).await;
    assert_eq!(
        approve(&admin2_pinned, pinned.url(""), pinned_id).await,
        409
    );
    assert_eq!(
        request_outcome(&fx.db, pinned_id).await.0,
        None,
        "still pending"
    );
    // The requester may withdraw it.
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/admin-grant-requests/{pinned_id}/reject")),
        None,
        204,
    )
    .await;
    assert_eq!(
        request_outcome(&fx.db, pinned_id).await.0.as_deref(),
        Some("cancelled")
    );
    // While the pinned instance runs, the unpinned one refuses changes too
    // (review M8, F7); once it has stopped, they are allowed again.
    let (s, body) = put(&fx.admin, json!({ "retention_days": 40 })).await;
    assert_eq!((s, body["code"].as_str()), (409, Some("operator_managed")));
    pinned.terminate();
    assert!(pinned.wait_exit(Duration::from_secs(30)).await.is_some());

    // A single enabled administrator cannot shorten it: the operator does.
    sqlx::query("UPDATE users SET disabled_at = NOW() WHERE email = 'second@acme.test'")
        .execute(&fx.db)
        .await
        .unwrap();
    let (s, body) = put(&fx.admin, json!({ "retention_days": 30 })).await;
    assert_eq!((s, body["code"].as_str()), (409, Some("approver_required")));
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("CHECKGATE_AUDIT_RETENTION_DAYS")
    );
    let (s, _) = put(&fx.admin, json!({ "retention_days": 3650 })).await;
    assert_eq!(s, 200, "a longer period still applies at once");
    drop((other, pinned));
}

/// Security review follow-ups (M7): expired retention requests are closed
/// with an audit event; an untenured approver and a demoted requester are
/// refused for this kind too; the session names the account id.
#[tokio::test]
async fn retention_request_edge_cases() {
    let Some(fx) = Fx::new("cg_audit_retention_edges", &[]).await else {
        return;
    };
    let me = request(&fx.admin, "GET", &fx.url("/api/auth/me"), None, 200).await;
    assert!(me["user_id"].as_i64().is_some(), "{me}");

    // An expired request is closed (audited) when the next one is filed.
    let first = request(
        &fx.admin,
        "PUT",
        &fx.url("/api/audit/settings"),
        Some(json!({ "retention_days": 90 })),
        202,
    )
    .await["retention_request"]["id"]
        .as_i64()
        .unwrap();
    sqlx::query(
        "UPDATE admin_grant_requests SET expires_at = NOW() - interval '1 minute' WHERE id = $1",
    )
    .bind(first)
    .execute(&fx.db)
    .await
    .unwrap();
    let mark = fx.mark().await;
    let second = request(
        &fx.admin,
        "PUT",
        &fx.url("/api/audit/settings"),
        Some(json!({ "retention_days": 90 })),
        202,
    )
    .await["retention_request"]["id"]
        .as_i64()
        .unwrap();
    assert_ne!(first, second, "an expired request is never reused");
    let closed: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM audit_events WHERE id > $1 AND action = 'admin.admin_grant.reject'",
    )
    .bind(mark)
    .fetch_all(&fx.db)
    .await
    .unwrap();
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert_eq!(
        (
            closed[0]["request_id"].as_i64(),
            closed[0]["reason"].as_str()
        ),
        (Some(first), Some("expired"))
    );

    // An administrator since less than a day before the request cannot approve.
    let fresh = fx.user("fresh@acme.test").await;
    grant_admin_with(&fx.db_url, fresh, false).await;
    let fresh_c = login(&fx.server, "fresh@acme.test", PASSWORD).await;
    let r = fresh_c
        .post(fx.url(&format!("/api/admin-grant-requests/{second}/approve")))
        .header("X-Checkgate-Request", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);

    // A requester who is no longer an administrator voids the request.
    sqlx::query("UPDATE users SET role = 'viewer' WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .execute(&fx.db)
        .await
        .unwrap();
    let r = fx
        .admin2
        .post(fx.url(&format!("/api/admin-grant-requests/{second}/approve")))
        .header("X-Checkgate-Request", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["code"], "requester_not_admin");
    let (_, settings) = get(&fx.admin2, &fx.url("/api/audit/settings")).await;
    assert_eq!(
        settings["retention_days"],
        Value::Null,
        "nothing was shortened"
    );
}

#[tokio::test]
async fn the_operator_can_pin_the_retention_period() {
    let Some(fx) = Fx::new(
        "cg_audit_operator",
        &[("CHECKGATE_AUDIT_RETENTION_DAYS", Some("0"))],
    )
    .await
    else {
        return;
    };
    let (_, s) = get(&fx.admin, &fx.url("/api/audit/settings")).await;
    assert_eq!(
        (s["source"].as_str(), s["editable"].as_bool()),
        (Some("operator"), Some(false))
    );
    assert_eq!(s["retention_days"], Value::Null, "0 keeps events forever");
    let r = fx
        .admin
        .put(fx.url("/api/audit/settings"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "retention_days": 30 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["code"], "operator_managed");
    // An invalid value stops the server at startup.
    let env = test_env().unwrap();
    let log = expect_startup_failure(
        &fx.db_url,
        &env.redis_url,
        &[("CHECKGATE_AUDIT_RETENTION_DAYS", Some("forever"))],
    )
    .await;
    assert!(log.contains("CHECKGATE_AUDIT_RETENTION_DAYS"), "{log}");
}

// ---------------------------------------------------------------------------
// M5 follow-up: incident response for service accounts; bootstrap
// ---------------------------------------------------------------------------

#[tokio::test]
async fn disabling_a_service_account_withdraws_what_it_left_waiting() {
    let Some(fx) = Fx::new("cg_audit_sa_incident", &[]).await else {
        return;
    };
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/projects/{}/environments/{}/require-approval",
            fx.project, fx.prod
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    fx.flag(&fx.prod, "gate").await;
    fx.flag(&fx.env, "timed").await;
    let sa = request(
        &fx.admin,
        "POST",
        &fx.url("/api/service-accounts"),
        Some(json!({ "name": "ci" })),
        201,
    )
    .await;
    let sa = id_of(&sa);
    request(
        &fx.admin,
        "PUT",
        &fx.url(&format!(
            "/api/service-accounts/{sa}/projects/{}",
            fx.project
        )),
        Some(json!({ "role": "editor" })),
        200,
    )
    .await;
    let token = |scope: &'static str| {
        let fx = &fx;
        let sa = sa.clone();
        async move {
            let t = request(
                &fx.admin,
                "POST",
                &fx.url(&format!("/api/service-accounts/{sa}/tokens")),
                Some(json!({ "name": scope, "scope": scope, "expires_in_days": 1 })),
                201,
            )
            .await;
            bearer_client(t["token"].as_str().unwrap())
        }
    };
    let bot = token("read_write").await;
    // It files a change (queued for approval) and schedules another.
    let cr = request(
        &bot,
        "PATCH",
        &fx.url(&format!("/api/environments/{}/flags/gate", fx.prod)),
        Some(json!({ "description": "from automation" })),
        202,
    )
    .await;
    let cr_id = cr["id"].as_i64().unwrap();
    request(
        &bot,
        "POST",
        &fx.url(&format!(
            "/api/environments/{}/flags/timed/scheduled-changes",
            fx.env
        )),
        Some(
            json!({ "scheduled_at": "2099-01-01T00:00:00Z", "patch": { "description": "later" } }),
        ),
        200,
    )
    .await;
    // Automation never approves, not even its own (M5): unchanged.
    let r = bot
        .post(fx.url(&format!(
            "/api/environments/{}/change-requests/{cr_id}/approve",
            fx.prod
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);

    // The administrator disables it.
    let out = request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{sa}/disable")),
        Some(json!({})),
        200,
    )
    .await;
    assert_eq!(out["change_requests_withdrawn"], 1);
    assert_eq!(out["scheduled_changes_cancelled"], 1);
    let (status, reason): (String, Option<String>) =
        sqlx::query_as("SELECT status, reason FROM change_requests WHERE id = $1")
            .bind(cr_id)
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!(status, "rejected");
    assert!(reason.unwrap().contains("disabled"));
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM scheduled_changes WHERE executed_at IS NULL")
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!(left, 0);
    // Nobody can approve it now; the flag did not change.
    let r = fx
        .admin2
        .post(fx.url(&format!(
            "/api/environments/{}/change-requests/{cr_id}/approve",
            fx.prod
        )))
        .header("X-Checkgate-Request", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    let flag = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/environments/{}/flags/gate", fx.prod)),
        None,
        200,
    )
    .await;
    assert_ne!(flag["description"], "from automation");
    let actions: Vec<(String, Value)> = sqlx::query_as(
        "SELECT action, details FROM audit_events WHERE action IN \
         ('change_request.reject', 'schedule.delete', 'admin.service_account.disable') ORDER BY id",
    )
    .fetch_all(&fx.db)
    .await
    .unwrap();
    let names: Vec<&str> = actions.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(
        names,
        [
            "change_request.reject",
            "schedule.delete",
            "admin.service_account.disable"
        ]
    );
    assert_eq!(actions[0].1["reason"], "service_account_disabled");

    // A request still pending from an older state (e.g. written while an
    // older binary ran) is refused at approval too.
    sqlx::query("UPDATE change_requests SET status = 'pending', reason = NULL WHERE id = $1")
        .bind(cr_id)
        .execute(&fx.db)
        .await
        .unwrap();
    let r = fx
        .admin2
        .post(fx.url(&format!(
            "/api/environments/{}/change-requests/{cr_id}/approve",
            fx.prod
        )))
        .header("X-Checkgate-Request", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "requester disabled");
    // Reactivating restores nothing: no token, no request, no schedule.
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{sa}/enable")),
        Some(json!({})),
        200,
    )
    .await;
    let r = bot.get(fx.url("/api/projects")).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM scheduled_changes WHERE executed_at IS NULL")
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!(left, 0);
    // A schedule that raced the disable (written after it) is cancelled by
    // the scheduler, never held for a reactivation.
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/service-accounts/{sa}/disable")),
        Some(json!({})),
        200,
    )
    .await;
    let raced: String = sqlx::query_scalar(
        "INSERT INTO scheduled_changes (environment_id, flag_key, scheduled_at, patch, created_by_user_id) \
         VALUES ($1::uuid, 'timed', NOW() - interval '1 minute', '{\"description\": \"raced\"}', $2) \
         RETURNING id::text",
    )
    .bind(&fx.env)
    .bind(sa.parse::<i64>().unwrap())
    .fetch_one(&fx.db)
    .await
    .unwrap();
    let mut cancelled = false;
    for _ in 0..90 {
        let left: i64 =
            sqlx::query_scalar("SELECT count(*) FROM scheduled_changes WHERE id = $1::uuid")
                .bind(&raced)
                .fetch_one(&fx.db)
                .await
                .unwrap();
        if left == 0 {
            cancelled = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(cancelled, "the scheduler cancels it within its 60 s tick");
    let (actor, reason): (String, Value) = sqlx::query_as(
        "SELECT actor_type, details->'reason' FROM audit_events \
         WHERE action = 'schedule.delete' AND target_id = $1",
    )
    .bind(&raced)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(
        (actor.as_str(), reason),
        ("system", json!("service_account_disabled"))
    );
    let flag = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/environments/{}/flags/timed", fx.env)),
        None,
        200,
    )
    .await;
    assert_ne!(flag["description"], "raced");

    // A deleted service account's request cannot be approved either.
    request(
        &fx.admin,
        "DELETE",
        &fx.url(&format!("/api/service-accounts/{sa}")),
        None,
        204,
    )
    .await;
    sqlx::query("UPDATE change_requests SET status = 'pending', reason = NULL WHERE id = $1")
        .bind(cr_id)
        .execute(&fx.db)
        .await
        .unwrap();
    let r = fx
        .admin2
        .post(fx.url(&format!(
            "/api/environments/{}/change-requests/{cr_id}/approve",
            fx.prod
        )))
        .header("X-Checkgate-Request", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "requester deleted");
}

#[tokio::test]
async fn bootstrap_applies_only_while_one_administrator_is_enabled() {
    let Some(env) = test_env() else {
        return;
    };
    let db_url = env.fresh_database("cg_audit_bootstrap").await;
    let vars = [("CHECKGATE_ADMIN_BOOTSTRAP", Some("allow"))];
    let server = Server::spawn(&db_url, &env.redis_url, &vars).await;
    let (admin, _, _) = complete_setup(&server).await;
    assert!(server.log().contains("CHECKGATE_ADMIN_BOOTSTRAP=allow"));
    // One administrator: the bootstrap path applies a promotion directly.
    let ann = request(
        &admin,
        "POST",
        &server.url("/api/users"),
        Some(json!({ "name": "Ann", "email": "ann@acme.test", "role": "viewer", "password": PASSWORD })),
        200,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let out = request(
        &admin,
        "PATCH",
        &server.url(&format!("/api/users/{ann}")),
        Some(json!({ "role": "admin" })),
        200,
    )
    .await;
    assert_eq!(out["bootstrap"], true);
    // Two administrators: the same instance files a request instead.
    let bo = request(
        &admin,
        "POST",
        &server.url("/api/users"),
        Some(json!({ "name": "Bo", "email": "bo@acme.test", "role": "viewer", "password": PASSWORD })),
        200,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    request(
        &admin,
        "PATCH",
        &server.url(&format!("/api/users/{bo}")),
        Some(json!({ "role": "admin" })),
        202,
    )
    .await;
    // Restarted with two administrators and the variable still set: the
    // server says to remove it.
    let server = server.restart(&db_url, &env.redis_url, &vars).await;
    assert!(
        server
            .log()
            .contains("remove CHECKGATE_ADMIN_BOOTSTRAP now"),
        "{}",
        server.log()
    );
    // M8 (review F6): back to one enabled administrator, the path does NOT
    // reopen. Disabling an administrator needs no second one, so before M8 a
    // single administrator could reopen it alone.
    let admin = login(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/users/{ann}/disable")),
        Some(json!({})),
        200,
    )
    .await;
    let out = request(
        &admin,
        "PATCH",
        &server.url(&format!("/api/users/{bo}")),
        Some(json!({ "role": "admin" })),
        409,
    )
    .await;
    assert_eq!(out["code"], "bootstrap_consumed", "{out}");
    let db = sqlx::PgPool::connect(&db_url).await.unwrap();
    let count = |action: &'static str, outcome: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_events WHERE action = $1 AND outcome = $2",
            )
            .bind(action)
            .bind(outcome)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(count("admin.admin_grant.bootstrap", "success").await, 1);
    // The refusal is audited, with its code.
    let refused: Value = sqlx::query_scalar(
        "SELECT details FROM audit_events WHERE action = 'admin.user.role.update' \
         AND outcome = 'denied' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(refused["code"], "bootstrap_consumed");

    // The operator re-arms it, deliberately: once per value, audited.
    let rearm = [
        ("CHECKGATE_ADMIN_BOOTSTRAP", Some("allow")),
        (
            "CHECKGATE_ADMIN_BOOTSTRAP_REARM",
            Some("incident-2026-12-13"),
        ),
    ];
    let server = server.restart(&db_url, &env.redis_url, &rearm).await;
    assert!(
        server
            .log()
            .contains("CHECKGATE_ADMIN_BOOTSTRAP_REARM applied"),
        "{}",
        server.log()
    );
    assert_eq!(
        count("admin.admin_grant.bootstrap_rearm", "success").await,
        1
    );
    let admin = login(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let out = request(
        &admin,
        "PATCH",
        &server.url(&format!("/api/users/{bo}")),
        Some(json!({ "role": "admin" })),
        200,
    )
    .await;
    assert_eq!(out["bootstrap"], true);
    assert_eq!(count("admin.admin_grant.bootstrap", "success").await, 2);
    // Restarted with the same value: nothing re-arms, the bootstrap stays
    // consumed (a variable left set is not a standing door).
    let server = server.restart(&db_url, &env.redis_url, &rearm).await;
    assert!(server.log().contains("already applied"), "{}", server.log());
    assert_eq!(
        count("admin.admin_grant.bootstrap_rearm", "success").await,
        1
    );
    // A new value while two administrators are enabled is refused, audited.
    let other = [
        ("CHECKGATE_ADMIN_BOOTSTRAP", Some("allow")),
        ("CHECKGATE_ADMIN_BOOTSTRAP_REARM", Some("another-value")),
    ];
    let server = server.restart(&db_url, &env.redis_url, &other).await;
    assert!(
        server
            .log()
            .contains("CHECKGATE_ADMIN_BOOTSTRAP_REARM refused"),
        "{}",
        server.log()
    );
    assert_eq!(
        count("admin.admin_grant.bootstrap_rearm", "denied").await,
        1
    );
    let (consumed, reason): (bool, Option<String>) =
        sqlx::query_as("SELECT consumed_at IS NOT NULL, consumed_reason FROM admin_bootstrap")
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(consumed);
    assert_eq!(reason.as_deref(), Some("bootstrap"));
    drop(server);
}

#[tokio::test]
async fn concurrent_bootstraps_apply_once() {
    let Some(env) = test_env() else {
        return;
    };
    let db_url = env.fresh_database("cg_audit_bootstrap_race").await;
    let vars = [
        ("CHECKGATE_ADMIN_BOOTSTRAP", Some("allow")),
        ("RATE_LIMIT_API_PER_MINUTE", Some("0")),
    ];
    let server = Server::spawn(&db_url, &env.redis_url, &vars).await;
    let (admin, _, _) = complete_setup(&server).await;
    let mut ids = Vec::new();
    for name in ["ann", "bo", "cy", "di"] {
        ids.push(
            request(
                &admin,
                "POST",
                &server.url("/api/users"),
                Some(json!({ "name": name, "email": format!("{name}@acme.test"),
                             "role": "viewer", "password": PASSWORD })),
                200,
            )
            .await["id"]
                .as_i64()
                .unwrap(),
        );
    }
    // Four promotions at once from the only administrator: before M8 the
    // live count was not locked and several could pass; now one bootstraps
    // and the others either file a request (a second administrator now
    // exists) or are refused.
    let calls = ids.iter().map(|id| {
        let admin = admin.clone();
        let url = server.url(&format!("/api/users/{id}"));
        async move {
            admin
                .patch(url)
                .header("X-Checkgate-Request", "true")
                .json(&json!({ "role": "admin" }))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    });
    let statuses = futures_util::future::join_all(calls).await;
    assert_eq!(
        statuses.iter().filter(|s| **s == 200).count(),
        1,
        "{statuses:?}"
    );
    let db = sqlx::PgPool::connect(&db_url).await.unwrap();
    let admins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(admins, 2, "{statuses:?}");
}

#[tokio::test]
async fn disabling_a_person_withdraws_what_they_left_waiting() {
    let Some(fx) = Fx::new("cg_audit_person_incident", &[]).await else {
        return;
    };
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/projects/{}/environments/{}/require-approval",
            fx.project, fx.prod
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    fx.flag(&fx.prod, "gate").await;
    fx.flag(&fx.env, "timed").await;
    let eve = fx.user("eve@acme.test").await;
    fx.member(&fx.project, eve, json!({ "role": "editor" }))
        .await;
    let eve_session = login(&fx.server, "eve@acme.test", PASSWORD).await;
    let cr = request(
        &eve_session,
        "PATCH",
        &fx.url(&format!("/api/environments/{}/flags/gate", fx.prod)),
        Some(json!({ "description": "from eve" })),
        202,
    )
    .await;
    let cr_id = cr["id"].as_i64().unwrap();
    request(
        &eve_session,
        "POST",
        &fx.url(&format!(
            "/api/environments/{}/flags/timed/scheduled-changes",
            fx.env
        )),
        Some(
            json!({ "scheduled_at": "2099-01-01T00:00:00Z", "patch": { "description": "later" } }),
        ),
        200,
    )
    .await;

    // Disabled during an incident: what she left waiting is withdrawn.
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/users/{eve}/disable")),
        Some(json!({})),
        200,
    )
    .await;
    let (status, reason): (String, Option<String>) =
        sqlx::query_as("SELECT status, reason FROM change_requests WHERE id = $1")
            .bind(cr_id)
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!(status, "rejected");
    assert!(reason.unwrap().contains("disabled"));
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM scheduled_changes WHERE executed_at IS NULL")
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!(left, 0);
    let (reason, by, disable): (Value, Value, Value) = sqlx::query_as(
        "SELECT r.details->'reason', r.details->'requested_by_user', d.details \
           FROM audit_events r, audit_events d \
          WHERE r.action = 'change_request.reject' AND d.action = 'admin.user.disable'",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(reason, json!("user_disabled"));
    assert_eq!(by, json!(eve));
    assert_eq!(disable["change_requests_withdrawn"], 1);
    assert_eq!(disable["scheduled_changes_cancelled"], 1);

    // A request left pending from an older state is refused at approval;
    // the refusal is audited.
    sqlx::query("UPDATE change_requests SET status = 'pending', reason = NULL WHERE id = $1")
        .bind(cr_id)
        .execute(&fx.db)
        .await
        .unwrap();
    let approve = fx.url(&format!(
        "/api/environments/{}/change-requests/{cr_id}/approve",
        fx.prod
    ));
    let r = fx
        .admin2
        .post(&approve)
        .header("X-Checkgate-Request", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "requester disabled");
    // Recorded at workspace level (M8 review L2): a refusal never writes
    // into a project's log on the caller's say-so.
    let denied: (Option<String>, Value) = sqlx::query_as(
        "SELECT environment_id::text, details FROM audit_events \
          WHERE action = 'change_request.approve' AND outcome = 'denied'",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(denied.0, None);
    assert_eq!(denied.1["status"], 409);

    // Reactivated: nothing revives (the request stays refused, no schedule).
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/users/{eve}/enable")),
        Some(json!({})),
        200,
    )
    .await;
    sqlx::query("UPDATE change_requests SET status = 'rejected' WHERE id = $1")
        .bind(cr_id)
        .execute(&fx.db)
        .await
        .unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM scheduled_changes WHERE executed_at IS NULL")
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!(left, 0);

    // A schedule of a deleted author (one that raced the delete, or was
    // written by an older binary) is cancelled by the scheduler, never
    // retried forever.
    request(
        &fx.admin,
        "DELETE",
        &fx.url(&format!("/api/users/{eve}")),
        None,
        204,
    )
    .await;
    let raced: String = sqlx::query_scalar(
        "INSERT INTO scheduled_changes (environment_id, flag_key, scheduled_at, patch, created_by_user_id) \
         VALUES ($1::uuid, 'timed', NOW() - interval '1 minute', '{\"description\": \"raced\"}', $2) \
         RETURNING id::text",
    )
    .bind(&fx.env)
    .bind(eve)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    let mut cancelled = false;
    for _ in 0..90 {
        let left: i64 =
            sqlx::query_scalar("SELECT count(*) FROM scheduled_changes WHERE id = $1::uuid")
                .bind(&raced)
                .fetch_one(&fx.db)
                .await
                .unwrap();
        if left == 0 {
            cancelled = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(cancelled, "the scheduler cancels it within its 60 s tick");
    let reason: Value = sqlx::query_scalar(
        "SELECT details->'reason' FROM audit_events \
         WHERE action = 'schedule.delete' AND target_id = $1",
    )
    .bind(&raced)
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(reason, json!("author_deleted"));
    let flag = request(
        &fx.admin,
        "GET",
        &fx.url(&format!("/api/environments/{}/flags/timed", fx.env)),
        None,
        200,
    )
    .await;
    assert_ne!(flag["description"], "raced");
}

// ---------------------------------------------------------------------------
// Rollback to the real v0.2.1 binary and re-upgrade
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rollback_and_reupgrade_keep_the_audit_log_as_written() {
    let Some(fx) = Fx::new("cg_audit_rollback", &[]).await else {
        return;
    };
    fx.flag(&fx.env, "before-rollback").await;
    let filed = request(
        &fx.admin,
        "PUT",
        &fx.url("/api/audit/settings"),
        Some(json!({ "retention_days": 400 })),
        202,
    )
    .await;
    request(
        &fx.admin2,
        "POST",
        &fx.url(&format!(
            "/api/admin-grant-requests/{}/approve",
            filed["retention_request"]["id"]
        )),
        None,
        204,
    )
    .await;
    // A pending request for a shorter period survives as a row, unused.
    request(
        &fx.admin,
        "PUT",
        &fx.url("/api/audit/settings"),
        Some(json!({ "retention_days": 90 })),
        202,
    )
    .await;
    let written: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, action FROM audit_events ORDER BY id")
            .fetch_all(&fx.db)
            .await
            .unwrap();
    assert!(written.iter().any(|(_, a)| a == "flag.create"));
    let Some(old_bin) = baseline_server_bin() else {
        return;
    };
    let Fx {
        server,
        db,
        db_url,
        redis_url,
        env,
        ..
    } = fx;
    drop(server);

    let script = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scripts/rollback/v0.3.0-to-v0.2.1.sql"),
    )
    .unwrap();
    let mut conn = db.acquire().await.unwrap();
    sqlx::raw_sql("SET checkgate.session_secret_rotated = 'yes'")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::raw_sql(&script).execute(&mut *conn).await.unwrap();
    drop(conn);

    // v0.2.1 runs on the rolled-back database and changes a flag: it writes
    // its flag history only (it does not know audit_events).
    let old = Server::spawn(&db_url, &redis_url, &[(SERVER_BIN, Some(old_bin.as_str()))]).await;
    let old_admin = login(&old, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    request(
        &old_admin,
        "POST",
        &old.url(&format!("/api/environments/{env}/flags")),
        Some(json!({ "key": "during-rollback", "is_enabled": false, "rollout_percentage": 0, "rules": [] })),
        200,
    )
    .await;
    drop(old);

    // Re-upgrade: migration 039 runs again (idempotent); every event written
    // before is there, unchanged, and nothing was made up for the 0.2.1 change.
    let new = Server::spawn(&db_url, &redis_url, &[]).await;
    let after: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, action FROM audit_events ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(after, written, "the audit log is kept as written");
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE tablename = 'audit_events' ORDER BY 1",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    for name in [
        "audit_events_time_id",
        "audit_events_action_time",
        "audit_events_environment_time",
    ] {
        assert!(indexes.iter().any(|i| i == name), "{name}: {indexes:?}");
    }
    assert!(!indexes.iter().any(|i| i == "audit_events_time"));
    let applied: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM _sqlx_migrations WHERE version = 20261218000039 AND success",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(applied, 1);
    // Migration 041 runs again too; the pending shorter period is still
    // pending (it expires after seven days).
    let applied: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM _sqlx_migrations WHERE version = 20261219000041 AND success",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(applied, 1);
    let admin = login(&new, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let (_, settings) = get(&admin, &new.url("/api/audit/settings")).await;
    assert_eq!(
        settings["retention_days"], 400,
        "the retention setting survives"
    );
    assert_eq!(settings["pending_reduction"]["retention_days"], 90);
    let (s, page) = get(&admin, &new.url("/api/audit/events?category=flags")).await;
    assert_eq!(s, 200);
    assert!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["target"]["id"] != "during-rollback")
    );
    // The flag history (0.2 API) has both changes.
    let history = request(
        &admin,
        "GET",
        &new.url(&format!("/api/environments/{env}/audit")),
        None,
        200,
    )
    .await;
    let keys: BTreeSet<&str> = history
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["flag_key"].as_str())
        .collect();
    assert!(
        keys.contains("before-rollback") && keys.contains("during-rollback"),
        "{keys:?}"
    );
}

// ---------------------------------------------------------------------------
// M8: running exports, the export window, refused reads, replica settings
// ---------------------------------------------------------------------------

/// Events of `project` ten minutes old (inside an export window), each with
/// about 1.5 KiB of details: enough that an export outruns every buffer
/// between the server and a client that stops reading.
async fn bulk_events(db: &sqlx::PgPool, project: &str, n: i64) {
    sqlx::query(
        "INSERT INTO audit_events (occurred_at, actor_type, action, outcome, target_id, project_id, details) \
         SELECT NOW() - interval '10 minutes', 'system', 'flag.update', 'success', g::text, $1::uuid, \
                jsonb_build_object('pad', repeat('x', 1500)) \
         FROM generate_series(1, $2) g",
    )
    .bind(project)
    .bind(n)
    .execute(db)
    .await
    .unwrap();
}

/// How an export a client read in two parts ended.
#[derive(Debug)]
struct Ended {
    /// Lines received (CSV: header included).
    lines: usize,
    /// The body ended abnormally (an incomplete transfer).
    broken: bool,
}

/// Reads the first chunk of `r`, runs `between`, waits `pause`, then reads
/// the rest.
async fn read_around<F: std::future::Future<Output = ()>>(
    mut r: reqwest::Response,
    between: F,
    pause: Duration,
) -> Ended {
    assert_eq!(r.status(), 200);
    let mut lines = 0usize;
    let first = r.chunk().await.unwrap().expect("a first chunk");
    lines += first.iter().filter(|b| **b == b'\n').count();
    between.await;
    tokio::time::sleep(pause).await;
    loop {
        match r.chunk().await {
            Ok(Some(c)) => lines += c.iter().filter(|b| **b == b'\n').count(),
            Ok(None) => {
                return Ended {
                    lines,
                    broken: false,
                };
            }
            Err(_) => {
                return Ended {
                    lines,
                    broken: true,
                };
            }
        }
    }
}

/// `(outcome, details.reason)` of the newest `audit.export` event that is
/// not a start.
async fn last_export_end(db: &sqlx::PgPool) -> (String, String) {
    sqlx::query_as(
        "SELECT outcome, details->>'reason' FROM audit_events \
         WHERE action = 'audit.export' AND details ? 'reason' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_running_export_ends_when_its_callers_access_ends() {
    let Some(fx) = Fx::new(
        "cg_audit_export_revoke",
        &[("SSE_SESSION_RECHECK_SECS", Some("1"))],
    )
    .await
    else {
        return;
    };
    const N: i64 = 30_000;
    bulk_events(&fx.db, &fx.project, N).await;
    let from = (time::OffsetDateTime::now_utc() - time::Duration::hours(1))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let project_url = fx.url(&format!(
        "/api/audit/export?format=ndjson&project_id={}&from={from}",
        fx.project
    ));
    let workspace_url = fx.url(&format!("/api/audit/export?format=ndjson&from={from}"));
    // Longer than SSE_SESSION_RECHECK_SECS: the next batch is re-checked.
    let pause = Duration::from_millis(2500);
    let total = |lines: usize| i64::try_from(lines).unwrap() >= N;

    // A project viewer, signed in.
    let fxr = &fx;
    let viewer = |n: u32| async move {
        let email = format!("viewer{n}@acme.test");
        let id = fxr.user(&email).await;
        fxr.member(&fxr.project, id, json!({ "role": "viewer" }))
            .await;
        (id, login(&fxr.server, &email, PASSWORD).await)
    };

    // Control: nothing changes, the whole export arrives, though the slow
    // client is re-checked several times. Meanwhile the same person cannot
    // start a second export, and someone else can.
    let (_, c) = viewer(0).await;
    let r = c.get(&project_url).send().await.unwrap();
    let ended = read_around(
        r,
        async {
            let (s, body) = get(&c, &project_url).await;
            assert_eq!((s, body["code"].as_str()), (429, Some("export_busy")));
            assert!(
                body["error"]
                    .as_str()
                    .unwrap()
                    .contains("already have an export")
            );
            let other = fx.admin.get(&project_url).send().await.unwrap();
            assert_eq!(other.status(), 200, "another caller's export");
            drop(other);
        },
        pause,
    )
    .await;
    assert!(!ended.broken && total(ended.lines), "{ended:?}");
    // The slot is free again once the body has ended.
    let again = c.get(&project_url).send().await.unwrap();
    assert_eq!(again.status(), 200);
    drop(again);
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Each way access can end while an export streams.
    let session_revoked = viewer(1).await;
    let disabled = viewer(2).await;
    let role_removed = viewer(3).await;
    let (token_owner, token_session) = viewer(4).await;
    let pat = request(
        &token_session,
        "POST",
        &fx.url("/api/tokens"),
        Some(json!({ "name": "siem", "scope": "read_only" })),
        200,
    )
    .await;
    let pat_c = bearer_client(pat["token"].as_str().unwrap());
    // Access through a group membership from a provider, expiring soon.
    let grouped_id = fx.user("grouped@acme.test").await;
    let grouped = login(&fx.server, "grouped@acme.test", PASSWORD).await;
    let provider: i64 = sqlx::query_scalar(
        "INSERT INTO identity_providers (slug, display_name, issuer, client_id) \
         VALUES ('ext', 'External', 'https://idp.example/ext', 'cg') RETURNING id",
    )
    .fetch_one(&fx.db)
    .await
    .unwrap();
    let group: i64 =
        sqlx::query_scalar("INSERT INTO groups (name) VALUES ('Auditors') RETURNING id")
            .fetch_one(&fx.db)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO group_project_roles (group_id, project_id, role_id) \
         VALUES ($1, $2::uuid, (SELECT id FROM roles WHERE builtin_key = 'viewer'))",
    )
    .bind(group)
    .bind(&fx.project)
    .execute(&fx.db)
    .await
    .unwrap();
    // A second workspace administrator, to be demoted.
    let demoted_id = fx.user("demoted@acme.test").await;
    grant_admin(&fx.db_url, demoted_id).await;
    let demoted = login(&fx.server, "demoted@acme.test", PASSWORD).await;

    let db = &fx.db;
    let sql = |q: &'static str, id: i64| async move {
        sqlx::query(q).bind(id).execute(db).await.unwrap();
    };
    for case in [
        "session revoked",
        "token revoked",
        "account disabled",
        "project role removed",
        "group membership expired",
        "administrator demoted",
    ] {
        let (r, between): (_, std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>) = match case
        {
            "session revoked" => (
                session_revoked.1.get(&project_url).send().await.unwrap(),
                Box::pin(sql(
                    "UPDATE user_sessions SET revoked_at = NOW() WHERE user_id = $1",
                    session_revoked.0,
                )),
            ),
            "token revoked" => (
                pat_c.get(&project_url).send().await.unwrap(),
                Box::pin(sql(
                    "UPDATE personal_access_tokens SET expires_at = NOW() WHERE user_id = $1",
                    token_owner,
                )),
            ),
            "account disabled" => (
                disabled.1.get(&project_url).send().await.unwrap(),
                Box::pin(sql(
                    "UPDATE users SET disabled_at = NOW() WHERE id = $1",
                    disabled.0,
                )),
            ),
            "project role removed" => {
                let url = fx.url(&format!(
                    "/api/projects/{}/members/{}",
                    fx.project, role_removed.0
                ));
                let admin = fx.admin.clone();
                (
                    role_removed.1.get(&project_url).send().await.unwrap(),
                    Box::pin(async move {
                        let r = admin
                            .delete(url)
                            .header("X-Checkgate-Request", "true")
                            .send()
                            .await
                            .unwrap();
                        assert!(r.status().is_success(), "{}", r.status());
                    }),
                )
            }
            "group membership expired" => {
                sqlx::query(
                    "INSERT INTO group_members (group_id, user_id, provider_id, expires_at) \
                         VALUES ($1, $2, $3, NOW() + interval '2 seconds')",
                )
                .bind(group)
                .bind(grouped_id)
                .bind(provider)
                .execute(&fx.db)
                .await
                .unwrap();
                (
                    grouped.get(&project_url).send().await.unwrap(),
                    // Nothing to do: the membership runs out by itself.
                    Box::pin(tokio::time::sleep(Duration::from_secs(2))),
                )
            }
            "administrator demoted" => (
                demoted.get(&workspace_url).send().await.unwrap(),
                Box::pin(sql(
                    "UPDATE users SET role = 'viewer' WHERE id = $1",
                    demoted_id,
                )),
            ),
            _ => unreachable!(),
        };
        let ended = read_around(r, between, pause).await;
        assert!(
            ended.broken,
            "{case}: the export must end abnormally: {ended:?}"
        );
        assert!(!total(ended.lines), "{case}: {ended:?}");
        // The early end is recorded (after the client saw it).
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            last_export_end(&fx.db).await,
            ("denied".to_string(), "access_ended".to_string()),
            "{case}"
        );
    }
}

#[tokio::test]
async fn an_export_ends_at_once_when_access_ends_on_another_instance() {
    let channel = format!("cg-audit-export-{}", std::process::id());
    let vars: [(&str, Option<&str>); 2] = [
        // No periodic re-check within the test: only the signal can end it.
        ("SSE_SESSION_RECHECK_SECS", Some("3600")),
        ("REDIS_CHANNEL", Some(&channel)),
    ];
    let Some(fx) = Fx::new("cg_audit_export_signal", &vars).await else {
        return;
    };
    let mut other_vars: Vec<(&str, Option<&str>)> = vec![
        ("RATE_LIMIT_AUTH_PER_MINUTE", Some("0")),
        ("RATE_LIMIT_API_PER_MINUTE", Some("0")),
        ("CHECKGATE_PUBLIC_URL", Some("https://checkgate.test")),
    ];
    other_vars.extend_from_slice(&vars);
    let other = Server::spawn(&fx.db_url, &fx.redis_url, &other_vars).await;
    const N: i64 = 30_000;
    bulk_events(&fx.db, &fx.project, N).await;
    let viewer = fx.user("viewer@acme.test").await;
    fx.member(&fx.project, viewer, json!({ "role": "viewer" }))
        .await;
    let c = login(&fx.server, "viewer@acme.test", PASSWORD).await;
    let from = (time::OffsetDateTime::now_utc() - time::Duration::hours(1))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let r = c
        .get(fx.url(&format!(
            "/api/audit/export?format=csv&project_id={}&from={from}",
            fx.project
        )))
        .send()
        .await
        .unwrap();
    // An administrator ends the viewer's sessions on the other instance.
    let admin = login(&other, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let revoke = async {
        let r = admin
            .delete(other.url(&format!("/api/users/{viewer}/sessions")))
            .header("X-Checkgate-Request", "true")
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{}", r.status());
    };
    let ended = read_around(r, revoke, Duration::from_secs(1)).await;
    assert!(ended.broken, "{ended:?}");
    assert!(i64::try_from(ended.lines).unwrap() < N, "{ended:?}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        last_export_end(&fx.db).await,
        ("denied".to_string(), "access_ended".to_string())
    );
}

#[tokio::test]
async fn an_open_transaction_holds_back_the_export_window() {
    let Some(fx) = Fx::new("cg_audit_horizon", &[]).await else {
        return;
    };
    let fmt = |t: time::OffsetDateTime| {
        t.format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    };
    // Another tool's session, idle in a transaction for the whole test (M8
    // review M3): it must not hold any export back.
    let mut other = <sqlx::PgConnection as sqlx::Connection>::connect(&format!(
        "{}?application_name=psql",
        fx.db_url
    ))
    .await
    .unwrap();
    let mut other_tx = sqlx::Connection::begin(&mut other).await.unwrap();
    let other_started: time::OffsetDateTime = sqlx::query_scalar("SELECT NOW()")
        .fetch_one(&mut *other_tx)
        .await
        .unwrap();
    // A change that has written its event but not committed yet, and stays
    // open longer than the minute an export keeps back, on a Checkgate
    // server's connection (same application name).
    let mut conn = <sqlx::PgConnection as sqlx::Connection>::connect(&format!(
        "{}?application_name=checkgate",
        fx.db_url
    ))
    .await
    .unwrap();
    let mut tx = sqlx::Connection::begin(&mut conn).await.unwrap();
    let started: time::OffsetDateTime = sqlx::query_scalar("SELECT NOW()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO audit_events (actor_type, action, outcome, target_id) \
         VALUES ('system', 'auth.login', 'success', 'late-commit')",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_secs(62)).await;
    let export = |from: String| {
        let url = fx.url(&format!("/api/audit/export?format=ndjson&from={from}"));
        let admin = fx.admin.clone();
        async move {
            let r = admin.get(url).send().await.unwrap();
            assert_eq!(r.status(), 200);
            let to = time::OffsetDateTime::parse(
                r.headers()["x-checkgate-export-to"].to_str().unwrap(),
                &time::format_description::well_known::Rfc3339,
            )
            .unwrap();
            (to, r.text().await.unwrap())
        }
    };
    let (to, body) = export(fmt(started - time::Duration::minutes(10))).await;
    assert!(
        to <= started,
        "the window ends before the open transaction started: {to} > {started}"
    );
    assert!(!body.contains("late-commit"));
    tx.commit().await.unwrap();
    // The next export, from where the last one ended, has the event.
    let (next_to, body) = export(fmt(to)).await;
    assert!(next_to > started);
    assert!(body.contains("late-commit"), "{body}");
    // And with no transaction open the window ends a minute before now.
    let lag = time::OffsetDateTime::now_utc() - next_to;
    assert!(
        lag >= time::Duration::seconds(59) && lag < time::Duration::seconds(120),
        "{lag}"
    );
    // The other tool's transaction, still open and older, held nothing back
    // (held, the window would end exactly at its start).
    assert!(
        next_to > other_started + time::Duration::seconds(1),
        "{next_to} held back by another tool's transaction ({other_started})"
    );
    other_tx.rollback().await.unwrap();
}

#[tokio::test]
async fn refused_audit_reads_are_recorded() {
    let Some(fx) = Fx::new("cg_audit_refused", &[]).await else {
        return;
    };
    let viewer = fx.user("viewer@acme.test").await;
    fx.member(&fx.project, viewer, json!({ "role": "viewer" }))
        .await;
    let c = login(&fx.server, "viewer@acme.test", PASSWORD).await;
    let from = "2026-01-01T00:00:00Z";
    let mark = fx.mark().await;
    for (path, status, code) in [
        // Another project: no access.
        (
            format!("/api/audit/events?project_id={}", fx.other_project),
            403,
            "forbidden",
        ),
        // Workspace-wide: administrators only.
        ("/api/audit/events".to_string(), 403, "project_required"),
        (
            format!("/api/audit/events/1?project_id={}", fx.other_project),
            403,
            "forbidden",
        ),
        (
            format!(
                "/api/audit/export?project_id={}&from={from}",
                fx.other_project
            ),
            403,
            "forbidden",
        ),
        (
            format!("/api/audit/export?from={from}"),
            403,
            "project_required",
        ),
        // Not a project id: answered, not recorded.
        (
            "/api/audit/events?project_id=nope".to_string(),
            404,
            "not_found",
        ),
        // Allowed: not recorded either (a search is not an event).
        (
            format!("/api/audit/events?project_id={}", fx.project),
            200,
            "",
        ),
    ] {
        let (s, body) = get(&c, &fx.url(&path)).await;
        assert_eq!(s, status, "{path}: {body}");
        if !code.is_empty() {
            assert_eq!(body["code"], code, "{path}");
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rows: Vec<(String, String, Option<i64>, Value)> = sqlx::query_as(
        "SELECT action, outcome, actor_id, details FROM audit_events WHERE id > $1 ORDER BY id",
    )
    .bind(mark)
    .fetch_all(&fx.db)
    .await
    .unwrap();
    let got: Vec<(&str, &str, Option<i64>, &str)> = rows
        .iter()
        .map(|(a, o, actor, d)| {
            (
                a.as_str(),
                o.as_str(),
                *actor,
                d["reason"].as_str().unwrap(),
            )
        })
        .collect();
    let v = Some(viewer);
    assert_eq!(
        got,
        vec![
            ("audit.search", "denied", v, "forbidden"),
            ("audit.search", "denied", v, "project_required"),
            ("audit.search", "denied", v, "forbidden"),
            ("audit.export", "denied", v, "forbidden"),
            ("audit.export", "denied", v, "project_required"),
        ]
    );
    assert_eq!(rows[0].3["project_id"], fx.other_project.as_str());
    // Recorded at workspace level: the other project's viewers do not see
    // who probed it, administrators do.
    let project: Option<String> =
        sqlx::query_scalar("SELECT project_id::text FROM audit_events WHERE id > $1 LIMIT 1")
            .bind(mark)
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!(project, None);
}

#[tokio::test]
async fn replicas_with_different_retention_settings_neither_purge_nor_allow_changes() {
    let Some(fx) = Fx::new(
        "cg_audit_pin_mismatch",
        &[
            ("ANALYTICS_RETENTION_INTERVAL_SECS", Some("1")),
            ("ANALYTICS_RETENTION_BATCH_SIZE", Some("100")),
        ],
    )
    .await
    else {
        return;
    };
    let pins = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT value FROM settings WHERE key LIKE 'audit_retention_pin:%' ORDER BY value",
        )
        .fetch_all(&fx.db)
        .await
        .unwrap()
    };
    // This instance records that it is not pinned.
    let own = pins().await;
    assert_eq!(own.len(), 1, "{own:?}");
    assert!(own[0].starts_with("none@"), "{own:?}");
    let (_, s) = get(&fx.admin, &fx.url("/api/audit/settings")).await;
    assert_eq!(s["editable"], true);

    // A replica started with CHECKGATE_AUDIT_RETENTION_DAYS=0 (keep forever).
    let mut other = Server::spawn(
        &fx.db_url,
        &fx.redis_url,
        &[
            ("RATE_LIMIT_AUTH_PER_MINUTE", Some("0")),
            ("RATE_LIMIT_API_PER_MINUTE", Some("0")),
            ("CHECKGATE_AUDIT_RETENTION_DAYS", Some("0")),
        ],
    )
    .await;
    let both = pins().await;
    assert_eq!(both.len(), 2, "{both:?}");
    assert!(both.iter().any(|p| p.starts_with("forever@")), "{both:?}");

    // The unpinned instance now refuses changes, like a pinned one.
    let (_, s) = get(&fx.admin, &fx.url("/api/audit/settings")).await;
    assert_eq!(s["editable"], false);
    let r = fx
        .admin
        .put(fx.url("/api/audit/settings"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "retention_days": 3650 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    assert_eq!(r.json::<Value>().await.unwrap()["code"], "operator_managed");

    // A workspace period set earlier (by hand here), and old events: the
    // unpinned instance would delete them, but the replicas disagree.
    sqlx::query("INSERT INTO settings (key, value) VALUES ('audit_retention_days', '30')")
        .execute(&fx.db)
        .await
        .unwrap();
    old_events(&fx.db, 50, 40).await;
    let old = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_events WHERE occurred_at < NOW() - interval '35 days'",
        )
        .fetch_one(&fx.db)
        .await
        .unwrap()
    };
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(old().await, 50, "no pass while the replicas disagree");
    assert!(
        fx.server
            .log()
            .contains("different CHECKGATE_AUDIT_RETENTION_DAYS"),
        "the unpinned instance says why"
    );

    // The pinned replica stops (gracefully): its record goes, and the
    // remaining instance applies the workspace period again.
    other.terminate();
    assert!(other.wait_exit(Duration::from_secs(30)).await.is_some());
    assert_eq!(pins().await.len(), 1);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while old().await > 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "no purge after the replica left"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let (_, s) = get(&fx.admin, &fx.url("/api/audit/settings")).await;
    assert_eq!(s["editable"], true);
}

/// M8 review M1: a disable skips rows an approval holds (SKIP LOCKED), so a
/// request can survive it. The approval that then refuses closes it, and a
/// reactivation withdraws whatever is still pending, so nothing revives.
/// The skipped row is simulated by disabling the account directly.
#[tokio::test]
async fn a_request_a_disable_skipped_is_closed_and_never_revives() {
    let Some(fx) = Fx::new("cg_audit_skipped_withdrawal", &[]).await else {
        return;
    };
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!(
            "/api/projects/{}/environments/{}/require-approval",
            fx.project, fx.prod
        )),
        Some(json!({ "require_approval": true })),
        200,
    )
    .await;
    fx.flag(&fx.prod, "gate").await;
    fx.flag(&fx.prod, "gate2").await;
    let eve = fx.user("eve@acme.test").await;
    fx.member(&fx.project, eve, json!({ "role": "editor" }))
        .await;
    let eve_session = login(&fx.server, "eve@acme.test", PASSWORD).await;
    let mut ids = Vec::new();
    for key in ["gate", "gate2"] {
        let cr = request(
            &eve_session,
            "PATCH",
            &fx.url(&format!("/api/environments/{}/flags/{key}", fx.prod)),
            Some(json!({ "description": "from eve" })),
            202,
        )
        .await;
        ids.push(cr["id"].as_i64().unwrap());
    }
    // Disabled without the route's withdrawal (as if it skipped the rows).
    sqlx::query("UPDATE users SET disabled_at = NOW() WHERE id = $1")
        .bind(eve)
        .execute(&fx.db)
        .await
        .unwrap();
    let status_of = |id: i64| {
        let db = fx.db.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT status FROM change_requests WHERE id = $1")
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    // The approval refuses and closes the request.
    let r = fx
        .admin2
        .post(fx.url(&format!(
            "/api/environments/{}/change-requests/{}/approve",
            fx.prod, ids[0]
        )))
        .header("X-Checkgate-Request", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    assert_eq!(status_of(ids[0]).await, "rejected");
    let (actor, reason): (String, Value) = sqlx::query_as(
        "SELECT actor_type, details->'reason' FROM audit_events \
         WHERE action = 'change_request.reject' AND target_id = $1",
    )
    .bind(ids[0].to_string())
    .fetch_one(&fx.db)
    .await
    .unwrap();
    assert_eq!(
        (actor.as_str(), reason),
        ("system", json!("requester_stopped"))
    );
    // Reactivating withdraws the other one before the account is back.
    assert_eq!(status_of(ids[1]).await, "pending");
    request(
        &fx.admin,
        "POST",
        &fx.url(&format!("/api/users/{eve}/enable")),
        Some(json!({})),
        200,
    )
    .await;
    assert_eq!(status_of(ids[1]).await, "rejected");
    let r = fx
        .admin2
        .post(fx.url(&format!(
            "/api/environments/{}/change-requests/{}/approve",
            fx.prod, ids[1]
        )))
        .header("X-Checkgate-Request", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);

    // The same for an administrator grant: the setup administrator asks to
    // promote someone, is then disabled directly; the tenured second
    // administrator's approval refuses and cancels the request.
    let ann = fx.user("ann@acme.test").await;
    let out = request(
        &fx.admin,
        "PATCH",
        &fx.url(&format!("/api/users/{ann}")),
        Some(json!({ "role": "admin" })),
        202,
    )
    .await;
    let grant = out["admin_grant_request"]["id"].as_i64().unwrap();
    sqlx::query("UPDATE users SET disabled_at = NOW() WHERE email = $1")
        .bind(ADMIN_EMAIL)
        .execute(&fx.db)
        .await
        .unwrap();
    let out = request(
        &fx.admin2,
        "POST",
        &fx.url(&format!("/api/admin-grant-requests/{grant}/approve")),
        None,
        409,
    )
    .await;
    assert_eq!(out["code"], "requester_not_admin");
    let outcome: Option<String> =
        sqlx::query_scalar("SELECT outcome FROM admin_grant_requests WHERE id = $1")
            .bind(grant)
            .fetch_one(&fx.db)
            .await
            .unwrap();
    assert_eq!(outcome.as_deref(), Some("cancelled"));
}
