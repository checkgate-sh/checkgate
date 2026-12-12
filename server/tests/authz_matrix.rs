#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a panic here is an assertion failure, not a DoS"
)]
//! Authorization equivalence matrix (v0.3.0 M1.0).
//!
//! Every HTTP route of the server, called by every kind of principal, must
//! answer the same status code as v0.2.1 did. The only exceptions are the
//! security corrections listed in [`INTENDED_CHANGES`], each with its reason.
//!
//! - **Routes** come from the source: [`every_route_has_a_matrix_case`] scans
//!   `server/src` for `.route(` calls and fails when a route has no case here,
//!   or a case names a route that no longer exists. A new route cannot ship
//!   without a row in the matrix.
//! - **Principals**: no credentials; an SDK key of the environment under test
//!   and of another environment; sessions of a project viewer, a member of
//!   another project only, a workspace `editor` with no membership, a
//!   project editor, a project admin and a workspace admin; and `read_only`,
//!   `propose` and `read_write` personal access tokens of the project editor
//!   and of the workspace admin.
//! - **Expected codes**: `authz_matrix_v0.2.1.txt`, recorded by running this
//!   test against the v0.2.1 binary:
//!
//!   ```text
//!   CHECKGATE_TEST_SERVER_BIN=/path/to/v0.2.1/server \
//!   CHECKGATE_AUTHZ_MATRIX_RECORD=server/tests/authz_matrix_v0.2.1.txt \
//!     cargo test -p server --test authz_matrix
//!   ```
//!
//! Each cell that changes something gets a fresh target (a new flag to
//! delete, a new user to remove, …), created by the workspace admin, so the
//! outcome of one cell never depends on another.
//!
//! Needs PostgreSQL and Redis like the other integration suites
//! (`CHECKGATE_TEST_DATABASE_URL`, `CHECKGATE_TEST_REDIS_URL`); the route
//! coverage test needs neither.

mod common;

use common::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

const BASELINE_FILE: &str = "tests/authz_matrix_v0.2.1.txt";
/// Expected codes for routes v0.2.1 did not have, recorded from the release
/// that added them and reviewed row by row (`CHECKGATE_AUTHZ_MATRIX_RECORD_ADDITIONS`).
/// It never overrides a v0.2.1 row: a row in both files is an error.
const ADDITIONS_FILE: &str = "tests/authz_matrix_additions.txt";

/// Cells whose status differs from v0.2.1 on purpose:
/// `(row, principal, v0.2.1 status, current status, reason)`.
///
/// M3 (decision D-07): a project `admin` assigned **after** the upgrade is
/// the new built-in Project admin, which may manage the project's members,
/// environments and SDK keys. In v0.2.1 the same assignment gave an editor's
/// rights (S-05). Existing project admins are migrated to `editor` and keep
/// exactly their v0.2.1 rights (`rbac_migration.rs`); the matrix assigns
/// `admin` through the API, so it sees the new role.
const INTENDED_CHANGES: &[(&str, &str, &str, &str, &str)] = &[
    (
        "POST /api/projects/{id}/members",
        "p_admin",
        "403",
        "200",
        D07,
    ),
    (
        "POST /api/projects/{id}/members",
        "pa_rw",
        "403",
        "200",
        D07,
    ),
    (
        "PATCH /api/projects/{id}/members/{user_id}",
        "p_admin",
        "403",
        "204",
        D07,
    ),
    (
        "PATCH /api/projects/{id}/members/{user_id}",
        "pa_rw",
        "403",
        "204",
        D07,
    ),
    (
        "DELETE /api/projects/{id}/members/{user_id}",
        "p_admin",
        "403",
        "204",
        D07,
    ),
    (
        "DELETE /api/projects/{id}/members/{user_id}",
        "pa_rw",
        "403",
        "204",
        D07,
    ),
    (
        "POST /api/projects/{project_id}/environments",
        "p_admin",
        "403",
        "200",
        D07,
    ),
    (
        "POST /api/projects/{project_id}/environments",
        "pa_rw",
        "403",
        "200",
        D07,
    ),
    (
        "DELETE /api/projects/{project_id}/environments/{env_id}",
        "p_admin",
        "403",
        "204",
        D07,
    ),
    (
        "DELETE /api/projects/{project_id}/environments/{env_id}",
        "pa_rw",
        "403",
        "204",
        D07,
    ),
    (
        "POST /api/projects/{project_id}/environments/{env_id}/default",
        "p_admin",
        "403",
        "200",
        D07,
    ),
    (
        "POST /api/projects/{project_id}/environments/{env_id}/default",
        "pa_rw",
        "403",
        "200",
        D07,
    ),
    (
        "POST /api/projects/{project_id}/environments/{env_id}/require-approval",
        "p_admin",
        "403",
        "200",
        D07,
    ),
    (
        "POST /api/projects/{project_id}/environments/{env_id}/require-approval",
        "pa_rw",
        "403",
        "200",
        D07,
    ),
    (
        "POST /api/projects/{project_id}/keys",
        "p_admin",
        "403",
        "200",
        D07,
    ),
    (
        "POST /api/projects/{project_id}/keys",
        "pa_rw",
        "403",
        "200",
        D07,
    ),
    (
        "DELETE /api/projects/{project_id}/keys/{id}",
        "p_admin",
        "403",
        "204",
        D07,
    ),
    (
        "DELETE /api/projects/{project_id}/keys/{id}",
        "pa_rw",
        "403",
        "204",
        D07,
    ),
];

const D07: &str = "D-07: a project admin assigned after 0.3.0 is the delegated Project admin";

// ---------------------------------------------------------------------------
// Principals
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum P {
    Anon,
    SdkEnv,
    SdkOtherEnv,
    SdkForeign,
    SdkLegacy,
    Viewer,
    Outsider,
    WsEditor,
    Editor,
    ProjectAdmin,
    Admin,
    EditorRo,
    EditorPropose,
    EditorRw,
    AdminRo,
    AdminPropose,
    AdminRw,
    ViewerRw,
    OutsiderRw,
    ProjectAdminRw,
    // M4: access only through a group's role in the project. Not columns of
    // the recorded tables: `group_grants_answer_like_direct_roles` compares
    // each with its direct twin ([`GROUP_TWINS`]).
    GroupViewer,
    GroupEditor,
    GroupProjectAdmin,
    GroupEditorRw,
    // M5: service-account tokens holding a role in the project. Not columns
    // either: `service_accounts_answer_like_their_role_within_the_ceiling`
    // compares each with the person's token of the same role and scope
    // ([`SERVICE_TWINS`]).
    SaViewerRw,
    SaEditorRo,
    SaEditorPropose,
    SaEditorRw,
    SaProjectAdminRw,
}

/// Service-account principals and the personal token of the same project
/// role and scope each must answer like, except where a service account is
/// refused on purpose ([`SERVICE_REFUSALS`]).
const SERVICE_TWINS: [(P, P); 5] = [
    (P::SaViewerRw, P::ViewerRw),
    (P::SaEditorRo, P::EditorRo),
    (P::SaEditorPropose, P::EditorPropose),
    (P::SaEditorRw, P::EditorRw),
    (P::SaProjectAdminRw, P::ProjectAdminRw),
];

/// Rows where a service account is refused (401, 403 or 404) although a
/// person's token of the same role and scope is not (decision M5-1):
/// `(row, reason)`. A service account is never allowed more than its twin
/// anywhere.
const SERVICE_REFUSALS: &[(&str, &str)] = &[
    ("POST /api/tokens", PEOPLE_ONLY),
    ("DELETE /api/tokens/{id} [editor's token]", PEOPLE_ONLY),
    ("GET /api/account/sessions", PEOPLE_ONLY),
    ("DELETE /api/account/sessions/{id}", PEOPLE_ONLY),
    ("POST /api/account/sessions/revoke-all", PEOPLE_ONLY),
    ("POST /api/account/password", PEOPLE_ONLY),
    ("GET /api/account/identities", PEOPLE_ONLY),
    ("POST /api/account/identities/link", PEOPLE_ONLY),
    ("DELETE /api/account/identities/{id}", PEOPLE_ONLY),
    ("POST /api/account/reauthenticate", PEOPLE_ONLY),
    ("POST /api/account/reauthenticate/sso", PEOPLE_ONLY),
    (
        "POST /api/environments/{env_id}/change-requests/{id}/approve [others]",
        NEVER_REVIEWS,
    ),
    (
        "POST /api/environments/{env_id}/change-requests/{id}/reject [others]",
        NEVER_REVIEWS,
    ),
    ("POST /api/projects/{id}/members", CEILING),
    ("PATCH /api/projects/{id}/members/{user_id}", CEILING),
    ("DELETE /api/projects/{id}/members/{user_id}", CEILING),
    ("GET /api/projects/{id}/member-candidates", CEILING),
    ("PUT /api/projects/{id}/groups/{group_id}", CEILING),
    ("DELETE /api/projects/{id}/groups/{group_id}", CEILING),
    ("GET /api/projects/{id}/group-candidates", CEILING),
    ("GET /api/projects/{id}/access", CEILING),
    ("PATCH /api/projects/{id}", CEILING),
    ("DELETE /api/projects/{id}", CEILING),
    ("POST /api/projects/{project_id}/environments", CEILING),
    (
        "DELETE /api/projects/{project_id}/environments/{env_id}",
        CEILING,
    ),
    (
        "POST /api/projects/{project_id}/environments/{env_id}/default",
        CEILING,
    ),
    (
        "POST /api/projects/{project_id}/environments/{env_id}/require-approval",
        CEILING,
    ),
    (
        "POST /api/projects/{project_id}/environments/{env_id}/protected",
        CEILING,
    ),
    ("POST /api/projects/{project_id}/keys", CEILING),
    ("DELETE /api/projects/{project_id}/keys/{id}", CEILING),
];
const PEOPLE_ONLY: &str = "a route for people (own tokens, My account): a service account has none";
const NEVER_REVIEWS: &str = "a service account never approves or rejects a change request";
const CEILING: &str =
    "the service-account ceiling: no members, SDK keys, environments or project management";

/// Group-derived principals and the direct-membership principal each must
/// answer exactly like.
const GROUP_TWINS: [(P, P); 4] = [
    (P::GroupViewer, P::Viewer),
    (P::GroupEditor, P::Editor),
    (P::GroupProjectAdmin, P::ProjectAdmin),
    (P::GroupEditorRw, P::EditorRw),
];

/// Cells where a group twin answers differently on purpose:
/// `(row, group principal, reason)`.
const GROUP_DIFFERENCES: &[(&str, &str, &str)] = &[
    (
        "DELETE /api/tokens/{id} [editor's token]",
        "g_ed_rw",
        "the token belongs to the direct editor: their own for ed_rw, someone else's (404) for the group twin",
    ),
    (
        "DELETE /api/tokens/{id} [editor's token]",
        "g_editor",
        "the same: the direct editor deletes their own token, the group twin someone else's (404)",
    ),
];

/// Rows whose `200` list holds the caller's own items (not access to shared
/// data): twins compare the status only, not the count.
const OWN_ITEM_LISTS: &[&str] = &["GET /api/tokens"];

const PRINCIPALS: [P; 20] = [
    P::Anon,
    P::SdkEnv,
    P::SdkOtherEnv,
    P::SdkForeign,
    P::SdkLegacy,
    P::Viewer,
    P::Outsider,
    P::WsEditor,
    P::Editor,
    P::ProjectAdmin,
    P::Admin,
    P::EditorRo,
    P::EditorPropose,
    P::EditorRw,
    P::AdminRo,
    P::AdminPropose,
    P::AdminRw,
    P::ViewerRw,
    P::OutsiderRw,
    P::ProjectAdminRw,
];

/// The account behind a principal, for cases about "my own" requests.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Owner {
    Editor,
    ProjectAdmin,
    Admin,
}

impl P {
    fn name(self) -> &'static str {
        match self {
            P::Anon => "anon",
            P::SdkEnv => "sdk_env",
            P::SdkOtherEnv => "sdk_other",
            P::SdkForeign => "sdk_foreign",
            P::SdkLegacy => "sdk_legacy",
            P::Viewer => "viewer",
            P::Outsider => "outsider",
            P::WsEditor => "ws_editor",
            P::Editor => "editor",
            P::ProjectAdmin => "p_admin",
            P::Admin => "admin",
            P::EditorRo => "ed_ro",
            P::EditorPropose => "ed_prop",
            P::EditorRw => "ed_rw",
            P::AdminRo => "ad_ro",
            P::AdminPropose => "ad_prop",
            P::AdminRw => "ad_rw",
            P::ViewerRw => "vw_rw",
            P::OutsiderRw => "out_rw",
            P::ProjectAdminRw => "pa_rw",
            P::GroupViewer => "g_viewer",
            P::GroupEditor => "g_editor",
            P::GroupProjectAdmin => "g_padmin",
            P::GroupEditorRw => "g_ed_rw",
            P::SaViewerRw => "sa_vw_rw",
            P::SaEditorRo => "sa_ed_ro",
            P::SaEditorPropose => "sa_ed_prop",
            P::SaEditorRw => "sa_ed_rw",
            P::SaProjectAdminRw => "sa_pa_rw",
        }
    }

    fn owner(self) -> Option<Owner> {
        match self {
            P::Editor | P::EditorRo | P::EditorPropose | P::EditorRw => Some(Owner::Editor),
            P::ProjectAdmin | P::ProjectAdminRw => Some(Owner::ProjectAdmin),
            P::Admin | P::AdminRo | P::AdminPropose | P::AdminRw => Some(Owner::Admin),
            _ => None,
        }
    }

    /// The address of the account behind a session or token principal.
    fn account(self) -> Option<&'static str> {
        match self {
            P::Viewer | P::ViewerRw => Some("viewer@acme.test"),
            P::Outsider | P::OutsiderRw => Some("outsider@acme.test"),
            P::WsEditor => Some("wseditor@acme.test"),
            P::Editor | P::EditorRo | P::EditorPropose | P::EditorRw => Some("editor@acme.test"),
            P::ProjectAdmin | P::ProjectAdminRw => Some("padmin@acme.test"),
            P::Admin | P::AdminRo | P::AdminPropose | P::AdminRw => Some("admin2@acme.test"),
            P::GroupViewer => Some("gviewer@acme.test"),
            P::GroupEditor | P::GroupEditorRw => Some("geditor@acme.test"),
            P::GroupProjectAdmin => Some("gpadmin@acme.test"),
            _ => None,
        }
    }

    fn is_session(self) -> bool {
        matches!(
            self,
            P::Viewer
                | P::Outsider
                | P::WsEditor
                | P::Editor
                | P::ProjectAdmin
                | P::Admin
                | P::GroupViewer
                | P::GroupEditor
                | P::GroupProjectAdmin
        )
    }
}

// ---------------------------------------------------------------------------
// Cases
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mount {
    /// Mounted at the root of the API port.
    Root,
    /// Nested under `/api`.
    Api,
    /// Nested under `/api/auth`.
    ApiAuth,
    /// The separate `METRICS_ADDR` listener.
    Metrics,
}

impl Mount {
    fn prefix(self) -> &'static str {
        match self {
            Mount::Root | Mount::Metrics => "",
            Mount::Api => "/api",
            Mount::ApiAuth => "/api/auth",
        }
    }
}

struct Case {
    method: &'static str,
    /// The path exactly as written in the `.route(` call.
    route: &'static str,
    mount: Mount,
    /// Distinguishes several rows for one route (`own`, `others`).
    variant: &'static str,
}

impl Case {
    fn row(&self) -> String {
        let mut row = format!("{} {}{}", self.method, self.mount.prefix(), self.route);
        if !self.variant.is_empty() {
            row.push_str(&format!(" [{}]", self.variant));
        }
        if self.mount == Mount::Metrics {
            row.push_str(" (metrics listener)");
        }
        row
    }
}

const fn c(method: &'static str, route: &'static str, mount: Mount) -> Case {
    Case {
        method,
        route,
        mount,
        variant: "",
    }
}

const fn v(method: &'static str, route: &'static str, variant: &'static str) -> Case {
    Case {
        method,
        route,
        mount: Mount::Api,
        variant,
    }
}

use Mount::{Api, ApiAuth, Metrics, Root};

/// Every route, in the order the matrix runs them. Sign-in and logout run
/// last: from M1a on both end the session the principal presented.
const CASES: &[Case] = &[
    // Root and public routes.
    c("GET", "/health", Root),
    c("GET", "/health/live", Root),
    c("GET", "/health/ready", Root),
    c("GET", "/stream", Root),
    c("GET", "/flags/snapshot", Root),
    c("GET", "/metrics", Metrics),
    c("GET", "/me", ApiAuth),
    c("GET", "/workspace", ApiAuth),
    c("GET", "/setup/key", Api),
    c("POST", "/setup/complete", Api),
    // Workspace.
    c("GET", "/health/connections", Api),
    c("GET", "/health/environments", Api),
    c("GET", "/users", Api),
    c("POST", "/users", Api),
    c("DELETE", "/users/{id}", Api),
    // v0.3.0 M1a: account lifecycle and sessions (expected codes in
    // ADDITIONS_FILE).
    c("POST", "/users/{id}/disable", Api),
    c("POST", "/users/{id}/enable", Api),
    c("GET", "/users/{id}/sessions", Api),
    c("DELETE", "/users/{id}/sessions", Api),
    c("DELETE", "/users/{id}/sessions/{session_id}", Api),
    c("GET", "/account/sessions", Api),
    c("DELETE", "/account/sessions/{id}", Api),
    v("DELETE", "/account/sessions/{id}", "others"),
    // v0.3.0 M1b: OpenID Connect (expected codes in ADDITIONS_FILE).
    c("GET", "/providers", ApiAuth),
    c("GET", "/oidc/{slug}/start", ApiAuth),
    c("GET", "/oidc/{slug}/callback", ApiAuth),
    c("GET", "/identity-providers", Api),
    c("POST", "/identity-providers", Api),
    c("PATCH", "/identity-providers/{id}", Api),
    c("DELETE", "/identity-providers/{id}", Api),
    c("POST", "/identity-providers/{id}/test", Api),
    c("GET", "/account/identities", Api),
    c("POST", "/account/identities/link", Api),
    c("DELETE", "/account/identities/{id}", Api),
    // v0.3.0 M2: presets, enforcement, emergency access, invites,
    // re-authentication (expected codes in ADDITIONS_FILE).
    c("GET", "/identity-providers/presets", Api),
    c("GET", "/identity-providers/test-result", Api),
    c("POST", "/identity-providers/{id}/test-sign-in", Api),
    c("GET", "/sso/policy", Api),
    c("PUT", "/sso/policy", Api),
    c("PUT", "/users/{id}/emergency-access", Api),
    c("POST", "/users/{id}/sso-invites", Api),
    c("POST", "/account/reauthenticate", Api),
    c("POST", "/account/reauthenticate/sso", Api),
    c("POST", "/sso-invite/start", ApiAuth),
    // v0.3.0 M3: workspace roles, custom roles, protection, the member
    // picker (expected codes in ADDITIONS_FILE).
    c("PATCH", "/users/{id}", Api),
    c("GET", "/permissions", Api),
    c("GET", "/roles", Api),
    c("GET", "/roles/{id}/assignments", Api),
    c("POST", "/roles", Api),
    c("PATCH", "/roles/{id}", Api),
    c("DELETE", "/roles/{id}", Api),
    c("POST", "/roles/{id}/duplicate", Api),
    c("GET", "/projects/{id}/member-candidates", Api),
    c("GET", "/tokens", Api),
    c("POST", "/tokens", Api),
    v("DELETE", "/tokens/{id}", "editor's token"),
    // v0.3.0 M4: groups, group grants, effective access, provider group
    // mappings and provisioning, administrator recovery (expected codes in
    // ADDITIONS_FILE).
    c("GET", "/groups", Api),
    c("POST", "/groups", Api),
    c("GET", "/groups/{id}", Api),
    c("PATCH", "/groups/{id}", Api),
    c("DELETE", "/groups/{id}", Api),
    c("POST", "/groups/{id}/members", Api),
    c("DELETE", "/groups/{id}/members/{user_id}", Api),
    c("GET", "/users/{id}/access", Api),
    c("DELETE", "/users/{id}/external-groups", Api),
    c("GET", "/projects/{id}/groups", Api),
    c("PUT", "/projects/{id}/groups/{group_id}", Api),
    c("DELETE", "/projects/{id}/groups/{group_id}", Api),
    c("GET", "/projects/{id}/group-candidates", Api),
    c("GET", "/projects/{id}/access", Api),
    c("GET", "/identity-providers/{id}/provisioning", Api),
    c("PUT", "/identity-providers/{id}/provisioning", Api),
    c("POST", "/identity-providers/{id}/group-mappings", Api),
    c(
        "DELETE",
        "/identity-providers/{id}/group-mappings/{mapping_id}",
        Api,
    ),
    c("GET", "/sso-recovery-requests", Api),
    c("POST", "/sso-recovery-requests/{id}/approve", Api),
    c("POST", "/sso-recovery-requests/{id}/reject", Api),
    // v0.3.0 M5: service accounts, administrator token revocation,
    // two-person administrator grants (expected codes in ADDITIONS_FILE).
    c("GET", "/service-accounts", Api),
    c("POST", "/service-accounts", Api),
    c("GET", "/service-accounts/{id}", Api),
    c("PATCH", "/service-accounts/{id}", Api),
    c("DELETE", "/service-accounts/{id}", Api),
    c("POST", "/service-accounts/{id}/disable", Api),
    c("POST", "/service-accounts/{id}/enable", Api),
    c("PUT", "/service-accounts/{id}/projects/{project_id}", Api),
    c(
        "DELETE",
        "/service-accounts/{id}/projects/{project_id}",
        Api,
    ),
    c("POST", "/service-accounts/{id}/tokens", Api),
    c("DELETE", "/service-accounts/{id}/tokens", Api),
    c("DELETE", "/service-accounts/{id}/tokens/{token_id}", Api),
    c(
        "POST",
        "/service-accounts/{id}/tokens/{token_id}/rotate",
        Api,
    ),
    c("GET", "/users/{id}/tokens", Api),
    c("DELETE", "/users/{id}/tokens", Api),
    c("DELETE", "/users/{id}/tokens/{token_id}", Api),
    c("GET", "/admin-grant-requests", Api),
    c("POST", "/admin-grant-requests/{id}/approve", Api),
    c("POST", "/admin-grant-requests/{id}/reject", Api),
    // Projects, members, environments, SDK keys.
    c("GET", "/projects", Api),
    c("POST", "/projects", Api),
    c("GET", "/projects/{id}", Api),
    c("PATCH", "/projects/{id}", Api),
    c("DELETE", "/projects/{id}", Api),
    c("GET", "/projects/{id}/members", Api),
    c("POST", "/projects/{id}/members", Api),
    c("PATCH", "/projects/{id}/members/{user_id}", Api),
    c("DELETE", "/projects/{id}/members/{user_id}", Api),
    c("GET", "/projects/{project_id}/environments", Api),
    c("POST", "/projects/{project_id}/environments", Api),
    c(
        "DELETE",
        "/projects/{project_id}/environments/{env_id}",
        Api,
    ),
    c(
        "POST",
        "/projects/{project_id}/environments/{env_id}/default",
        Api,
    ),
    c(
        "POST",
        "/projects/{project_id}/environments/{env_id}/require-approval",
        Api,
    ),
    // v0.3.0 M3 (expected codes in ADDITIONS_FILE). After the list row: it
    // creates environments.
    c(
        "POST",
        "/projects/{project_id}/environments/{env_id}/protected",
        Api,
    ),
    c("GET", "/projects/{project_id}/keys", Api),
    c("POST", "/projects/{project_id}/keys", Api),
    c("DELETE", "/projects/{project_id}/keys/{id}", Api),
    // Flags.
    c("GET", "/environments/{env_id}/flags", Api),
    c("POST", "/environments/{env_id}/flags", Api),
    c("GET", "/environments/{env_id}/flags/{key}", Api),
    c("PATCH", "/environments/{env_id}/flags/{key}", Api),
    c("DELETE", "/environments/{env_id}/flags/{key}", Api),
    c("POST", "/environments/{env_id}/flags/{key}/promote", Api),
    c("POST", "/environments/{env_id}/flags/{key}/archive", Api),
    c("POST", "/environments/{env_id}/flags/{key}/unarchive", Api),
    c("POST", "/environments/{env_id}/flags/{key}/evaluate", Api),
    c(
        "GET",
        "/environments/{env_id}/flags/{key}/scheduled-changes",
        Api,
    ),
    c(
        "POST",
        "/environments/{env_id}/flags/{key}/scheduled-changes",
        Api,
    ),
    c("GET", "/environments/{env_id}/scheduled-changes", Api),
    c(
        "DELETE",
        "/environments/{env_id}/scheduled-changes/{id}",
        Api,
    ),
    c("GET", "/environments/{env_id}/audit", Api),
    // Change requests: a request of another editor, and the caller's own.
    c("GET", "/environments/{env_id}/change-requests", Api),
    v(
        "POST",
        "/environments/{env_id}/change-requests/{id}/approve",
        "others",
    ),
    v(
        "POST",
        "/environments/{env_id}/change-requests/{id}/approve",
        "own",
    ),
    v(
        "POST",
        "/environments/{env_id}/change-requests/{id}/reject",
        "others",
    ),
    v(
        "DELETE",
        "/environments/{env_id}/change-requests/{id}",
        "others",
    ),
    v(
        "DELETE",
        "/environments/{env_id}/change-requests/{id}",
        "own",
    ),
    // Segments.
    c("GET", "/environments/{env_id}/segments", Api),
    c("POST", "/environments/{env_id}/segments", Api),
    c("GET", "/environments/{env_id}/segments/{key}", Api),
    c("PATCH", "/environments/{env_id}/segments/{key}", Api),
    c("DELETE", "/environments/{env_id}/segments/{key}", Api),
    // Experiments.
    c("GET", "/environments/{env_id}/experiments", Api),
    c("POST", "/environments/{env_id}/experiments", Api),
    c("GET", "/environments/{env_id}/experiments/{key}", Api),
    c("PATCH", "/environments/{env_id}/experiments/{key}", Api),
    c("DELETE", "/environments/{env_id}/experiments/{key}", Api),
    c(
        "GET",
        "/environments/{env_id}/experiments/{key}/results",
        Api,
    ),
    // Analytics.
    c("GET", "/environments/{env_id}/impressions", Api),
    c("POST", "/environments/{env_id}/impressions", Api),
    c("GET", "/environments/{env_id}/impressions/stats", Api),
    c("GET", "/environments/{env_id}/impressions/exposure", Api),
    c("POST", "/environments/{env_id}/events", Api),
    c("GET", "/environments/{env_id}/events/keys", Api),
    // Webhooks and chat integrations.
    c("GET", "/environments/{env_id}/webhooks", Api),
    c("POST", "/environments/{env_id}/webhooks", Api),
    c("PATCH", "/environments/{env_id}/webhooks/{id}", Api),
    c("DELETE", "/environments/{env_id}/webhooks/{id}", Api),
    c(
        "GET",
        "/environments/{env_id}/webhooks/{id}/deliveries",
        Api,
    ),
    c("GET", "/environments/{env_id}/integrations", Api),
    c("POST", "/environments/{env_id}/integrations", Api),
    c("PATCH", "/environments/{env_id}/integrations/{id}", Api),
    c("DELETE", "/environments/{env_id}/integrations/{id}", Api),
    c(
        "GET",
        "/environments/{env_id}/integrations/{id}/deliveries",
        Api,
    ),
    c("POST", "/environments/{env_id}/integrations/{id}/test", Api),
    // Last: see above. A password change and "sign out everywhere" end every
    // session of the account (they run on throwaway sessions, see
    // `Fx::session_override`). Sign-in runs just before logout: since M1a it
    // ends the session its caller presented (a sign-in always gets a new id).
    c("POST", "/account/password", Api),
    c("POST", "/account/sessions/revoke-all", Api),
    c("POST", "/login", ApiAuth),
    c("POST", "/logout", ApiAuth),
];

/// `.route(` calls in unit-test modules, which build throwaway routers:
/// `(file under server/src, METHOD, path)`.
const TEST_ONLY_ROUTES: &[(&str, &str, &str)] = &[
    ("rate_limit.rs", "GET", "/health"),
    ("rate_limit.rs", "POST", "/api/auth/login"),
    ("rate_limit.rs", "GET", "/api/projects"),
    ("rate_limit.rs", "GET", "/stream"),
    ("rate_limit.rs", "GET", "/whoami"),
];

// ---------------------------------------------------------------------------
// Route coverage (no database needed)
// ---------------------------------------------------------------------------

/// `(METHOD, path, file)` for every `.route("…", method(…)…)` call under
/// `server/src`, test modules included (see [`TEST_ONLY_ROUTES`]). Whole files
/// are scanned, so a route cannot hide after a `#[cfg(test)]` module.
fn scan_routes() -> BTreeSet<(String, String, String)> {
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let mut routes = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let name = file.strip_prefix(&src).unwrap().display().to_string();
        let bytes = text.as_bytes();
        let mut from = 0;
        while let Some(found) = text[from..].find(".route(") {
            let start = from + found;
            from = start + ".route(".len();
            let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
            if text[line_start..start].trim_start().starts_with("//") {
                continue;
            }
            let mut i = from;
            while bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            assert_eq!(
                bytes[i], b'"',
                "{name}: `.route(` whose path is not a string literal; the matrix cannot see it"
            );
            let end = i + 1 + text[i + 1..].find('"').unwrap();
            let path = &text[i + 1..end];
            // The method-router argument: up to the `)` closing `.route(`.
            let mut depth = 1;
            let mut j = end + 1;
            while depth > 0 {
                match bytes[j] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            let arg = &text[end + 1..j - 1];
            let mut methods = 0;
            for method in ["get", "post", "put", "patch", "delete"] {
                let needle = format!("{method}(");
                let mut k = 0;
                while let Some(pos) = arg[k..].find(&needle) {
                    let at = k + pos;
                    let prev = arg[..at].chars().next_back();
                    if !prev.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
                        routes.insert((method.to_uppercase(), path.to_string(), name.clone()));
                        methods += 1;
                    }
                    k = at + needle.len();
                }
            }
            assert!(
                methods > 0,
                "{name}: route {path} uses a method router the scanner does not know"
            );
            from = j;
        }
    }
    routes
}

/// Ways to serve requests that [`scan_routes`] cannot attribute to a
/// `(METHOD, path)`. Each use must be listed here, by file and count, with
/// what it serves; anything new fails [`no_unscanned_router_forms`].
const UNSCANNED_ROUTER_FORMS: &[(&str, &str, usize, &str)] = &[
    // The dashboard: static files, no authentication, no API.
    ("main.rs", ".fallback_service(", 1, "dashboard static files"),
    // tower-http's ServeDir falling back to index.html (same dashboard).
    ("main.rs", ".fallback(", 1, "dashboard SPA index"),
    // M5: `require_person` on the self-service routes (own tokens, My
    // account). A middleware on routes the scanner already sees; it serves
    // nothing itself.
    ("api.rs", ".route_layer(", 1, "people-only guard (M5)"),
];

#[test]
fn no_unscanned_router_forms() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src.clone()];
    let mut found: BTreeMap<(String, &str), usize> = BTreeMap::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let name = path.strip_prefix(&src).unwrap().display().to_string();
            let code: String = text
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            for form in [
                ".route_service(",
                ".nest_service(",
                ".fallback_service(",
                ".fallback(",
                ".route_layer(",
                "MethodFilter",
                ".on(",
                "on_service(",
                "::route(",
            ] {
                let n = code.matches(form).count();
                if n > 0 {
                    *found.entry((name.clone(), form)).or_default() += n;
                }
            }
            // Method routers other than the five the scanner reads, used
            // through `routing::` (`any`, `on`, `get_service`, …).
            for (i, _) in code.match_indices("routing::") {
                let rest = &code[i + "routing::".len()..];
                let names: Vec<&str> = match rest.strip_prefix('{') {
                    Some(list) => list[..list.find('}').unwrap()].split(',').collect(),
                    None => vec![
                        rest.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                            .next()
                            .unwrap(),
                    ],
                };
                for n in names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
                    if !["get", "post", "put", "patch", "delete"].contains(&n) {
                        found.insert((name.clone(), "routing::<other method router>"), 1);
                    }
                }
            }
            // `.route` followed by whitespace before its `(`.
            let spaced = code
                .match_indices(".route")
                .filter(|(i, _)| {
                    code[i + ".route".len()..]
                        .chars()
                        .next()
                        .is_some_and(char::is_whitespace)
                })
                .count();
            if spaced > 0 {
                found.insert((name, ".route ("), spaced);
            }
        }
    }
    let allowed: BTreeMap<(String, &str), usize> = UNSCANNED_ROUTER_FORMS
        .iter()
        .map(|(f, form, n, _)| (((*f).to_string(), *form), *n))
        .collect();
    assert_eq!(
        found, allowed,
        "a router form the route scanner cannot see: give the route a `.route(\"/literal\", method(..))` \
         call, or list it in UNSCANNED_ROUTER_FORMS with what it serves"
    );
}

#[test]
fn every_route_has_a_matrix_case() {
    let scanned: BTreeSet<(String, String)> = scan_routes()
        .into_iter()
        .filter(|(m, p, f)| {
            !TEST_ONLY_ROUTES
                .iter()
                .any(|(tf, tm, tp)| f == tf && m == tm && p == tp)
        })
        .map(|(m, p, _)| (m, p))
        .collect();
    let covered: BTreeSet<(String, String)> = CASES
        .iter()
        .map(|c| (c.method.to_string(), c.route.to_string()))
        .collect();
    let missing: Vec<_> = scanned.difference(&covered).collect();
    let stale: Vec<_> = covered.difference(&scanned).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "authorization matrix out of date.\n  routes without a case (add one to CASES): {missing:?}\n  \
         cases without a route (remove them): {stale:?}"
    );
    let rows: BTreeSet<String> = CASES.iter().map(Case::row).collect();
    assert_eq!(rows.len(), CASES.len(), "duplicate matrix rows");
    // The scanner itself: it must see routes in every shape used today.
    assert!(scanned.contains(&("PATCH".into(), "/environments/{env_id}/flags/{key}".into())));
    assert!(scanned.contains(&("DELETE".into(), "/environments/{env_id}/flags/{key}".into())));
    assert!(scanned.contains(&("GET".into(), "/metrics".into())));
    assert!(
        scanned.len() >= 80,
        "scanner found only {} routes",
        scanned.len()
    );
}

/// The test-only exclusions must stay accurate: each still exists, in a test
/// module of its file.
#[test]
fn test_only_route_exclusions_are_current() {
    let all = scan_routes();
    for (file, method, path) in TEST_ONLY_ROUTES {
        assert!(
            all.contains(&(method.to_string(), path.to_string(), file.to_string())),
            "{file} no longer has {method} {path}: drop it from TEST_ONLY_ROUTES"
        );
        let text =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(file))
                .unwrap();
        let test_mod = text.find("#[cfg(test)]").expect("test module");
        assert!(
            text[test_mod..].contains(&format!("\"{path}\"")),
            "{file}: {path} is not in the test module"
        );
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

const PASSWORD: &str = "matrix-password-1";
const LEGACY_SDK_KEY: &str = "sk_legacy_matrix_0123456789abcdef";

struct Fx {
    server: Server,
    /// Workspace admin with a cookie jar, used only to prepare targets.
    admin: reqwest::Client,
    project: String,
    /// The environment under test (project Web, approval not required).
    env: String,
    /// Another environment of the same project (the setup SDK key's).
    prod: String,
    /// A pending-request creator per account: a `propose` token.
    proposers: BTreeMap<&'static str, reqwest::Client>,
    /// The project editor's own session, to mint tokens the matrix revokes.
    editor_self: reqwest::Client,
    webhook: String,
    integration: String,
    principals: BTreeMap<P, reqwest::Client>,
}

/// A session principal: the cookie is sent as a fixed header, so a response
/// that clears it (logout) does not change later cells.
async fn session_principal(server: &Server, email: &str) -> reqwest::Client {
    let resp = reqwest::Client::new()
        .post(server.url("/api/auth/login"))
        .header("X-Checkgate-Request", "true")
        .json(&json!({ "email": email, "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "login {email}");
    let cookie = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|v| v.starts_with("cg_session=") || v.starts_with("lg_session="))
        .expect("session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("Cookie", cookie.parse().unwrap());
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap()
}

async fn create_user(fx_admin: &reqwest::Client, server: &Server, email: &str, role: &str) -> i64 {
    request(
        fx_admin,
        "POST",
        &server.url("/api/users"),
        Some(json!({ "name": email, "email": email, "role": role, "password": PASSWORD })),
        200,
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

async fn add_member(
    admin: &reqwest::Client,
    server: &Server,
    project: &str,
    user: i64,
    role: &str,
) {
    request(
        admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/members")),
        Some(json!({ "user_id": user, "role": role })),
        200,
    )
    .await;
}

async fn mint(client: &reqwest::Client, server: &Server, scope: &str) -> String {
    request(
        client,
        "POST",
        &server.url("/api/tokens"),
        Some(json!({ "name": format!("matrix-{scope}"), "scope": scope })),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string()
}

fn id_of(v: &Value) -> String {
    match &v["id"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => panic!("no id in {other}"),
    }
}

async fn fixture(name: &str) -> Option<Fx> {
    fixture_with(name, false, false).await
}

/// `with_groups`: also the group-derived principals (M4). Only for the
/// twin test: their accounts would change the recorded `GET /users` count.
/// `with_services`: also the service-account principals (M5), for their
/// twin test only.
async fn fixture_with(name: &str, with_groups: bool, with_services: bool) -> Option<Fx> {
    let env = test_env()?;
    let db = env.fresh_database(name).await;
    let server = Server::spawn(
        &db,
        &env.redis_url,
        &[
            // Hundreds of requests from one address in a minute.
            ("RATE_LIMIT_AUTH_PER_MINUTE", Some("0")),
            ("RATE_LIMIT_API_PER_MINUTE", Some("0")),
            ("RATE_LIMIT_SDK_PER_MINUTE", Some("0")),
            ("RATE_LIMIT_SSE_PER_MINUTE", Some("0")),
            ("RATE_LIMIT_INGEST_PER_MINUTE", Some("0")),
            ("METRICS_ADDR", Some("127.0.0.1:0")),
            // The legacy single SDK key, bound to no environment.
            ("SDK_KEY", Some(LEGACY_SDK_KEY)),
        ],
    )
    .await;
    let (admin, setup_key, prod) = complete_setup(&server).await;
    let project = request(&admin, "GET", &server.url("/api/projects"), None, 200).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let env_id = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/environments")),
        Some(json!({ "name": "Staging", "slug": "staging-matrix" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let env_key = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{project}/keys")),
        Some(json!({ "name": "matrix", "environment_id": env_id })),
        200,
    )
    .await["key"]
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

    let foreign_env = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{other_project}/environments")),
        Some(json!({ "name": "Elsewhere", "slug": "elsewhere-matrix" })),
        200,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let foreign_key = request(
        &admin,
        "POST",
        &server.url(&format!("/api/projects/{other_project}/keys")),
        Some(json!({ "name": "foreign", "environment_id": foreign_env })),
        200,
    )
    .await["key"]
        .as_str()
        .unwrap()
        .to_string();

    // The admin's password differs from PASSWORD; give the matrix its own
    // admin session through a second workspace admin.
    // M5-3: the second administrator comes from an approved grant.
    let admin2 = create_user(&admin, &server, "admin2@acme.test", "viewer").await;
    grant_admin(&db, admin2).await;
    let viewer = create_user(&admin, &server, "viewer@acme.test", "viewer").await;
    let outsider = create_user(&admin, &server, "outsider@acme.test", "viewer").await;
    create_user(&admin, &server, "wseditor@acme.test", "editor").await;
    let editor = create_user(&admin, &server, "editor@acme.test", "viewer").await;
    let padmin = create_user(&admin, &server, "padmin@acme.test", "viewer").await;
    let requester = create_user(&admin, &server, "requester@acme.test", "viewer").await;
    let _ = admin2;
    add_member(&admin, &server, &project, viewer, "viewer").await;
    add_member(&admin, &server, &other_project, outsider, "editor").await;
    add_member(&admin, &server, &project, editor, "editor").await;
    add_member(&admin, &server, &project, padmin, "admin").await;
    add_member(&admin, &server, &project, requester, "editor").await;

    let editor_self = login(&server, "editor@acme.test", PASSWORD).await;
    let padmin_self = login(&server, "padmin@acme.test", PASSWORD).await;
    let admin_self = login(&server, "admin2@acme.test", PASSWORD).await;
    let requester_self = login(&server, "requester@acme.test", PASSWORD).await;
    let viewer_self = login(&server, "viewer@acme.test", PASSWORD).await;
    let outsider_self = login(&server, "outsider@acme.test", PASSWORD).await;

    let mut proposers = BTreeMap::new();
    for (who, client) in [
        ("requester", &requester_self),
        ("editor", &editor_self),
        ("padmin", &padmin_self),
        ("admin", &admin_self),
    ] {
        proposers.insert(who, bearer_client(&mint(client, &server, "propose").await));
    }

    let mut principals = BTreeMap::new();
    principals.insert(P::Anon, reqwest::Client::new());
    principals.insert(P::SdkEnv, bearer_client(&env_key));
    principals.insert(P::SdkOtherEnv, bearer_client(&setup_key));
    principals.insert(P::SdkForeign, bearer_client(&foreign_key));
    principals.insert(P::SdkLegacy, bearer_client(LEGACY_SDK_KEY));
    for (p, email) in [
        (P::Viewer, "viewer@acme.test"),
        (P::Outsider, "outsider@acme.test"),
        (P::WsEditor, "wseditor@acme.test"),
        (P::Editor, "editor@acme.test"),
        (P::ProjectAdmin, "padmin@acme.test"),
        (P::Admin, "admin2@acme.test"),
    ] {
        principals.insert(p, session_principal(&server, email).await);
    }
    for (p, owner, scope) in [
        (P::EditorRo, &editor_self, "read_only"),
        (P::EditorPropose, &editor_self, "propose"),
        (P::EditorRw, &editor_self, "read_write"),
        (P::AdminRo, &admin_self, "read_only"),
        (P::AdminPropose, &admin_self, "propose"),
        (P::AdminRw, &admin_self, "read_write"),
        (P::ViewerRw, &viewer_self, "read_write"),
        (P::OutsiderRw, &outsider_self, "read_write"),
        (P::ProjectAdminRw, &padmin_self, "read_write"),
    ] {
        principals.insert(p, bearer_client(&mint(owner, &server, scope).await));
    }
    if with_groups {
        // One group per built-in role, holding it in the project; each
        // account is in its group only (no direct membership).
        for (p, email, role) in [
            (P::GroupViewer, "gviewer@acme.test", "viewer"),
            (P::GroupEditor, "geditor@acme.test", "editor"),
            (P::GroupProjectAdmin, "gpadmin@acme.test", "admin"),
        ] {
            let user = create_user(&admin, &server, email, "viewer").await;
            let group = id_of(
                &request(
                    &admin,
                    "POST",
                    &server.url("/api/groups"),
                    Some(json!({ "name": format!("Matrix {role}s") })),
                    201,
                )
                .await,
            );
            let r = admin
                .put(server.url(&format!("/api/projects/{project}/groups/{group}")))
                .header("X-Checkgate-Request", "true")
                .json(&json!({ "role": role }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 204);
            let r = admin
                .post(server.url(&format!("/api/groups/{group}/members")))
                .header("X-Checkgate-Request", "true")
                .json(&json!({ "user_id": user }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 204);
            principals.insert(p, session_principal(&server, email).await);
        }
        let geditor_self = login(&server, "geditor@acme.test", PASSWORD).await;
        principals.insert(
            P::GroupEditorRw,
            bearer_client(&mint(&geditor_self, &server, "read_write").await),
        );
    }
    if with_services {
        // One service account per twin, holding the twin's role in the
        // project, with a token of the twin's scope. Made from a fresh
        // administrator sign-in (grants and tokens need a recent one).
        let fresh_admin = login(&server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
        for (p, role, scope) in [
            (P::SaViewerRw, "viewer", "read_write"),
            (P::SaEditorRo, "editor", "read_only"),
            (P::SaEditorPropose, "editor", "propose"),
            (P::SaEditorRw, "editor", "read_write"),
            (P::SaProjectAdminRw, "admin", "read_write"),
        ] {
            let sa = id_of(
                &request(
                    &fresh_admin,
                    "POST",
                    &server.url("/api/service-accounts"),
                    Some(json!({ "name": format!("matrix {}", p.name()) })),
                    201,
                )
                .await,
            );
            request(
                &fresh_admin,
                "PUT",
                &server.url(&format!("/api/service-accounts/{sa}/projects/{project}")),
                Some(json!({ "role": role })),
                200,
            )
            .await;
            let token = request(
                &fresh_admin,
                "POST",
                &server.url(&format!("/api/service-accounts/{sa}/tokens")),
                Some(json!({ "name": "matrix", "scope": scope, "expires_in_days": 1 })),
                201,
            )
            .await["token"]
                .as_str()
                .unwrap()
                .to_string();
            principals.insert(p, bearer_client(&token));
        }
    }

    // Shared read targets.
    let flags = format!("/api/environments/{env_id}/flags");
    request(
        &admin,
        "POST",
        &server.url(&flags),
        Some(
            json!({ "key": "shared", "is_enabled": true, "rollout_percentage": 100, "rules": [] }),
        ),
        200,
    )
    .await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/environments/{env_id}/segments")),
        Some(json!({ "name": "Shared", "key": "shared-seg", "rules": [] })),
        200,
    )
    .await;
    request(
        &admin,
        "POST",
        &server.url(&format!("/api/environments/{env_id}/experiments")),
        Some(
            json!({ "name": "Shared", "key": "shared-exp", "flag_key": "shared",
                     "goal_event_key": "signup" }),
        ),
        200,
    )
    .await;
    let webhook = id_of(
        &request(
            &admin,
            "POST",
            &server.url(&format!("/api/environments/{env_id}/webhooks")),
            Some(json!({ "name": "shared", "url": "http://127.0.0.1:9/hook" })),
            200,
        )
        .await,
    );
    let integration = id_of(
        &request(
            &admin,
            "POST",
            &server.url(&format!("/api/environments/{env_id}/integrations")),
            Some(json!({ "kind": "slack", "name": "shared",
                         "webhook_url": "http://127.0.0.1:9/hook" })),
            200,
        )
        .await,
    );

    Some(Fx {
        server,
        admin,
        project,
        env: env_id,
        prod,
        proposers,
        editor_self,
        webhook,
        integration,
        principals,
    })
}

impl Fx {
    async fn post(&self, path: &str, body: Value) -> Value {
        request(&self.admin, "POST", &self.server.url(path), Some(body), 200).await
    }

    async fn post_status(&self, path: &str, body: Value, want: u16) {
        let r = self
            .admin
            .post(self.server.url(path))
            .header("X-Checkgate-Request", "true")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), want, "POST {path}");
    }

    async fn put_status(&self, path: &str, body: Value, want: u16) {
        let r = self
            .admin
            .put(self.server.url(path))
            .header("X-Checkgate-Request", "true")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), want, "PUT {path}");
    }

    /// A new service account (M5), with optionally a project role and a
    /// token, made from a fresh administrator sign-in. Returns its id and
    /// the token's id.
    async fn fresh_service_account(
        &self,
        n: u32,
        grant: bool,
        token: bool,
    ) -> (String, Option<String>) {
        let admin = login(&self.server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
        let sa = id_of(
            &request(
                &admin,
                "POST",
                &self.server.url("/api/service-accounts"),
                Some(json!({ "name": format!("Target service {n}") })),
                201,
            )
            .await,
        );
        if grant {
            request(
                &admin,
                "PUT",
                &self.server.url(&format!(
                    "/api/service-accounts/{sa}/projects/{}",
                    self.project
                )),
                Some(json!({ "role": "viewer" })),
                200,
            )
            .await;
        }
        let token = if token {
            Some(id_of(
                &request(
                    &admin,
                    "POST",
                    &self
                        .server
                        .url(&format!("/api/service-accounts/{sa}/tokens")),
                    Some(json!({ "name": "t", "scope": "read_only", "expires_in_days": 1 })),
                    201,
                )
                .await,
            ))
        } else {
            None
        };
        (sa, token)
    }

    /// A new group (M4), made by the workspace admin.
    async fn fresh_group(&self, n: u32) -> String {
        id_of(
            &request(
                &self.admin,
                "POST",
                &self.server.url("/api/groups"),
                Some(json!({ "name": format!("Target group {n}") })),
                201,
            )
            .await,
        )
    }

    async fn fresh_flag(&self, n: u32) -> String {
        let key = format!("f{n}");
        self.post(
            &format!("/api/environments/{}/flags", self.env),
            json!({ "key": key, "is_enabled": false, "rollout_percentage": 0, "rules": [] }),
        )
        .await;
        key
    }

    async fn fresh_user(&self, n: u32) -> String {
        self.post(
            "/api/users",
            json!({ "name": "t", "email": format!("target{n}@acme.test"),
                    "role": "viewer", "password": PASSWORD }),
        )
        .await["id"]
            .as_i64()
            .unwrap()
            .to_string()
    }

    /// A custom role made by the workspace admin from a fresh sign-in (role
    /// changes need one from the last 15 minutes).
    async fn fresh_role(&self, n: u32) -> String {
        let admin = login(&self.server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
        let role = request(
            &admin,
            "POST",
            &self.server.url("/api/roles"),
            Some(json!({ "name": format!("Fresh {n}"), "permissions": ["segment.write"] })),
            201,
        )
        .await;
        id_of(&role)
    }

    /// One custom role the non-deleting role rows share.
    async fn shared_role(&self) -> String {
        let admin = login(&self.server, ADMIN_EMAIL, ADMIN_PASSWORD).await;
        let roles = request(&admin, "GET", &self.server.url("/api/roles"), None, 200).await;
        if let Some(role) = roles
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "Shared role")
        {
            return id_of(role);
        }
        let role = request(
            &admin,
            "POST",
            &self.server.url("/api/roles"),
            Some(json!({ "name": "Shared role", "permissions": ["segment.write"] })),
            201,
        )
        .await;
        id_of(&role)
    }

    async fn fresh_env(&self, n: u32) -> String {
        self.post(
            &format!("/api/projects/{}/environments", self.project),
            json!({ "name": format!("Env {n}"), "slug": format!("env-{n}") }),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// A pending change request of `who` on a fresh flag.
    async fn pending_request(&self, who: &str, n: u32) -> String {
        let key = self.fresh_flag(n).await;
        let resp = self.proposers[who]
            .patch(
                self.server
                    .url(&format!("/api/environments/{}/flags/{key}", self.env)),
            )
            .json(&json!({ "description": "proposed" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 202, "queue a request as {who}");
        id_of(&resp.json::<Value>().await.unwrap())
    }

    /// Fills the route's parameters (creating a fresh target where the route
    /// changes something) and returns the path and body for one cell, or
    /// `None` where the row does not apply to the principal.
    async fn prepare(
        &self,
        case: &Case,
        p: P,
        n: u32,
    ) -> Option<(String, Option<Value>, Option<reqwest::Client>)> {
        let mut client_override = None;
        let mut params: Vec<(&str, String)> = vec![
            ("{env_id}", self.env.clone()),
            ("{project_id}", self.project.clone()),
        ];
        let owner_name = |o: Owner| match o {
            Owner::Editor => "editor",
            Owner::ProjectAdmin => "padmin",
            Owner::Admin => "admin",
        };
        let body: Option<Value> = match (case.method, case.route, case.variant) {
            ("POST", "/login", _) => {
                Some(json!({ "email": "viewer@acme.test", "password": PASSWORD }))
            }
            ("POST", "/setup/complete", _) => Some(setup_body("late@acme.test", PASSWORD)),
            ("POST", "/users", _) => {
                Some(json!({ "name": "n", "email": format!("new{n}@acme.test"),
                                                  "role": "viewer", "password": PASSWORD }))
            }
            ("DELETE", "/users/{id}", _) => {
                params.push(("{id}", self.fresh_user(n).await));
                None
            }
            ("POST", "/users/{id}/disable" | "/users/{id}/enable", _) => {
                let user = self.fresh_user(n).await;
                if case.route.ends_with("/enable") {
                    self.post(&format!("/api/users/{user}/disable"), json!({}))
                        .await;
                }
                params.push(("{id}", user));
                None
            }
            ("GET" | "DELETE", "/users/{id}/sessions", _) => {
                let user = self.fresh_user(n).await;
                self.fresh_session(&format!("target{n}@acme.test")).await;
                params.push(("{id}", user));
                None
            }
            ("DELETE", "/users/{id}/sessions/{session_id}", _) => {
                let user = self.fresh_user(n).await;
                let (_, session) = self.fresh_session(&format!("target{n}@acme.test")).await;
                params.push(("{id}", user));
                params.push(("{session_id}", session.to_string()));
                None
            }
            ("DELETE", "/account/sessions/{id}", "") => {
                // A second session of the caller's own account (a token's
                // owner); someone else's for principals without one.
                let email = p.account().unwrap_or("requester@acme.test");
                let (_, session) = self.fresh_session(email).await;
                params.push(("{id}", session.to_string()));
                None
            }
            ("DELETE", "/account/sessions/{id}", "others") => {
                p.account()?;
                let (_, session) = self.fresh_session("requester@acme.test").await;
                params.push(("{id}", session.to_string()));
                None
            }
            ("GET", "/oidc/{slug}/start" | "/oidc/{slug}/callback", _) => {
                params.push(("{slug}", "nope".to_string()));
                None
            }
            // M2: provider writes need a recent sign-in, so a session
            // principal gets a fresh session (the result must not depend on
            // how long the matrix has been running).
            ("POST", "/identity-providers", _) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                Some(json!({
                    "slug": format!("m{n}"), "display_name": "Matrix",
                    "issuer": format!("https://127.0.0.1:9/m{n}"), "client_id": "c",
                }))
            }
            ("PATCH" | "DELETE", "/identity-providers/{id}", _)
            | (
                "POST",
                "/identity-providers/{id}/test" | "/identity-providers/{id}/test-sign-in",
                _,
            ) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                params.push(("{id}", self.fresh_provider(n).await));
                (case.method == "PATCH").then(|| json!({ "display_name": "Renamed" }))
            }
            // A no-op change (the default), from a fresh session.
            ("PUT", "/sso/policy", _) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                Some(json!({ "pat_idle_days": 30 }))
            }
            ("PUT", "/users/{id}/emergency-access", _) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                params.push(("{id}", "999999".to_string()));
                Some(json!({ "enabled": false }))
            }
            ("POST", "/users/{id}/sso-invites", _) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                params.push(("{id}", "999999".to_string()));
                None
            }
            ("POST", "/account/reauthenticate", _) => Some(json!({ "password": PASSWORD })),
            ("POST", "/account/reauthenticate/sso", _) => Some(json!({ "provider": "nope" })),
            ("POST", "/sso-invite/start", _) => Some(json!({ "code": "nope", "provider": "nope" })),
            // A password, so the result does not depend on the session's age
            // (linking needs a recent sign-in or the password).
            ("POST", "/account/identities/link", _) => {
                Some(json!({ "provider": "nope", "password": PASSWORD }))
            }
            ("DELETE", "/account/identities/{id}", _) => {
                params.push(("{id}", "999999".to_string()));
                None
            }
            ("POST", "/account/password", _) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                Some(json!({ "current_password": PASSWORD, "new_password": PASSWORD }))
            }
            ("POST", "/account/sessions/revoke-all", _) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                None
            }
            ("POST", "/tokens", _) => {
                Some(json!({ "name": format!("t{n}"), "scope": "read_only" }))
            }
            ("DELETE", "/tokens/{id}", _) => {
                let token = request(
                    &self.editor_self,
                    "POST",
                    &self.server.url("/api/tokens"),
                    Some(json!({ "name": format!("victim{n}"), "scope": "read_only" })),
                    200,
                )
                .await;
                params.push(("{id}", id_of(&token)));
                None
            }
            ("POST", "/projects", _) => Some(json!({ "name": format!("Project {n}") })),
            ("PATCH", "/users/{id}", _) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                params.push(("{id}", self.fresh_user(n).await));
                Some(json!({ "role": "editor" }))
            }
            ("GET", "/permissions" | "/roles", _) => None,
            ("POST", "/roles", _) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                Some(json!({ "name": format!("Role {n}"), "permissions": ["flag.write"] }))
            }
            (_, "/roles/{id}" | "/roles/{id}/duplicate" | "/roles/{id}/assignments", _) => {
                if p.is_session() && case.method != "GET" {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                // At most 50 custom roles: a fresh one only where the row
                // deletes it.
                let role = if case.method == "DELETE" {
                    self.fresh_role(n).await
                } else {
                    self.shared_role().await
                };
                params.push(("{id}", role));
                match (case.method, case.route.ends_with("duplicate")) {
                    ("PATCH", _) => Some(json!({ "description": "changed" })),
                    ("POST", true) => Some(json!({ "name": format!("Copy {n}") })),
                    _ => None,
                }
            }
            ("GET", "/projects/{id}/member-candidates", _) => {
                params.push(("{id}", self.project.clone()));
                None
            }
            // M4. Groups are workspace-admin only; changing one with no
            // administering role needs no recent sign-in.
            ("POST", "/groups", _) => Some(json!({ "name": format!("Group {n}") })),
            (_, "/groups/{id}" | "/groups/{id}/members", _) => {
                let group = self.fresh_group(n).await;
                params.push(("{id}", group));
                match case.method {
                    "PATCH" => Some(json!({ "description": "changed" })),
                    "POST" => {
                        let user: i64 = self.fresh_user(n).await.parse().unwrap();
                        Some(json!({ "user_id": user }))
                    }
                    _ => None,
                }
            }
            ("DELETE", "/groups/{id}/members/{user_id}", _) => {
                let group = self.fresh_group(n).await;
                let user = self.fresh_user(n).await;
                self.post_status(
                    &format!("/api/groups/{group}/members"),
                    json!({ "user_id": user.parse::<i64>().unwrap() }),
                    204,
                )
                .await;
                params.push(("{id}", group));
                params.push(("{user_id}", user));
                None
            }
            (_, "/users/{id}/access" | "/users/{id}/external-groups", _) => {
                params.push(("{id}", self.fresh_user(n).await));
                None
            }
            (
                "GET",
                "/projects/{id}/groups"
                | "/projects/{id}/group-candidates"
                | "/projects/{id}/access",
                _,
            ) => {
                params.push(("{id}", self.project.clone()));
                None
            }
            (_, "/projects/{id}/groups/{group_id}", _) => {
                let group = self.fresh_group(n).await;
                if case.method == "DELETE" {
                    self.put_status(
                        &format!("/api/projects/{}/groups/{group}", self.project),
                        json!({ "role": "viewer" }),
                        204,
                    )
                    .await;
                }
                params.push(("{id}", self.project.clone()));
                params.push(("{group_id}", group));
                (case.method == "PUT").then(|| json!({ "role": "viewer" }))
            }
            (
                _,
                "/identity-providers/{id}/provisioning"
                | "/identity-providers/{id}/group-mappings"
                | "/identity-providers/{id}/group-mappings/{mapping_id}",
                _,
            ) => {
                if p.is_session() && case.method != "GET" {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                let provider = self.fresh_provider(n).await;
                params.push(("{id}", provider.clone()));
                match (case.method, case.route.ends_with("{mapping_id}")) {
                    ("PUT", _) => Some(json!({ "jit_mode": "off", "group_grant_hours": 24 })),
                    ("POST", _) => {
                        let group: i64 = self.fresh_group(n).await.parse().unwrap();
                        Some(
                            json!({ "claim": "groups", "value": format!("/m{n}"), "group_id": group }),
                        )
                    }
                    ("DELETE", true) => {
                        let group: i64 = self.fresh_group(n).await.parse().unwrap();
                        let mapping = request(
                            &self.admin,
                            "POST",
                            &self.server.url(&format!(
                                "/api/identity-providers/{provider}/group-mappings"
                            )),
                            Some(json!({ "claim": "groups", "value": format!("/d{n}"),
                                         "group_id": group })),
                            201,
                        )
                        .await;
                        params.push(("{mapping_id}", id_of(&mapping)));
                        None
                    }
                    _ => None,
                }
            }
            (
                "POST",
                "/sso-recovery-requests/{id}/approve" | "/sso-recovery-requests/{id}/reject",
                _,
            ) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                params.push(("{id}", "999999".to_string()));
                None
            }
            // M5. Service accounts: workspace-admin only; grants, tokens and
            // reactivation need a recent sign-in (fresh session).
            ("POST", "/service-accounts", _) => Some(json!({ "name": format!("Service {n}") })),
            (
                _,
                "/service-accounts/{id}"
                | "/service-accounts/{id}/disable"
                | "/service-accounts/{id}/enable",
                _,
            ) => {
                if p.is_session() && case.method != "GET" {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                let (sa, _) = self.fresh_service_account(n, false, false).await;
                if case.route.ends_with("/enable") {
                    self.post(&format!("/api/service-accounts/{sa}/disable"), json!({}))
                        .await;
                }
                params.push(("{id}", sa));
                (case.method == "PATCH").then(|| json!({ "description": "changed" }))
            }
            (_, "/service-accounts/{id}/projects/{project_id}", _) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                let (sa, _) = self
                    .fresh_service_account(n, case.method == "DELETE", false)
                    .await;
                params.push(("{id}", sa));
                (case.method == "PUT").then(|| json!({ "role": "viewer" }))
            }
            (
                _,
                "/service-accounts/{id}/tokens"
                | "/service-accounts/{id}/tokens/{token_id}"
                | "/service-accounts/{id}/tokens/{token_id}/rotate",
                _,
            ) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                let creates = case.method == "POST" && case.route.ends_with("/tokens");
                let (sa, token) = self.fresh_service_account(n, false, !creates).await;
                params.push(("{id}", sa));
                if let Some(token) = token {
                    params.push(("{token_id}", token));
                }
                match (case.method, case.route.ends_with("/rotate")) {
                    ("POST", true) => Some(json!({})),
                    ("POST", false) => {
                        Some(json!({ "name": "t", "scope": "read_only", "expires_in_days": 1 }))
                    }
                    _ => None,
                }
            }
            (_, "/users/{id}/tokens" | "/users/{id}/tokens/{token_id}", _) => {
                let user = self.fresh_user(n).await;
                let owner = login(&self.server, &format!("target{n}@acme.test"), PASSWORD).await;
                let token = request(
                    &owner,
                    "POST",
                    &self.server.url("/api/tokens"),
                    Some(json!({ "name": format!("victim{n}"), "scope": "read_only" })),
                    200,
                )
                .await;
                params.push(("{id}", user));
                params.push(("{token_id}", id_of(&token)));
                None
            }
            ("GET", "/admin-grant-requests", _) => None,
            (
                "POST",
                "/admin-grant-requests/{id}/approve" | "/admin-grant-requests/{id}/reject",
                _,
            ) => {
                if p.is_session() {
                    client_override = Some(self.fresh_session(p.account()?).await.0);
                }
                params.push(("{id}", "999999".to_string()));
                None
            }
            ("GET", "/projects/{id}" | "/projects/{id}/members", _) => {
                params.push(("{id}", self.project.clone()));
                None
            }
            ("PATCH" | "DELETE", "/projects/{id}", _) => {
                let id = self
                    .post("/api/projects", json!({ "name": format!("Target {n}") }))
                    .await["id"]
                    .as_str()
                    .unwrap()
                    .to_string();
                params.push(("{id}", id));
                (case.method == "PATCH").then(|| json!({ "name": format!("Renamed {n}") }))
            }
            ("POST", "/projects/{id}/members", _) => {
                params.push(("{id}", self.project.clone()));
                let user: i64 = self.fresh_user(n).await.parse().unwrap();
                Some(json!({ "user_id": user, "role": "viewer" }))
            }
            ("PATCH" | "DELETE", "/projects/{id}/members/{user_id}", _) => {
                let user = self.fresh_user(n).await;
                add_member(
                    &self.admin,
                    &self.server,
                    &self.project,
                    user.parse().unwrap(),
                    "viewer",
                )
                .await;
                params.push(("{id}", self.project.clone()));
                params.push(("{user_id}", user));
                (case.method == "PATCH").then(|| json!({ "role": "editor" }))
            }
            ("POST", "/projects/{project_id}/environments", _) => {
                Some(json!({ "name": format!("New {n}"), "slug": format!("new-{n}") }))
            }
            (
                _,
                "/projects/{project_id}/environments/{env_id}"
                | "/projects/{project_id}/environments/{env_id}/default"
                | "/projects/{project_id}/environments/{env_id}/require-approval"
                | "/projects/{project_id}/environments/{env_id}/protected",
                _,
            ) => {
                let env = self.fresh_env(n).await;
                params.retain(|(k, _)| *k != "{env_id}");
                params.push(("{env_id}", env));
                match case.route.rsplit('/').next().unwrap() {
                    "require-approval" => Some(json!({ "require_approval": true })),
                    "protected" => Some(json!({ "protected": true })),
                    _ => None,
                }
            }
            ("POST", "/projects/{project_id}/keys", _) => {
                Some(json!({ "name": format!("k{n}"), "environment_id": self.env }))
            }
            ("DELETE", "/projects/{project_id}/keys/{id}", _) => {
                let key = self
                    .post(
                        &format!("/api/projects/{}/keys", self.project),
                        json!({ "name": format!("victim{n}"), "environment_id": self.env }),
                    )
                    .await;
                params.push(("{id}", id_of(&key)));
                None
            }
            ("POST", "/environments/{env_id}/flags", _) => Some(
                json!({ "key": format!("new{n}"), "is_enabled": false, "rollout_percentage": 0,
                        "rules": [] }),
            ),
            ("GET" | "POST", "/environments/{env_id}/flags/{key}/scheduled-changes", _)
            | ("GET", "/environments/{env_id}/flags/{key}", _)
            | ("POST", "/environments/{env_id}/flags/{key}/evaluate", _) => {
                params.push(("{key}", "shared".into()));
                match (case.method, case.route.ends_with("evaluate")) {
                    ("POST", true) => Some(json!({ "targeting_key": "u1" })),
                    ("POST", false) => Some(json!({
                        "scheduled_at": "2099-01-01T00:00:00Z",
                        "patch": { "description": "later" } })),
                    _ => None,
                }
            }
            (
                _,
                "/environments/{env_id}/flags/{key}"
                | "/environments/{env_id}/flags/{key}/promote"
                | "/environments/{env_id}/flags/{key}/archive"
                | "/environments/{env_id}/flags/{key}/unarchive",
                _,
            ) => {
                params.push(("{key}", self.fresh_flag(n).await));
                match case.route.rsplit('/').next().unwrap() {
                    "promote" => Some(json!({ "target_env_id": self.prod })),
                    "{key}" if case.method == "PATCH" => Some(json!({ "description": "patched" })),
                    _ => None,
                }
            }
            ("DELETE", "/environments/{env_id}/scheduled-changes/{id}", _) => {
                let change = self
                    .post(
                        &format!(
                            "/api/environments/{}/flags/shared/scheduled-changes",
                            self.env
                        ),
                        json!({ "scheduled_at": "2099-01-01T00:00:00Z",
                                "patch": { "description": "victim" } }),
                    )
                    .await;
                params.push(("{id}", id_of(&change)));
                None
            }
            (
                _,
                "/environments/{env_id}/change-requests/{id}"
                | "/environments/{env_id}/change-requests/{id}/approve"
                | "/environments/{env_id}/change-requests/{id}/reject",
                variant,
            ) => {
                let who = match variant {
                    "others" => "requester",
                    "own" => owner_name(p.owner()?),
                    other => panic!("unknown variant {other}"),
                };
                params.push(("{id}", self.pending_request(who, n).await));
                case.route
                    .ends_with("reject")
                    .then(|| json!({ "reason": "matrix" }))
            }
            ("POST", "/environments/{env_id}/segments", _) => {
                Some(json!({ "name": "S", "key": format!("seg{n}"), "rules": [] }))
            }
            ("GET", "/environments/{env_id}/segments/{key}", _) => {
                params.push(("{key}", "shared-seg".into()));
                None
            }
            ("PATCH" | "DELETE", "/environments/{env_id}/segments/{key}", _) => {
                let key = format!("seg-victim{n}");
                self.post(
                    &format!("/api/environments/{}/segments", self.env),
                    json!({ "name": "S", "key": key, "rules": [] }),
                )
                .await;
                params.push(("{key}", key));
                (case.method == "PATCH").then(|| json!({ "name": "Renamed" }))
            }
            ("POST", "/environments/{env_id}/experiments", _) => Some(json!({
                "name": "E", "key": format!("exp{n}"), "flag_key": "shared",
                "goal_event_key": "signup" })),
            (
                "GET",
                "/environments/{env_id}/experiments/{key}"
                | "/environments/{env_id}/experiments/{key}/results",
                _,
            ) => {
                params.push(("{key}", "shared-exp".into()));
                None
            }
            ("PATCH" | "DELETE", "/environments/{env_id}/experiments/{key}", _) => {
                let key = format!("exp-victim{n}");
                self.post(
                    &format!("/api/environments/{}/experiments", self.env),
                    json!({ "name": "E", "key": key, "flag_key": "shared",
                            "goal_event_key": "signup" }),
                )
                .await;
                params.push(("{key}", key));
                (case.method == "PATCH").then(|| json!({ "name": "Renamed" }))
            }
            ("POST", "/environments/{env_id}/impressions", _) => {
                Some(json!([{ "flag_key": "shared", "user_id": "u1", "value": "true" }]))
            }
            ("POST", "/environments/{env_id}/events", _) => {
                Some(json!([{ "event_key": "signup", "user_id": "u1" }]))
            }
            ("POST", "/environments/{env_id}/webhooks", _) => {
                Some(json!({ "name": format!("w{n}"), "url": "http://127.0.0.1:9/hook" }))
            }
            ("GET", "/environments/{env_id}/webhooks/{id}/deliveries", _) => {
                params.push(("{id}", self.webhook.clone()));
                None
            }
            ("PATCH" | "DELETE", "/environments/{env_id}/webhooks/{id}", _) => {
                let hook = self
                    .post(
                        &format!("/api/environments/{}/webhooks", self.env),
                        json!({ "name": format!("victim{n}"), "url": "http://127.0.0.1:9/hook" }),
                    )
                    .await;
                params.push(("{id}", id_of(&hook)));
                (case.method == "PATCH").then(|| json!({ "name": "Renamed" }))
            }
            ("POST", "/environments/{env_id}/integrations", _) => Some(json!({
                "kind": "slack", "name": format!("i{n}"),
                "webhook_url": "http://127.0.0.1:9/hook" })),
            (
                _,
                "/environments/{env_id}/integrations/{id}/deliveries"
                | "/environments/{env_id}/integrations/{id}/test",
                _,
            ) => {
                params.push(("{id}", self.integration.clone()));
                None
            }
            ("PATCH" | "DELETE", "/environments/{env_id}/integrations/{id}", _) => {
                let integration = self
                    .post(
                        &format!("/api/environments/{}/integrations", self.env),
                        json!({ "kind": "slack", "name": format!("victim{n}"),
                                "webhook_url": "http://127.0.0.1:9/hook" }),
                    )
                    .await;
                params.push(("{id}", id_of(&integration)));
                (case.method == "PATCH").then(|| json!({ "name": "Renamed" }))
            }
            ("GET", _, "") => None,
            ("POST", "/logout", _) => None,
            _ => panic!("no preparation for {}", case.row()),
        };
        let mut path = format!("{}{}", case.mount.prefix(), case.route);
        for (placeholder, value) in &params {
            path = path.replace(placeholder, value);
        }
        if case.route == "/environments/{env_id}/impressions/exposure" {
            path.push_str("?flag_key=shared");
        }
        assert!(!path.contains('{'), "unfilled parameter in {path}");
        Some((path, body, client_override))
    }

    /// A new session of `email`'s account (password `PASSWORD`), as a client
    /// with a fixed cookie, and its session id.
    async fn fresh_provider(&self, n: u32) -> String {
        // Provider writes need a recent sign-in (M2): confirm it first.
        request(
            &self.admin,
            "POST",
            &self.server.url("/api/account/reauthenticate"),
            Some(json!({ "password": common::ADMIN_PASSWORD })),
            204,
        )
        .await;
        // Stay under the cap of 20 providers: earlier cases leave some.
        let existing = request(
            &self.admin,
            "GET",
            &self.server.url("/api/identity-providers"),
            None,
            200,
        )
        .await;
        for p in existing.as_array().unwrap() {
            let url = self
                .server
                .url(&format!("/api/identity-providers/{}", id_of(p)));
            request(&self.admin, "DELETE", &url, None, 204).await;
        }
        id_of(
            &request(
                &self.admin,
                "POST",
                &self.server.url("/api/identity-providers"),
                Some(json!({
                    "slug": format!("t{n}"), "display_name": "Target",
                    "issuer": format!("https://127.0.0.1:9/t{n}"), "client_id": "c",
                    "groups_claim": "groups",
                })),
                201,
            )
            .await,
        )
    }

    async fn fresh_session(&self, email: &str) -> (reqwest::Client, i64) {
        let client = session_principal(&self.server, email).await;
        let list = request(
            &client,
            "GET",
            &self.server.url("/api/account/sessions"),
            None,
            200,
        )
        .await;
        let id = list
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["current"] == json!(true))
            .and_then(|s| s["id"].as_i64())
            .expect("current session listed");
        (client, id)
    }
}

/// `GET` rows whose `200` body is a list: the cell also records how many
/// items the principal sees (`200#3`), so a change in data scope (a member
/// seeing another project's rows) shows up even when the status does not.
/// Lists whose length depends on timing (live connections, buffered
/// analytics) are left out.
const COUNTED: &[&str] = &[
    "/users",
    "/providers",
    "/identity-providers",
    "/account/identities",
    "/users/{id}/sessions",
    "/tokens",
    "/projects",
    "/projects/{id}/members",
    "/groups",
    "/service-accounts",
    "/users/{id}/tokens",
    "/admin-grant-requests",
    "/projects/{id}/groups",
    "/projects/{id}/access",
    "/projects/{project_id}/environments",
    "/projects/{project_id}/keys",
    "/health/environments",
    "/environments/{env_id}/flags",
    "/environments/{env_id}/flags/{key}/scheduled-changes",
    "/environments/{env_id}/scheduled-changes",
    "/environments/{env_id}/audit",
    "/environments/{env_id}/change-requests",
    "/environments/{env_id}/segments",
    "/environments/{env_id}/experiments",
    "/environments/{env_id}/webhooks",
    "/environments/{env_id}/integrations",
];

/// One cell: the status code as text, plus the item count for [`COUNTED`]
/// lists.
async fn call(
    fx: &Fx,
    client: &reqwest::Client,
    case: &Case,
    path: &str,
    body: Option<Value>,
) -> String {
    let base = if case.mount == Mount::Metrics {
        format!("http://{}", fx.server.metrics_addr())
    } else {
        fx.server.base.clone()
    };
    let mut req = client
        .request(case.method.parse().unwrap(), format!("{base}{path}"))
        .header("X-Checkgate-Request", "true")
        .timeout(Duration::from_secs(20));
    if let Some(body) = body {
        req = req.json(&body);
    }
    let resp = req
        .send()
        .await
        .unwrap_or_else(|e| panic!("{} {path}: {e}", case.method));
    let status = resp.status().as_u16();
    // The sign-in routes answer redirects into the dashboard; the clients
    // follow them, so record where they led rather than the static fallback.
    if case.route.starts_with("/oidc/")
        && resp.url().path() != path.split('?').next().unwrap_or(path)
    {
        return format!("303>{}", resp.url().path());
    }
    // A stream never ends; everything else is read so the connection is reused.
    if case.route == "/stream" {
        return status.to_string();
    }
    let body = resp.bytes().await.unwrap_or_default();
    if status == 200 && case.method == "GET" && COUNTED.contains(&case.route) {
        let items = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v.as_array().map(Vec::len))
            .unwrap_or_else(|| panic!("{path}: expected a JSON list"));
        return format!("{status}#{items}");
    }
    status.to_string()
}

// ---------------------------------------------------------------------------
// Table
// ---------------------------------------------------------------------------

type Table = BTreeMap<String, Vec<String>>;

fn render(table: &Table, header: &str) -> String {
    let width = table.keys().map(String::len).max().unwrap_or(0);
    let mut out = String::new();
    out.push_str(header);
    out.push_str(&format!(
        "# {:width$}  {}\n",
        "row",
        PRINCIPALS.map(P::name).join(" ")
    ));
    for case in CASES {
        let row = case.row();
        let Some(cells) = table.get(&row) else {
            continue;
        };
        let line: Vec<String> = cells
            .iter()
            .zip(PRINCIPALS)
            .map(|(cell, p)| format!("{cell:>w$}", w = p.name().len()))
            .collect();
        out.push_str(&format!("{row:width$}  {}\n", line.join(" ")));
    }
    out
}

fn parse(text: &str) -> Table {
    let mut table = Table::new();
    for line in text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        // Cells are the last 15 whitespace-separated fields.
        let fields: Vec<&str> = line.split_whitespace().collect();
        let split = fields.len() - PRINCIPALS.len();
        let row = line[..line.find("  ").unwrap()].trim_end().to_string();
        assert!(
            fields.len() > PRINCIPALS.len(),
            "malformed baseline line: {line}"
        );
        table.insert(
            row,
            fields[split..].iter().map(ToString::to_string).collect(),
        );
    }
    table
}

#[tokio::test]
async fn authorization_matches_v0_2_1() {
    let Some(fx) = fixture("cg_authz_matrix").await else {
        return;
    };
    let mut observed = Table::new();
    let mut n = 0_u32;
    for case in CASES {
        let mut cells = Vec::with_capacity(PRINCIPALS.len());
        for p in PRINCIPALS {
            n += 1;
            let cell = match fx.prepare(case, p, n).await {
                Some((path, body, client)) => {
                    let client = client.as_ref().unwrap_or(&fx.principals[&p]);
                    call(&fx, client, case, &path, body).await
                }
                None => "-".to_string(),
            };
            cells.push(cell);
        }
        observed.insert(case.row(), cells);
    }

    let baseline_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(BASELINE_FILE);
    let additions_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(ADDITIONS_FILE);
    if let Ok(path) = std::env::var("CHECKGATE_AUTHZ_MATRIX_RECORD_ADDITIONS") {
        let v021 = parse(&std::fs::read_to_string(&baseline_path).unwrap());
        let label = std::env::var("CHECKGATE_AUTHZ_MATRIX_LABEL").unwrap_or_default();
        let added: Table = observed
            .iter()
            .filter(|(row, _)| !v021.contains_key(*row))
            .map(|(row, cells)| (row.clone(), cells.clone()))
            .collect();
        let header = format!(
            "# Authorization matrix: routes added after v0.2.1 (HTTP status per route and principal).\n\
             # Recorded by server/tests/authz_matrix.rs against {label}, then reviewed row by row.\n\
             # \"-\" = the row does not apply to the principal. v0.2.1 rows live in authz_matrix_v0.2.1.txt.\n"
        );
        std::fs::write(&path, render(&added, &header)).unwrap();
        eprintln!("recorded {} added rows to {path}", added.len());
        return;
    }

    if let Ok(path) = std::env::var("CHECKGATE_AUTHZ_MATRIX_RECORD") {
        let label = std::env::var("CHECKGATE_AUTHZ_MATRIX_LABEL").unwrap_or_default();
        let header = format!(
            "# Authorization equivalence matrix: HTTP status per route (row) and principal (column).\n\
             # Recorded by server/tests/authz_matrix.rs against {label}.\n\
             # \"-\" = the row does not apply to the principal. Do not edit by hand: re-record, or\n\
             # list a deliberate change in INTENDED_CHANGES with its reason.\n"
        );
        std::fs::write(&path, render(&observed, &header)).unwrap();
        eprintln!("recorded {} rows to {path}", observed.len());
        return;
    }

    let mut expected = parse(&std::fs::read_to_string(&baseline_path).unwrap());
    let additions = std::fs::read_to_string(&additions_path)
        .map(|t| parse(&t))
        .unwrap_or_default();
    for (row, cells) in additions {
        assert!(
            !expected.contains_key(&row),
            "{row} is in both {BASELINE_FILE} and {ADDITIONS_FILE}: v0.2.1 rows are never overridden"
        );
        expected.insert(row, cells);
    }
    for (row, principal, from, to, reason) in INTENDED_CHANGES {
        let column = PRINCIPALS
            .iter()
            .position(|p| p.name() == *principal)
            .unwrap();
        let cell = &mut expected.get_mut(*row).unwrap()[column];
        assert_eq!(
            cell, from,
            "INTENDED_CHANGES is stale for {row} / {principal}"
        );
        eprintln!("intended change: {row} / {principal}: {from} -> {to} ({reason})");
        *cell = (*to).to_string();
    }

    let mut differences = Vec::new();
    for case in CASES {
        let row = case.row();
        let Some(want) = expected.get(&row) else {
            differences.push(format!(
                "{row}: no expected codes (a new route: record it into {ADDITIONS_FILE} and review)"
            ));
            continue;
        };
        for (i, p) in PRINCIPALS.iter().enumerate() {
            if want[i] != observed[&row][i] {
                differences.push(format!(
                    "{row} / {}: v0.2.1 {} -> now {}",
                    p.name(),
                    want[i],
                    observed[&row][i]
                ));
            }
        }
    }
    let total = CASES.len() * PRINCIPALS.len();
    eprintln!(
        "authorization matrix: {} rows x {} principals = {total} cells, {} differences",
        CASES.len(),
        PRINCIPALS.len(),
        differences.len()
    );
    assert!(
        differences.is_empty(),
        "authorization differs from v0.2.1 (fix it, or document it in INTENDED_CHANGES):\n{}",
        differences.join("\n")
    );
}

/// M4: a person whose project access comes only from a group answers every
/// route exactly like a person with the same role directly (viewer, editor,
/// project admin, and an editor's read-write token). Cells are taken one
/// right after the other, on fresh targets each, so list counts compare
/// too. The only differences are listed in [`GROUP_DIFFERENCES`].
#[tokio::test]
async fn group_grants_answer_like_direct_roles() {
    let Some(fx) = fixture_with("cg_authz_matrix_groups", true, false).await else {
        return;
    };
    let mut n = 0_u32;
    let mut compared = 0_usize;
    let mut differences = Vec::new();
    for case in CASES {
        for (group, direct) in GROUP_TWINS {
            let mut cells = Vec::with_capacity(2);
            for p in [direct, group] {
                n += 1;
                let cell = match fx.prepare(case, p, n).await {
                    Some((path, body, client)) => {
                        let client = client.as_ref().unwrap_or(&fx.principals[&p]);
                        call(&fx, client, case, &path, body).await
                    }
                    None => "-".to_string(),
                };
                cells.push(cell);
            }
            if cells.contains(&"-".to_string()) {
                continue;
            }
            compared += 1;
            let row = case.row();
            let intended = GROUP_DIFFERENCES
                .iter()
                .any(|(r, g, _)| *r == row && *g == group.name());
            let status_only = |c: &str| c.split('#').next().unwrap_or(c).to_string();
            let differs = if OWN_ITEM_LISTS.contains(&row.as_str()) {
                status_only(&cells[0]) != status_only(&cells[1])
            } else {
                cells[0] != cells[1]
            };
            if differs && !intended {
                differences.push(format!(
                    "{row}: {} {} but {} {}",
                    direct.name(),
                    cells[0],
                    group.name(),
                    cells[1]
                ));
            }
        }
    }
    eprintln!(
        "group twins: {compared} cell pairs compared, {} differences",
        differences.len()
    );
    assert!(compared > 400, "too few comparisons: {compared}");
    assert!(
        differences.is_empty(),
        "group-derived access differs from the same role given directly:\n{}",
        differences.join("\n")
    );
}

/// M5: a service account holding a project role answers every route like a
/// person's token of the same role and scope, except where it is refused on
/// purpose ([`SERVICE_REFUSALS`]: people-only routes, reviews, the
/// ceiling). It is never allowed more than its twin. Fresh targets per cell,
/// so list counts compare too.
#[tokio::test]
async fn service_accounts_answer_like_their_role_within_the_ceiling() {
    let Some(fx) = fixture_with("cg_authz_matrix_services", false, true).await else {
        return;
    };
    let refused = |cell: &str| {
        let status = cell.split('#').next().unwrap_or(cell);
        ["401", "403", "404"].contains(&status)
    };
    let mut n = 0_u32;
    let mut compared = 0_usize;
    let mut differences = Vec::new();
    let mut must_refuse_seen = BTreeSet::new();
    for case in CASES {
        let row = case.row();
        let reason = SERVICE_REFUSALS
            .iter()
            .find(|(r, _)| *r == row)
            .map(|(_, why)| *why);
        for (service, person) in SERVICE_TWINS {
            let mut cells = Vec::with_capacity(2);
            for p in [person, service] {
                n += 1;
                let cell = match fx.prepare(case, p, n).await {
                    Some((path, body, client)) => {
                        let client = client.as_ref().unwrap_or(&fx.principals[&p]);
                        call(&fx, client, case, &path, body).await
                    }
                    None => "-".to_string(),
                };
                cells.push(cell);
            }
            if cells.contains(&"-".to_string()) {
                continue;
            }
            compared += 1;
            let (person_cell, service_cell) = (&cells[0], &cells[1]);
            if reason.is_some() {
                must_refuse_seen.insert(row.clone());
                if !refused(service_cell) {
                    differences.push(format!(
                        "{row}: {} must be refused ({}) but answered {service_cell}",
                        service.name(),
                        reason.unwrap_or_default()
                    ));
                }
                continue;
            }
            let status_only = |c: &str| c.split('#').next().unwrap_or(c).to_string();
            let differs = if OWN_ITEM_LISTS.contains(&row.as_str()) {
                status_only(person_cell) != status_only(service_cell)
            } else {
                person_cell != service_cell
            };
            if differs {
                differences.push(format!(
                    "{row}: {} {person_cell} but {} {service_cell}",
                    person.name(),
                    service.name()
                ));
            }
        }
    }
    eprintln!(
        "service twins: {compared} cell pairs compared, {} differences",
        differences.len()
    );
    assert!(compared > 400, "too few comparisons: {compared}");
    for d in &differences {
        eprintln!("service twin difference: {d}");
    }
    let unseen: Vec<&str> = SERVICE_REFUSALS
        .iter()
        .map(|(r, _)| *r)
        .filter(|r| !must_refuse_seen.contains(*r))
        .collect();
    assert!(
        unseen.is_empty(),
        "SERVICE_REFUSALS names unknown rows: {unseen:?}"
    );
    assert!(
        differences.is_empty(),
        "service-account access differs from the same role given to a person:\n{}",
        differences.join("\n")
    );
}
