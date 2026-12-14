---
title: "REST API Reference — Checkgate Feature Flag Management API"
description: "Complete REST API reference for Checkgate. Manage projects, environments, flags, users, and SDK keys via CRUD endpoints. Connect to the SSE stream to push flag changes to SDK clients in real time."
---

# REST API Reference

## Base URL

```
http://your-checkgate-server:3000
```

## Authentication

All protected endpoints require one of:

```http
Authorization: Bearer sk_live_your_sdk_key
```

```http
Authorization: Bearer cgs_your_service_account_token
```

```http
Authorization: Bearer pat_your_personal_access_token
```

or an active session cookie set by `POST /api/auth/login` (or by a
[single sign-on](/sso/) sign-in).

An SDK key is for the SDKs themselves and ships inside browser and mobile
apps, so treat it as public. It only reaches the SDK endpoints, and only for
the environment it is bound to: the [SSE stream](#sse-stream), the
[flags snapshot](#flags-snapshot-poll-fallback), reading flags
(`GET /api/environments/{env_id}/flags[/{key}]`), and reporting
[impressions](#ingest-impressions) and [events](#ingest-events). Every other
endpoint returns `403` for an SDK key.

For CI/CD, Terraform, the Kubernetes operator, or any other automation, use a
[service account](#service-accounts) token (`cgs_`): it has its own project
roles and always expires. A personal access token (`pat_`, see
[Personal Access Tokens](#personal-access-tokens)) acts *as its owning user*
— same role, same project memberships — and can be capped to read-only; use
it for your own scripts.

A dashboard session is server-side and revocable: the cookie holds only a
random session id. Some sensitive changes (roles, administrators, single
sign-on settings, service-account tokens) need a dashboard session with a
sign-in or re-authentication in the last 15 minutes, and refuse tokens
(`403`, `session_required` or `reauthentication_required`).

Dashboard mutation requests also require:

```http
X-Checkgate-Request: true
```

This header is required for all state-changing requests from browser clients (CSRF protection). SDK clients using `Authorization: Bearer` are exempt.

---

## Auth

### Login

```http
POST /api/auth/login
Content-Type: application/json
```

**Request Body**

```json
{
  "email": "admin@example.com",
  "password": "your-password"
}
```

**Response** `200 OK`

```json
{
  "email": "admin@example.com",
  "name": "Juan Dela Cruz",
  "role": "admin",
  "workspace_name": "Acme Corp",
  "is_setup_complete": true
}
```

Sets an `HttpOnly` `SameSite=Strict` session cookie valid for 7 days. The server enforces the expiry and checks the account and its current role on every authenticated request. Deleting an account invalidates its existing sessions.

**Response** `401 Unauthorized`

```json
{
  "error": "Incorrect email or password.",
  "attempts_remaining": 4
}
```

**Response** `429 Too Many Requests` — this client is locked out of the account after
`LOGIN_MAX_FAILURES_PER_CLIENT` (default 5) failures in 10 minutes, or the account is locked
for every client after `LOGIN_MAX_FAILURES_PER_ACCOUNT` (default 50); see
[Login lockout](./self-hosting.md#login-lockout). `attempts_remaining` counts the calling
client's own failures only.

```json
{
  "error": "Too many failed attempts. Account locked for 15 minutes.",
  "retry_after_seconds": 900
}
```

---

### Logout

```http
POST /api/auth/logout
```

Clears the session cookie.

**Response** `204 No Content`

---

### Get Current User

```http
GET /api/auth/me
```

**Response** `200 OK` — returns the authenticated user (same shape as login response, includes `is_setup_complete`). <Since v="0.3.0" /> Login, setup and this route also return the account's `user_id`.

**Response** `401 Unauthorized` — no valid session.

---

### Workspace Info

```http
GET /api/auth/workspace
```

Public endpoint — no auth required. Returns the workspace name for the login page.

**Response** `200 OK`

```json
{ "workspace_name": "Acme Corp", "is_setup_complete": true }
```

---

### Single sign-on (browser) <Since v="0.3.0" />

```http
GET  /api/auth/providers                   enabled providers: [{ "slug", "name" }] (public)
GET  /api/auth/oidc/{slug}/start           redirects to the provider
GET  /api/auth/oidc/{slug}/callback        the provider redirects back here
POST /api/auth/sso-invite/start            redeems a sign-in invite: { "code", "provider" }
```

Used by the dashboard's login page and invite links; not for scripts. See
[Single sign-on](/sso/).

---

## First-Run Setup

These endpoints exist only until the first admin has been created; afterwards
both return `404`. They require the installation's one-time **setup token** in
a header (never a query parameter):

```http
X-Checkgate-Setup-Token: <token>
```

The token is the server's `SETUP_TOKEN` value, or — when that is unset — a
random token each instance writes to its `SETUP_TOKEN_FILE` on boot (see
[Self-Hosting → First-run setup](./self-hosting.md#first-run-setup)). A missing
or wrong token returns `401`.

### Get the Seeded SDK Key

```http
GET /api/setup/key
X-Checkgate-Setup-Token: <token>
```

**Response** `200 OK` — the SDK key generated on first boot, in the same shape
as [Create SDK Key](#sdk-keys) (`id`, `name`, `key`, `prefix`, `environment_id`,
`environment_name`, `created_at`).

### Complete Setup

```http
POST /api/setup/complete
Content-Type: application/json
X-Checkgate-Request: true
X-Checkgate-Setup-Token: <token>
```

```json
{
  "workspace_name": "Acme Corp",
  "project_name": "My App",
  "name": "Juan Dela Cruz",
  "email": "admin@example.com",
  "password": "at-least-8-characters"
}
```

**Response** `200 OK` — the new admin (same shape as [Login](#login)), with a
session cookie set.

| Status | Meaning |
|--------|---------|
| `401` | Missing or invalid setup token |
| `404` | Setup is already complete |
| `409` | An account with this email already has a password |
| `422` | Missing field or password shorter than 8 characters |

Setup is atomic: it runs in one transaction under a PostgreSQL advisory lock
and re-checks completion while holding it, so if several requests race — on
one instance or many — exactly one creates the admin and the others get `404`.

---

## Rate Limits

Requests are limited per client IP, with a separate budget per kind of
endpoint. Defaults (requests per minute, configurable — see
[Self-Hosting → Rate limits](./self-hosting.md#rate-limits)):

| Class | Endpoints | Default |
|-------|-----------|---------|
| Auth | `POST /api/auth/login`, `/api/setup/*` | 20 |
| API | every other `/api/*` route | 300 |
| SDK | `GET /flags/snapshot` | 600 |
| SSE connect | opening `GET /stream` (events on an open stream are not counted) | 120 |
| Ingest | `POST /api/environments/{env_id}/impressions` and `/events` | 600 |
| — | `GET /health`, `/health/live`, `/health/ready`, dashboard files | never limited |

A refused request gets `429 Too Many Requests` with a `Retry-After` header
(seconds) and:

```json
{
  "error": "Too many requests. Please slow down and try again shortly.",
  "retry_after_seconds": 3
}
```

Impression and event ingestion additionally has a **quota per credential**
(each SDK key, and each user ingesting with a session or token), shared by all
instances: 20,000 requests and 60,000 rows per minute by default, where a row
counts as one unit, or one unit per started KiB of body if that is larger. A
request over either budget gets the same `429` response (`Retry-After` at most
61 s) and none of its rows are stored. See
[Self-Hosting → Per-key ingest quota](./self-hosting.md#per-key-ingest-quota).

---

## Projects

Projects are the top-level namespace for environments, flags, and SDK keys. Workspace admins can manage all projects; other users see only projects they are members of.

### List Projects

```http
GET /api/projects
```

Returns all projects the caller has access to (all projects for workspace admins; only member projects for others).

**Response** `200 OK`

```json
[
  {
    "id": "550e8400-e29b-41d4-a716-446655440000",
    "name": "Mobile App",
    "slug": "mobile-app",
    "environment_count": 3,
    "member_count": 4,
    "created_at": "2026-04-18T00:00:00Z"
  }
]
```

---

### Get Project

```http
GET /api/projects/{project_id}
```

Any member of the project (workspace admins always have access).

**Response** `200 OK`

```json
{
  "id": "550e8400-e29b-41d4-a716-446655440000",
  "name": "Mobile App",
  "slug": "mobile-app",
  "created_at": "2026-04-18T00:00:00Z"
}
```

**Response** `403 Forbidden` — the caller is not a member of the project.

**Response** `404 Not Found` — project does not exist.

---

### Create Project

```http
POST /api/projects
Content-Type: application/json
```

Admin only. Creates a new, empty project: add its environments (`POST /api/projects/{project_id}/environments`) and SDK keys before creating flags. (Only the first project, created at setup, is seeded with environments and an SDK key.)

**Request Body**

```json
{ "name": "Mobile App" }
```

**Response** `200 OK` — returns the created project.

**Response** `409 Conflict` — slug derived from the name already exists.

---

### Rename Project

```http
PATCH /api/projects/{project_id}
Content-Type: application/json
```

```json
{ "name": "Mobile App v2" }
```

Needs `project.manage`.

**Response** `200 OK` — returns the updated project.

---

### Delete Project

```http
DELETE /api/projects/{project_id}
```

Needs `project.manage`, plus, for every environment of the project, the permission to change its flags (`flag.write`, or `flag.write_protected` if protected) and `change.approve` where approval is required; see [Roles and permissions](/guide/roles-and-permissions). Cascades to all environments, flags, SDK keys, and impressions in the project.

**Response** `204 No Content`

**Response** `422 Unprocessable Entity` — cannot delete the last project.

---

## Project Members

### List Members

```http
GET /api/projects/{project_id}/members
```

**Response** `200 OK`

```json
[
  {
    "user_id": 1,
    "name": "Juan Dela Cruz",
    "email": "juan.delacruz@example.com",
    "role": "admin",
    "role_id": 3,
    "role_name": "Project admin"
  }
]
```

`role` is the built-in key (`viewer`, `editor`, `admin` = Project admin) or `custom`. `role_id` and `role_name` are new in 0.3.0.

---

### Add Member

```http
POST /api/projects/{project_id}/members
Content-Type: application/json
```

```json
{ "user_id": 2, "role": "editor" }
```

- Give either `role` (`"admin"`, `"editor"` or `"viewer"`) or `role_id` (any role, custom roles included, from [List Roles](#list-roles)).
- Needs `project.members.manage`. You can give only roles whose permissions you hold yourself in the project (workspace admins hold all), and you can't change your own membership unless you are a workspace admin.
- If the user is already a member, their role is changed (the old role must also be within your permissions).
- Giving or taking away a role that holds `project.members.manage`, `environment.manage`, `sdk_key.manage` or `project.manage` needs a dashboard session with a sign-in in the last 15 minutes (`403`, `session_required` / `reauthentication_required`); tokens can still assign other roles.

**Response** `200 OK` — returns the member.

**Response** `403 Forbidden` — `code`: `grant_ceiling` or `self_change`.

**Response** `422 Unprocessable Entity` — unknown role, or neither / both of `role` and `role_id`.

::: info Since 0.3.0
`role: "admin"` gives the built-in **Project admin**, which can manage members, environments and SDK keys. In 0.2.x it gave an editor's rights. Existing project admins were migrated to editors.
:::

---

### Update Member Role

```http
PATCH /api/projects/{project_id}/members/{user_id}
Content-Type: application/json
```

```json
{ "role": "viewer" }
```

Same rules as [Add Member](#add-member) (`role` or `role_id`; the old and the new role must be within your permissions).

**Response** `204 No Content`

---

### Remove Member

```http
DELETE /api/projects/{project_id}/members/{user_id}
```

Needs `project.members.manage`, and the member's role must be within your permissions.

**Response** `204 No Content`

Since 0.2.1, the removed user's open `/stream` connections (session or personal access
token) that cover the project close on every instance, through Redis; nobody else's streams
are affected. If Redis does not deliver the signal, each stream also re-checks its user's
access every `SSE_SESSION_RECHECK_SECS` (default 30) and closes then. A reconnect is
authorized again: a user left with access to no environment gets `403`.

---

## Environments

Environments are scoped to a project. All environment routes are nested under `/api/projects/{project_id}/environments`.

### List Environments

```http
GET /api/projects/{project_id}/environments
```

**Response** `200 OK`

```json
[
  {
    "id": "550e8400-e29b-41d4-a716-446655440000",
    "name": "Production",
    "slug": "production",
    "color": "#ef4444",
    "is_default": false,
    "created_at": "2026-04-10T00:00:00Z"
  }
]
```

---

### Create Environment

```http
POST /api/projects/{project_id}/environments
Content-Type: application/json
```

**Request Body**

```json
{
  "name": "Canary",
  "slug": "canary",
  "color": "#f59e0b"
}
```

- `name` — required, max 100 characters
- `slug` — required, max 64 characters, lowercase alphanumerics and hyphens only
- `color` — optional, must be a valid hex color (`#rgb` or `#rrggbb`); defaults to `#6366f1`

**Response** `200 OK` — returns the created environment.

**Response** `409 Conflict` — slug already exists in this project.

---

### Delete Environment

```http
DELETE /api/projects/{project_id}/environments/{env_id}
```

Needs `environment.manage`, plus the permission to change the environment's flags (`flag.write`, or `flag.write_protected` if protected) and, if it requires approval, `change.approve`. Audited (`env.delete`).

**Response** `204 No Content`

**Response** `422 Unprocessable Entity` — cannot delete the default or the last environment.

---

### Set Default Environment

```http
POST /api/projects/{project_id}/environments/{env_id}/default
```

**Response** `200 OK` — returns the updated environment with `is_default: true`.

---

### Set Approval Requirement

```http
POST /api/projects/{project_id}/environments/{env_id}/require-approval
Content-Type: application/json
```

```json
{ "require_approval": true }
```

When enabled, `PATCH` requests against flags in this environment no longer apply immediately — see [Partially Update a Flag](#partially-update-a-flag) and [Change Requests](#change-requests).

Needs `environment.manage`. Turning it off also needs `change.approve`; in a protected environment any change needs `flag.write_protected`. Every change is recorded in the audit log (`env.policy.update`).

**Response** `200 OK` — returns the updated environment.

---

### Set Protection <Since v="0.3.0" />

```http
POST /api/projects/{project_id}/environments/{env_id}/protected
Content-Type: application/json
```

```json
{ "protected": true }
```

In a protected environment, flag and segment writes (create, change, delete, archive, promote into, schedule, approve) need `flag.write_protected` instead of `flag.write`. Independent of approval. Needs `environment.manage`; turning it off also needs `flag.write_protected`. Audited (`env.policy.update`). Environments list a `protected` field.

**Response** `200 OK` — returns the updated environment.

---

## Roles <Since v="0.3.0" />

See [Roles and permissions](/guide/roles-and-permissions).

### List Permissions

```http
GET /api/permissions
```

The permission catalog: `id`, `scope` (`workspace` or `project`), `grantable` (whether a role may contain it), `description`.

### List Roles

```http
GET /api/roles
```

Built-in and custom roles: `id`, `key` (`viewer`, `editor`, `admin`, or `null` for a custom role), `builtin`, `name`, `description`, `permissions`, `updated_at`; for workspace admins also `assignments` (how many memberships use it).

### Role Assignments

```http
GET /api/roles/{id}/assignments
```

Workspace admin. Who has the role, in which project: `project_id`, `project_name`, and either a person (`user_id`, `email`, `name`) or a group (`group_id`, `group_name`). `assignments` counts both.

### Create, Duplicate, Change and Delete Roles

```http
POST   /api/roles                  { "name": "Release manager", "description": "", "permissions": ["flag.write_protected", "change.approve"] }
POST   /api/roles/{id}/duplicate   { "name": "Copy of Editor" }   (name optional)
PATCH  /api/roles/{id}             { "name"?, "description"?, "permissions"? }
DELETE /api/roles/{id}
```

Workspace admin, from a dashboard session with a sign-in or re-authentication in the last 15 minutes (`403`, `code` `session_required` or `reauthentication_required`). Rules:

- `permissions` must be project permissions from the catalog; `project.read` is always added.
- Names are 1–64 characters and unique.
- At most 50 custom roles (`409`, `role_limit`).
- Built-in roles can't be changed or deleted (`409`, `builtin_role`). Duplicate one instead.
- A role that is still assigned can't be deleted (`409`, `role_in_use`, with `assignments`).
- A change applies to the next request of everyone with the role.

Responses: `201 Created` with the role (create, duplicate), `200 OK` (change), `204 No Content` (delete).

### Member Candidates

```http
GET /api/projects/{project_id}/member-candidates
```

Needs `project.members.manage`. Enabled accounts that are not members yet (`id`, `name`, `email`), for adding members without access to the user list.

---

## Groups <Since v="0.3.0" />

See [Groups and provisioning](/guide/groups-and-provisioning). Effective permissions in a project are the union of a person's own role and the roles of their unexpired group memberships there.

### Groups (workspace admin)

```http
GET    /api/groups
POST   /api/groups                          { "name": "Release managers", "description": "" }
GET    /api/groups/{id}
PATCH  /api/groups/{id}                     { "name"?, "description"? }
DELETE /api/groups/{id}
POST   /api/groups/{id}/members             { "user_id": 42 }
DELETE /api/groups/{id}/members/{user_id}   [?provider={provider_id}]
```

The list gives `id`, `name`, `description`, `manual_members`, `external_members` (from sign-in, not expired), `projects`, `mappings`. A group's detail adds `members` (`source` `manual` or `provider`, `provider`, `expires_at`, `expired`), `member_count`, `grants` (project roles) and `mapping_rules`. `GET /api/groups/{id}?member_q=&member_limit=50&member_offset=0` returns one page of members (name or email filter; same bounds as the user list); `member_count` is the number matching. Without `member_limit` every member is listed. Names are 1–64 characters and unique; at most 500 groups (`409`, `group_limit`). Removing a membership with `?provider=` removes the one from that provider until the person's next sign-in. Adding or removing people in a group that holds a role managing members, environments, SDK keys or the project, or deleting such a group, needs a dashboard session with a recent sign-in.

### Group roles in a project

```http
GET    /api/projects/{project_id}/groups                    (project.read)
PUT    /api/projects/{project_id}/groups/{group_id}         { "role": "editor" } or { "role_id": 7 }
DELETE /api/projects/{project_id}/groups/{group_id}
GET    /api/projects/{project_id}/group-candidates          (dashboard session)
```

`PUT` and `DELETE` need `project.members.manage` and follow the membership rules: the grant ceiling over the role given and the role taken away (`403`, `grant_ceiling`); no change to a group you are in unless you are a workspace administrator (`403`, `self_change`); a dashboard session with a recent sign-in for administering roles (`403`, `session_required` or `reauthentication_required`). `204 No Content`.

### Effective access

```http
GET    /api/projects/{project_id}/access                    (project.members.manage)
GET    /api/users/{id}/access                               (workspace admin)
DELETE /api/users/{id}/external-groups [?provider={id}]     (workspace admin)
```

Per person (or per project): `direct` role, `groups` with their roles, and the resulting `permissions`. Workspace administrators are not listed per project: they hold every permission. Both read at most 10,000 grants: the person's view then says `"truncated": true`, the project's view sends the header `X-Checkgate-Truncated: true`. `DELETE …/external-groups` removes a person's memberships from identity providers; only a sign-in that starts afterwards can give them back. It returns `memberships_removed`.

### Identity provider groups and provisioning (workspace admin)

```http
GET    /api/identity-providers/{id}/provisioning
PUT    /api/identity-providers/{id}/provisioning                  { "jit_mode": "off", "jit_values": [], "group_grant_hours": 24 }
POST   /api/identity-providers/{id}/group-mappings                { "claim": "groups", "value": "/checkgate/release", "group_id": 3 }
DELETE /api/identity-providers/{id}/group-mappings/{mapping_id}
```

`jit_mode`: `off` (default), `claim` (needs `jit_values`, `values_required`), or `tenant` (Entra ID with a tenant or Google Workspace with allowed domains only, `tenant_required`). `group_grant_hours`: 1–720. `claim`: `groups` or `roles`, which must be configured for the provider (`claim_not_configured`). At most 500 mappings per provider. Changes need a dashboard session with a recent sign-in. `GET` also returns how many people are in each synchronization state (`sync`) and the recent provisioning and synchronization events (`recent`).

### Administrator recovery

```http
POST /api/users/{id}/sso-invites
GET  /api/sso-recovery-requests
POST /api/sso-recovery-requests/{id}/approve
POST /api/sso-recovery-requests/{id}/reject
```

For an account that is a workspace administrator or has emergency access, `POST …/sso-invites` answers `202 Accepted` with `{ "status": "approval_required", "request_id", "url", "expires_at" }`. The `url` is shown once and works only after another administrator approves. With no other administrator who could approve, it answers `409` with `code` `approver_required`.

`approve` (`204 No Content`) needs a dashboard session with a recent sign-in. The approver must not be the requester or the account itself, and must have been an administrator, unchanged, since at least a day before the request (`403`, `independent_approver_required`). The approver never receives the link. `reject` records a rejection, or a cancellation for the requester's own request, and the link stops working.

An ordinary invite stops working once its account is an administrator. Making an account an administrator (`PATCH /api/users/{id}`) or giving it emergency access unlinks identities that were linked through ordinary invites; the response's `identities_unlinked` says how many.

When nobody can approve, see [Recovering administrator access](/sso/enforcement#recovering-administrator-access).

## Single sign-on <Since v="0.3.0" />

Identity providers and the sign-in policy, for workspace administrators. See
[Single sign-on](/sso/) and [Requiring single sign-on](/sso/enforcement).

```http
GET    /api/identity-providers                     (workspace admin)
GET    /api/identity-providers/presets             (workspace admin)
POST   /api/identity-providers                     (recent sign-in)
PATCH  /api/identity-providers/{id}                (recent sign-in)
DELETE /api/identity-providers/{id}                (recent sign-in)
POST   /api/identity-providers/{id}/test           (workspace admin)
POST   /api/identity-providers/{id}/test-sign-in   (dashboard session)
GET    /api/identity-providers/test-result         (dashboard session)
GET    /api/sso/policy                             (workspace admin)
PUT    /api/sso/policy                             (recent sign-in)
PUT    /api/users/{id}/emergency-access            { "enabled": true }   (recent sign-in)
```

- "Recent sign-in" means a workspace administrator's dashboard session with
  a sign-in or re-authentication in the last 15 minutes; tokens are refused.
  "Dashboard session" means an administrator's session, not a token.
- A provider has a `slug` (the short name in the callback URL), a
  `display_name`, a `preset` (`generic`, `kanidm`, `keycloak`, `entra`,
  `okta`, `google`), the `issuer`, `client_id` and `client_secret`, and
  optional `scopes`, `signing_algs`, `groups_claim`, `roles_claim`,
  `allowed_domains` (Google) and `enabled`. The client secret is write-only:
  responses carry only `has_client_secret`. `presets` lists each preset's
  defaults and compatibility.
- `test` checks the callback URL, the client secret, the metadata and the
  keys, and reports each check. `test-sign-in` returns `{ "authorize_url" }`;
  after you sign in there, `test-result` returns the mapped claims once, and
  the provider counts as verified.
- `PUT /api/sso/policy` takes `mode` (`optional` or `required`),
  `pat_max_days`, `pat_idle_days` and `sso_fresh_days` (each 1–90). Turning
  enforcement on is refused until its conditions hold (see
  [Before you turn it on](/sso/enforcement#before-you-turn-it-on)).
- Giving emergency access needs a second administrator (see
  [Administrator grants](#administrator-grants)).

Provisioning, group mappings, invites and administrator recovery are under
[Groups](#identity-provider-groups-and-provisioning-workspace-admin). Every
change and test is audited.

---

## Flags

Flag endpoints remain environment-scoped via `{env_id}` (UUID). The environment UUID can be obtained from the environments list.

### List Flags

```http
GET /api/environments/{env_id}/flags?limit=200&offset=0&include_archived=false&tag=checkout
```

All query parameters are optional: `limit` (default 200, capped at 500), `offset` (capped at
1,000,000), `include_archived` (default `false`), and `tag` (only flags carrying that exact tag).

**Response** `200 OK`

```json
[
  {
    "key": "new-checkout-flow",
    "is_enabled": true,
    "rollout_percentage": 50,
    "description": "New checkout UI rollout",
    "rules": []
  }
]
```

**Response** `404 Not Found` — environment does not exist.

---

### Get a Flag

```http
GET /api/environments/{env_id}/flags/{key}
```

**Response** `200 OK` — returns the flag object.

**Response** `404 Not Found` — flag or environment does not exist.

---

### Create or Replace a Flag

```http
POST /api/environments/{env_id}/flags
Content-Type: application/json
```

Creates a flag. If the key already exists in this environment, replaces it entirely unless the environment requires approval. In that case replacement returns `409 Conflict`; use PATCH to submit a change request.

In an environment that [requires approval](#set-approval-requirement) (since 0.2.0), only an **inert** flag is created at once: `is_enabled: false` with no `disabled_value` (or `disabled_value: false`), which serves the built-in `false` and nothing else. Any other creation — an enabled flag, or a disabled one with its own off value — returns `202 Accepted` with a pending [change request](#change-requests) whose `action` is `create`: nothing is stored or served to SDKs until someone other than the requester approves it. While one creation of a key is pending, another returns `409 Conflict`.

A [`propose`-scoped token](#token-scopes) (since 0.2.0) gets `403 Forbidden`: a new flag is served to SDKs at once, and even a disabled one makes code that already reads the key get `false` instead of its own default, so creating flags is left to people.

**Request Body**

```json
{
  "key": "new-checkout-flow",
  "is_enabled": true,
  "rollout_percentage": 50,
  "description": "New checkout UI rollout",
  "rules": []
}
```

**Response** `200 OK` — returns the created flag.

**Response** `202 Accepted` — the environment requires approval and the flag is not inert; returns the pending `create` change request, not a flag.

**Response** `403 Forbidden` — the caller uses a `propose` or `read_only` token, or lacks write access to the project.

**Response** `409 Conflict` — the environment requires approval and the key exists or already has a pending creation.

**Response** `422 Unprocessable Entity` — invalid flag key or `rollout_percentage` out of range.

---

### Partially Update a Flag

```http
PATCH /api/environments/{env_id}/flags/{key}
Content-Type: application/json
```

Applies a JSON merge patch. Only the provided fields are updated; omitted fields retain their current values.

```json
{ "rollout_percentage": 100 }
```

```json
{ "is_enabled": false }
```

**Response** `200 OK` — returns the updated flag (applied immediately).

**Response** `202 Accepted` — the environment has `require_approval` set, **or the caller uses a [`propose` token](#token-scopes)** (always, in any environment); the patch was validated and queued as a pending [change request](#change-requests) instead of applied. Returns the created change request, not the flag (which is unchanged).

**Response** `404 Not Found` — flag does not exist.

**Response** `422 Unprocessable Entity` — the flag is over a configuration limit (since 0.1.31;
stored flags keep working, only writes are checked): more than 500 rules; the same segment
referenced twice, or more than 50 distinct segments; a prerequisite on the flag itself, listed
twice, or more than 50 prerequisites; more than 100 variants. The same applies to
[Create or Replace a Flag](#create-or-replace-a-flag). Segments are limited to 500 rules.

---

### Delete a Flag

```http
DELETE /api/environments/{env_id}/flags/{key}
```

Deletes the flag and broadcasts a `DELETE` event to connected SDK clients. Returns `409 Conflict` when the environment requires approval, preventing deletion and recreation from bypassing review.

**Response** `204 No Content`

---

### Promote a Flag

```http
POST /api/environments/{env_id}/flags/{key}/promote
Content-Type: application/json
```

Copies the flag's configuration from `{env_id}` to another environment atomically. The caller must have write access to the target project. Returns `409 Conflict` when the target environment requires approval; submit a PATCH there for review instead.

**Request Body**

```json
{ "target_env_id": "uuid-of-target-environment" }
```

**Response** `200 OK` — returns the flag as it now exists in the target environment.

---

### Archive or Unarchive a Flag

```http
POST /api/environments/{env_id}/flags/{key}/archive
POST /api/environments/{env_id}/flags/{key}/unarchive
```

No request body. Requires **editor** role or above.

Archiving only hides a flag from the default list (`GET …/flags` without
`include_archived=true`); it has **no effect on evaluation**. SDKs keep receiving and evaluating
an archived flag exactly as before, so no SSE update or webhook is sent. Each call is recorded in
the audit log (`ARCHIVE` / `UNARCHIVE`).

**Response** `200 OK` — returns the flag with its metadata; `archived_at` (RFC 3339) is present
while the flag is archived.

**Response** `404 Not Found` — flag does not exist in this environment.

---

### Evaluate a Flag (Playground)

```http
POST /api/environments/{env_id}/flags/{key}/evaluate
```

Evaluates a flag for a hypothetical user and explains the result, with the SDK engine and the
configuration SDKs are served (segments expanded). It changes nothing: no audit entry, no
impression, and the request body is neither logged nor stored. Any project member may call it,
`read_only` tokens included; SDK keys may not.

```json
{ "targeting_key": "user-123", "attributes": { "plan": "pro", "seats": 12, "beta": true } }
```

Attribute values must be strings, numbers or booleans (numbers and booleans are evaluated as
their string form, as SDKs receive them). Limits: targeting key 512 bytes, 100 attributes,
names 128 bytes, values 1024 bytes.

**Response** `200 OK`

```json
{
  "environment_id": "…", "flag_key": "new-checkout", "flag_type": "boolean",
  "revision": 1042,
  "enabled": true, "value": true, "reason": "TARGETING_MATCH",
  "matched_rule": {
    "rule": { "attribute": "plan", "operator": "equals", "values": ["pro"] },
    "source_index": 1, "segment_key": "paying", "segment_rule_index": 0
  },
  "prerequisites": [],
  "referenced_attributes": ["country", "plan"],
  "missing_attributes": ["country"]
}
```

`reason` is one of `DISABLED`, `PREREQUISITE_FAILED`, `TARGETING_MATCH`, `ROLLOUT_EXCLUDED`,
`SPLIT`, `DEFAULT`, `STATIC`. `matched_rule.source_index` is the rule's index as stored (and shown
in the dashboard); `segment_key`/`segment_rule_index` say which segment rule matched.
`rollout` (`{ percentage, bucket }`) and `variant` (`{ index, weight, total_weight, value }`)
appear when hashing was involved. `prerequisites` lists the flag's own prerequisites as checked
(`outcome`: `satisfied`, `unsatisfied`, `not_found`, `limit_exceeded`), with each one's
`result` and `revision`.

**Response** `422 Unprocessable Entity` — invalid body; `{ "error": "…" }` says why.
**Response** `404 Not Found` — no such flag in this environment.
**Response** `503 Service Unavailable` with `Retry-After: 1` — this instance is already running
`PLAYGROUND_MAX_CONCURRENT` playground evaluations (since 0.2.1); retry shortly. Requests are
refused at once rather than queued.

---

## Segments

Segments are named, reusable groups of targeting rules scoped to an environment. A flag [targeting rule](#targetingrule-object) can reference a segment by `segment_key` instead of repeating the rules inline; the server expands the reference before flags reach SDK clients. Editing or deleting a segment automatically re-broadcasts every flag that references it. Segment writes return `409 Conflict` in environments that require approval, because they can change the behavior of existing flags. Segment keys follow the same constraints as flag keys (alphanumerics, underscores, hyphens; max 100 chars). Writes require **editor** role or above.

### List Segments

```http
GET /api/environments/{env_id}/segments
```

**Response** `200 OK`

```json
[
  {
    "id": "550e8400-e29b-41d4-a716-446655440000",
    "environment_id": "660e8400-e29b-41d4-a716-446655440001",
    "name": "Beta Users",
    "key": "beta-users",
    "description": "Internal beta cohort",
    "rules": [
      { "attribute": "plan", "operator": "equals", "values": ["beta"] }
    ],
    "created_at": "2026-07-04T00:00:00Z"
  }
]
```

---

### Get a Segment

```http
GET /api/environments/{env_id}/segments/{key}
```

**Response** `200 OK` — returns the segment object.

**Response** `404 Not Found` — segment does not exist.

---

### Create a Segment

```http
POST /api/environments/{env_id}/segments
Content-Type: application/json
```

Editor role or above.

**Request Body**

```json
{
  "name": "Beta Users",
  "key": "beta-users",
  "description": "Internal beta cohort",
  "rules": [
    { "attribute": "plan", "operator": "equals", "values": ["beta"] }
  ]
}
```

- `name` — required
- `key` — required, alphanumerics, underscores, hyphens; max 100 chars
- `description` — optional
- `rules` — array of [TargetingRule](#targetingrule-object) objects; defaults to `[]`

**Response** `200 OK` — returns the created segment.

**Response** `422 Unprocessable Entity` — invalid segment key.

---

### Partially Update a Segment

```http
PATCH /api/environments/{env_id}/segments/{key}
Content-Type: application/json
```

Editor role or above. Only the provided fields are updated; omitted fields retain their current values, and `"description": null` clears the description. Flags referencing this segment are re-broadcast to connected SDK clients.

```json
{ "rules": [ { "attribute": "plan", "operator": "equals", "values": ["beta", "trial"] } ] }
```

**Response** `200 OK` — returns the updated segment.

**Response** `404 Not Found` — segment does not exist.

---

### Delete a Segment

```http
DELETE /api/environments/{env_id}/segments/{key}
```

Editor role or above. Flags referencing this segment are re-broadcast without the segment's rules.

**Response** `204 No Content`

**Response** `404 Not Found` — segment does not exist.

---

## Change Requests

Created by a flag `PATCH` in environments with [`require_approval`](#set-approval-requirement)
enabled, by every `PATCH` made with a [`propose` token](#token-scopes), and (since 0.2.0) by
creating a flag that is not inert in such an environment. A change request captures a flag
`PATCH` (`action: "update"`) or a new flag (`action: "create"`, `patch` is the whole creation
body) that hasn't been applied yet — see [Partially Update a Flag](#partially-update-a-flag) and
[Create or Replace a Flag](#create-or-replace-a-flag) for how one gets created. Someone other than the
requester must approve it (self-approval is rejected); admins may cancel anyone's pending request,
mirroring how workspace admins bypass project membership elsewhere.

### List Change Requests

```http
GET /api/environments/{env_id}/change-requests?status=pending
```

`status` is optional — one of `pending`, `approved`, `rejected`, `cancelled`. Omit to list all.

**Response** `200 OK`

```json
[
  {
    "id": 1,
    "environment_id": "550e8400-e29b-41d4-a716-446655440000",
    "flag_key": "dark_mode",
    "action": "update",
    "patch": { "is_enabled": true },
    "requested_by": "alice@acme.com",
    "status": "pending",
    "reviewed_by": null,
    "reason": null,
    "created_at": "2026-07-04T00:00:00Z",
    "reviewed_at": null
  }
]
```

---

### Approve Change Request

```http
POST /api/environments/{env_id}/change-requests/{id}/approve
```

Applies the stored patch to the flag's *current* state (not a stale snapshot from when the request was filed) and marks the request approved. For a `create` request, inserts the new flag; the audit log records the reviewer as actor, with `change_request_id` and `requested_by` in its metadata.

**Response** `200 OK` — returns the updated (or created) flag.

**Response** `403 Forbidden` — the caller is the original requester, or uses a `propose` or `read_only` token (neither can ever approve or reject).

**Response** `409 Conflict` — the request is no longer pending (already approved/rejected/cancelled), or it is a `create` request and the key exists by now (the request stays pending; reject or cancel it).

---

### Reject Change Request

```http
POST /api/environments/{env_id}/change-requests/{id}/reject
Content-Type: application/json
```

```json
{ "reason": "Not ready for this rollout yet" }
```

`reason` is optional. The flag is never touched.

**Response** `204 No Content`

---

### Cancel (Withdraw) Change Request

```http
DELETE /api/environments/{env_id}/change-requests/{id}
```

Only the original requester or a workspace admin may cancel, and only while still `pending`. A `propose` token may cancel only its owner's own requests — the admin override does not apply to it.

**Response** `204 No Content`

**Response** `404 Not Found` — no such pending request, or the caller doesn't own it.

---

## Flag Schema

### Flag Object

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `key` | `string` | Yes | Unique within environment. Alphanumerics, underscores, hyphens. Max 100 chars. Immutable after creation. |
| `is_enabled` | `boolean` | Yes | Master switch. `false` always evaluates to the disabled result. |
| `rollout_percentage` | `integer \| null` | No | 0–100. `null` is treated as 100%. |
| `description` | `string \| null` | No | Human-readable description. |
| `rules` | `TargetingRule[]` | No | Targeting rules, evaluated in order (first match wins). Defaults to `[]`. |
| `flag_type` | `"boolean" \| "string" \| "integer" \| "json"` | No | Variant type. Defaults to `"boolean"`. |
| `default_value` | any (matching `flag_type`) | No | Returned when enabled, inside the rollout, and no rule matched. |
| `disabled_value` | any (matching `flag_type`) | No | Returned when disabled, outside the rollout, or a prerequisite fails. |
| `variants` | `WeightedVariant[]` | No | Weighted multivariate distribution — see [Weighted Variants](guide/concepts.md#weighted-variants-a-b-testing). Defaults to `[]`. |
| `prerequisites` | `Prerequisite[]` | No | Other flags this flag depends on — see [Prerequisite Flags](guide/concepts.md#prerequisite-flags). Defaults to `[]`. |
| `tags` | `string[]` | No | Free-form lifecycle/organization tags. Defaults to `[]`. |
| `owner_email` | `string \| null` | No | Email of the flag's owner. Omitted from reads made with an SDK key (SDK keys are public). |
| `archived_at` | ISO-8601 string \| null | No | Set when the flag is archived; `null` for active flags. |

### TargetingRule Object

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `attribute` | `string` | Yes* | User attribute name to match against. Not required when `segment_key` is set. |
| `operator` | `Operator` | Yes* | Comparison operator. Not required when `segment_key` is set. |
| `values` | `string[]` | Yes* | One or more values to match. At least one must match. Not required when `segment_key` is set. |
| `segment_key` | `string \| null` | No | References a named segment instead of a concrete attribute check. Expanded server-side before reaching SDKs. |
| `variant` | any (matching `flag_type`) | No | Value returned when this rule matches (non-boolean flags). Falls back to `default_value` if unset. |

### Operator Enum

| Value | Description |
|-------|-------------|
| `equals` | Attribute value equals any of the provided values |
| `not_equals` | Attribute value does not equal any of the provided values |
| `contains` | Attribute value contains any of the provided values as a substring |
| `starts_with` | Attribute value starts with any of the provided values |
| `ends_with` | Attribute value ends with any of the provided values |
| `greater_than` | Attribute, parsed as a number, is greater than any of the provided values |
| `greater_than_or_equal` | Attribute, parsed as a number, is greater than or equal to any of the provided values |
| `less_than` | Attribute, parsed as a number, is less than any of the provided values |
| `less_than_or_equal` | Attribute, parsed as a number, is less than or equal to any of the provided values |

Non-numeric attribute or rule values never match the four numeric operators (no error — the
comparison is simply skipped).

### WeightedVariant Object

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `weight` | `integer` | Yes | Relative weight. Weights need not sum to 100 — normalized against their total. |
| `value` | any (matching `flag_type`) | Yes | The variant value returned when this weighted bucket is selected. |

### Prerequisite Object

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `flag_key` | `string` | Yes | The prerequisite flag's key. |
| `required_value` | any (matching the prerequisite's `flag_type`) | No | The value the prerequisite must resolve to. Omit to just require it be enabled. |

---

## Impressions

### Ingest Impressions

```http
POST /api/environments/{env_id}/impressions
Authorization: Bearer sk_live_your_key
Content-Type: application/json
```

Reports a batch of flag evaluation events from an SDK client. Accepts an SDK key bound to `env_id`, or a user (session or `read_write` token) with write access to the environment — viewers and `read_only` tokens get `403`. CSRF header not required for Bearer-authenticated requests.

**Request Body** — array of up to 500 impression objects

```json
[
  {
    "flag_key": "checkout_v2",
    "user_id": "user-123",
    "value": "true",
    "context": { "plan": "pro" },
    "evaluated_at": "2026-04-18T10:00:00Z"
  }
]
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `flag_key` | `string` | Yes | The evaluated flag key |
| `user_id` | `string \| null` | No | User identifier; `null` for anonymous |
| `value` | `string` | Yes | Evaluation result (e.g. `"true"`, `"false"`) |
| `context` | `object \| null` | No | Evaluation context attributes |
| `evaluated_at` | ISO-8601 string | No | When the evaluation happened. Defaults to server receive time; the SDKs always send it, so experiment attribution doesn't depend on which batch arrives first |

**Response** `204 No Content`

| Status | When | Rows stored |
|---|---|---|
| `400` / `422` | Body is not valid JSON / not an array of impression objects | None |
| `403` | The SDK key is bound to another environment, or the user cannot write to it | None |
| `413` | More than 500 items, or a body over 256 KiB | None |
| `415` | `Content-Type` is not JSON | None |
| `429` | Per-address rate limit or [per-key ingest quota](#rate-limits) exceeded; `Retry-After` says when to retry | None |

Rows with an empty `flag_key` or one longer than 100 characters are skipped;
the rest of the batch is stored. Rows are kept for
`ANALYTICS_RETENTION_DAYS` (default 90) after they are received, longer while a
running or paused experiment uses them
([Self-Hosting → Analytics retention](./self-hosting.md#analytics-retention)).

---

### List Impressions

```http
GET /api/environments/{env_id}/impressions
```

**Query Parameters**

| Param | Default | Description |
|-------|---------|-------------|
| `flag_key` | — | Filter by exact flag key |
| `user_id` | — | Filter by exact user ID |
| `value` | — | Filter by evaluated value (e.g. `"true"`, `"false"`) |
| `since_id` | — | Return only rows with `id > since_id` — for live polling |
| `limit` | `50` | Max results (1–200) |
| `offset` | `0` | Pagination offset (ignored when `since_id` is set) |

`total` in the response always reflects the count matching the base filters (ignoring `since_id`), so it can be used for pagination display regardless of polling state.

**Response** `200 OK`

```json
{
  "items": [
    {
      "id": 142,
      "flag_key": "checkout_v2",
      "user_id": "user-123",
      "value": "true",
      "context": { "plan": "pro" },
      "evaluated_at": "2026-04-18T10:00:00Z"
    }
  ],
  "total": 142
}
```

---

### Impression Stats

```http
GET /api/environments/{env_id}/impressions/stats
```

Returns per-flag aggregate counts.

**Response** `200 OK`

```json
[
  {
    "flag_key": "checkout_v2",
    "total": 1420,
    "true_count": 750,
    "false_count": 670,
    "unique_users": 89,
    "last_seen": "2026-04-18T10:30:00Z"
  }
]
```

---

### Exposure

```http
GET /api/environments/{env_id}/impressions/exposure?flag_key=checkout_v2&days=14
```

Exposure breakdown for a single flag — per-variant impression and unique-user counts across the whole retained window, plus a daily timeline of evaluations per variant. Powers the "which users are being exposed to which variant?" dashboard.

**Query Parameters**

| Param | Default | Description |
|-------|---------|-------------|
| `flag_key` | — | Required. The flag to break down (max 100 chars). |
| `days` | `14` | Trailing days included in the daily timeline (clamped to 1–90). |

**Response** `200 OK`

```json
{
  "flag_key": "checkout_v2",
  "total_impressions": 1420,
  "total_users": 89,
  "variants": [
    { "value": "true", "impressions": 750, "unique_users": 60 },
    { "value": "false", "impressions": 670, "unique_users": 52 }
  ],
  "timeline": [
    { "day": "2026-07-01", "value": "true", "count": 42 },
    { "day": "2026-07-01", "value": "false", "count": 38 }
  ]
}
```

**Response** `422 Unprocessable Entity` — `flag_key` missing or too long.

---

## Experiments

Experiments pair a flag with a goal event to measure conversion per variant. They are environment-scoped. Each experiment names the `flag_key` whose variants are the treatment arms and the `goal_event_key` (see [Events](#events-a-b-goal-events)) that counts as a conversion. Writes require **editor** role or above.

### List Experiments

```http
GET /api/environments/{env_id}/experiments
```

**Response** `200 OK`

```json
[
  {
    "id": "550e8400-e29b-41d4-a716-446655440000",
    "environment_id": "660e8400-e29b-41d4-a716-446655440001",
    "key": "checkout-copy-test",
    "name": "Checkout copy test",
    "description": "Does the new CTA convert better?",
    "flag_key": "checkout_v2",
    "goal_event_key": "purchase_completed",
    "control_variant": "false",
    "status": "running",
    "created_at": "2026-07-04T00:00:00Z"
  }
]
```

---

### Get an Experiment

```http
GET /api/environments/{env_id}/experiments/{key}
```

**Response** `200 OK` — returns the experiment object.

**Response** `404 Not Found` — experiment does not exist.

---

### Create an Experiment

```http
POST /api/environments/{env_id}/experiments
Content-Type: application/json
```

Editor role or above.

**Request Body**

```json
{
  "name": "Checkout copy test",
  "key": "checkout-copy-test",
  "description": "Does the new CTA convert better?",
  "flag_key": "checkout_v2",
  "goal_event_key": "purchase_completed",
  "control_variant": "false"
}
```

- `name` — required, non-empty
- `key` — required, alphanumerics, underscores, hyphens; max 100 chars
- `flag_key` — required, the flag under test (same key constraints)
- `goal_event_key` — required, the conversion event key (same key constraints)
- `control_variant` — optional, the baseline variant to compare against
- `description` — optional

**Response** `200 OK` — returns the created experiment.

**Response** `409 Conflict` — an experiment with this key already exists in the environment.

**Response** `422 Unprocessable Entity` — invalid key, flag key, goal event key, or empty name.

---

### Partially Update an Experiment

```http
PATCH /api/environments/{env_id}/experiments/{key}
Content-Type: application/json
```

Editor role or above. Only the provided fields are updated.

```json
{ "status": "paused" }
```

- `status` — one of `running`, `paused`, `completed`
- `name`, `description`, `goal_event_key`, `control_variant` — also updatable (`goal_event_key` must satisfy the key constraints)

**Response** `200 OK` — returns the updated experiment.

**Response** `404 Not Found` — experiment does not exist.

**Response** `422 Unprocessable Entity` — invalid `status` or `goal_event_key`.

---

### Delete an Experiment

```http
DELETE /api/environments/{env_id}/experiments/{key}
```

Editor role or above.

**Response** `204 No Content`

**Response** `404 Not Found` — experiment does not exist.

---

### Experiment Results

```http
GET /api/environments/{env_id}/experiments/{key}/results
```

Computes per-variant conversion rates and a two-proportion significance test of each variant against the control. Each user enters the experiment at their **first** exposure to the flag and is bucketed into the variant they saw then; a user counts as converted only if they fired the goal event at or after that first-exposure timestamp. The control is the experiment's `control_variant` when present in the data, otherwise the highest-exposure variant.

**Response** `200 OK`

```json
{
  "experiment": {
    "id": "550e8400-e29b-41d4-a716-446655440000",
    "environment_id": "660e8400-e29b-41d4-a716-446655440001",
    "key": "checkout-copy-test",
    "name": "Checkout copy test",
    "description": "Does the new CTA convert better?",
    "flag_key": "checkout_v2",
    "goal_event_key": "purchase_completed",
    "control_variant": "false",
    "status": "running",
    "created_at": "2026-07-04T00:00:00Z"
  },
  "control_variant": "false",
  "total_exposed": 1200,
  "total_converted": 240,
  "variants": [
    {
      "variant": "false",
      "exposed": 600,
      "converted": 90,
      "conversion_rate": 0.15,
      "is_control": true,
      "uplift": null,
      "z_score": null,
      "p_value": null,
      "significant": false
    },
    {
      "variant": "true",
      "exposed": 600,
      "converted": 150,
      "conversion_rate": 0.25,
      "is_control": false,
      "uplift": 0.6667,
      "z_score": 4.33,
      "p_value": 0.0000149,
      "significant": true
    }
  ]
}
```

| Field (per variant) | Type | Description |
|---------------------|------|-------------|
| `variant` | `string` | The evaluated value that defines this arm. |
| `exposed` | `integer` | Distinct users bucketed into this variant (by first exposure). |
| `converted` | `integer` | Of those, how many fired the goal event at/after exposure. |
| `conversion_rate` | `number` | `converted / exposed`, in `[0, 1]`. |
| `is_control` | `boolean` | `true` for the baseline variant the others compare against. |
| `uplift` | `number \| null` | Relative uplift vs. control (e.g. `0.12` = +12%). `null` for the control or when control conversion is zero. |
| `z_score` | `number \| null` | Two-proportion z-score vs. control. `null` for the control or when the test is undefined. |
| `p_value` | `number \| null` | Two-sided p-value for the z-score. `null` when `z_score` is `null`. |
| `significant` | `boolean` | `true` when `p_value < 0.05` (95% gate). |

**Response** `404 Not Found` — experiment does not exist.

---

## Events (A/B Goal Events)

Goal (conversion) events reported by SDK clients via `track()`. They are the denominator-matched conversions used by [experiment results](#experiment-results). Ingest is fire-and-forget, mirroring [impression ingest](#ingest-impressions).

### Ingest Events

```http
POST /api/environments/{env_id}/events
Authorization: Bearer sk_live_your_key
Content-Type: application/json
```

Accepts an SDK key bound to `env_id`, or a user (session or `read_write` token) with write access to the environment — viewers and `read_only` tokens get `403`. CSRF header not required for Bearer-authenticated requests.

**Request Body** — array of up to 500 event objects

```json
[
  {
    "event_key": "purchase_completed",
    "user_id": "user-123",
    "value": 49.99,
    "context": { "plan": "pro" },
    "occurred_at": "2026-04-18T10:00:00Z"
  }
]
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `event_key` | `string` | Yes | Goal event identifier (max 100 chars; rows with an empty or over-long key are skipped) |
| `user_id` | `string \| null` | No | User identifier; `null` for anonymous |
| `value` | `number \| null` | No | Optional numeric payload (revenue, count, duration…) |
| `context` | `object \| null` | No | Arbitrary context attributes |
| `occurred_at` | ISO-8601 string | No | Defaults to server receive time; clamped to the server clock so a conversion never sorts ahead of its exposure |

**Response** `204 No Content`

**Response** `404 Not Found` — environment does not exist.

The other error responses (`400`, `403`, `413`, `415`, `422`, `429`) are the
same as for [impression ingest](#ingest-impressions), and none of them stores
any row. Events share the impressions' per-key quota and retention.

---

### List Event Keys

```http
GET /api/environments/{env_id}/events/keys
```

Returns the distinct goal-event keys seen in this environment, each with a usage count — used to populate the goal-event picker when creating an experiment.

**Response** `200 OK`

```json
[
  {
    "event_key": "purchase_completed",
    "total": 1240,
    "unique_users": 310,
    "last_seen": "2026-04-18T10:30:00Z"
  }
]
```

---

## SDK Keys

SDK keys are scoped to a project and bound to a specific environment. All key routes are nested under `/api/projects/{project_id}/keys`.

### List Keys

```http
GET /api/projects/{project_id}/keys
```

Returns all SDK keys for the project. The full key value is never returned after creation.

**Response** `200 OK`

```json
[
  {
    "id": 1,
    "name": "Default",
    "prefix": "sk_live_a1b2c3…",
    "environment_id": "550e8400-e29b-41d4-a716-446655440000",
    "environment_name": "Production",
    "created_at": "2026-04-10T00:00:00Z"
  }
]
```

---

### Create Key

```http
POST /api/projects/{project_id}/keys
Content-Type: application/json
```

```json
{
  "name": "iOS Production",
  "environment_id": "550e8400-e29b-41d4-a716-446655440000"
}
```

- `environment_id` must belong to the project

**Response** `200 OK` — returns the key including the full value (shown once only).

```json
{
  "id": 2,
  "name": "iOS Production",
  "key": "sk_live_a1b2c3d4e5f6...",
  "prefix": "sk_live_a1b2c3…",
  "environment_id": "550e8400-e29b-41d4-a716-446655440000",
  "environment_name": "Production",
  "created_at": "2026-04-18T12:00:00Z"
}
```

---

### Revoke Key

```http
DELETE /api/projects/{project_id}/keys/{id}
```

**Response** `204 No Content`. Requests with the key are refused (`401`) from then on, on
every instance. Streams already open in the key's environment close within
`SSE_RESYNC_SPREAD_MS` (default 5 s) on every instance: the revoked key's clients are refused
when they reconnect, and clients using other keys reconnect and re-bootstrap once.

**Response** `422 Unprocessable Entity` — cannot revoke the last key in the project.

---

## Service Accounts <Since v="0.3.0" />

Identities for automation, managed by workspace administrators. See [Service accounts](/guide/service-accounts).

```http
GET    /api/service-accounts
POST   /api/service-accounts                                   { "name": "deploy-pipeline", "description": "…" }
GET    /api/service-accounts/{id}
PATCH  /api/service-accounts/{id}                              { "name"?, "description"? }
POST   /api/service-accounts/{id}/disable
POST   /api/service-accounts/{id}/enable
DELETE /api/service-accounts/{id}
PUT    /api/service-accounts/{id}/projects/{project_id}        { "role": "editor" } or { "role_id": 12 }
DELETE /api/service-accounts/{id}/projects/{project_id}
POST   /api/service-accounts/{id}/tokens                       { "name": "ci", "scope": "read_write", "expires_in_days": 90 }
POST   /api/service-accounts/{id}/tokens/{token_id}/rotate     { "grace_minutes"?: 0, "expires_in_days"?: 90 }
DELETE /api/service-accounts/{id}/tokens/{token_id}
DELETE /api/service-accounts/{id}/tokens
```

- At most 500 service accounts; names are unique (case-insensitive; `409`, `name_taken`).
- `GET /api/service-accounts/{id}` returns the account, `grants` (per project: role, `permissions` it may use, `withheld` permissions it never gets), `token_list` (metadata only: `prefix`, `scope`, `expires_at`, `last_used_at`, `rotated_from`, `replaced_at`) and the `ceiling`.
- A service account never holds `change.approve`, `project.members.manage`, `sdk_key.manage`, `environment.manage` or `project.manage`, whatever its role, and is never a workspace administrator.
- Tokens: `cgs_` + 64 hexadecimal characters, returned once (`201 Created`, field `token`). `expires_in_days` is required, 1–365 (`expiry_required`, `invalid_expiry`); `scope` is `read_only`, `propose` or `read_write`; at most 10 live tokens (`409`, `token_limit`). Creating, rotating, giving a role and enabling need a dashboard session with a recent sign-in (`403`, `session_required` / `reauthentication_required`); revoking, disabling and deleting do not.
- Rotation creates a token with the same name and scope (the old token's lifetime unless `expires_in_days` is given) and ends the old one now (`grace_minutes: 0`, the default) or after up to 1440 minutes. A token rotates once (`409`, `token_not_rotatable`).
- Disabling revokes every token (`tokens_revoked`); enabling restores none. A disabled account gets no token (`409`, `service_account_disabled`).
- Every change is audited (`admin.service_account.*`).

A service-account token calls the API like a personal access token, as the service account. On routes for people it is refused (`403`): `POST /api/tokens`, `DELETE /api/tokens/{id}`, `/api/account/*`, change-request approve and reject. `GET /api/tokens` lists only the calling token.

---

## Personal Access Tokens

Personal access tokens are user-owned, not project-scoped — routes are flat
under `/api/tokens` and always operate on the caller's own tokens. Workspace
administrators can list and revoke a person's tokens
([Personal access tokens of a user](#personal-access-tokens-of-a-user)) or
disable the account, which stops all of its tokens and sessions at once. For
automation, prefer a [service account](#service-accounts).

### Token scopes

A token acts as its owning user — same workspace role, same project memberships — capped by its scope:

| Scope | Reads | Writes |
|---|---|---|
| `read_only` | everything the owner can read | none |
| `propose` | everything the owner can read | only: `PATCH` a flag → always a pending change request (`202`), in every environment; `DELETE` the owner's own pending change request; `POST /api/tokens` for a `propose` or `read_only` token (never `read_write`). Everything else (creating a flag, approve, reject, delete, promote, archive, segments, environments, keys, users, webhooks, revoking tokens, analytics ingest) is `403`. |
| `read_write` | everything the owner can read | everything the owner can do |

`propose` is meant for AI agents and other automation that should suggest changes but never apply,
approve or reject one — the server enforces it on every request, whatever client sends it. Project
roles still apply (a viewer's `propose` token cannot propose), and a change request can only be
approved by someone other than its requester. See [AI agents (MCP)](/ecosystem/mcp).

### List Tokens

```http
GET /api/tokens
```

Returns the caller's own tokens. The full token value is never returned after creation.

**Response** `200 OK`

```json
[
  {
    "id": 1,
    "name": "Terraform CI",
    "prefix": "pat_a1b2c3d4e5f6…",
    "scope": "read_only",
    "created_at": "2026-07-04T00:00:00Z",
    "last_used_at": "2026-07-04T09:02:09Z",
    "expires_at": "2026-08-03T00:00:00Z"
  }
]
```

---

### Create Token

```http
POST /api/tokens
Content-Type: application/json
```

```json
{
  "name": "Terraform CI",
  "scope": "read_only",
  "expires_in_days": 90
}
```

- `scope` is `"read_only"`, `"propose"` (since 0.2.0) or `"read_write"` — see [Token scopes](#token-scopes). A request authenticated by a token may only create tokens **at most as capable** as itself (`read_only` < `propose` < `read_write`): a leaked read-only or propose credential cannot mint itself a more privileged replacement.
- `expires_in_days` is optional (1–365); omit for a token that never expires. While single sign-on is required, the range is 1 to the policy maximum (90 days by default) and omitting it gives the maximum ([details](/sso/enforcement#personal-access-tokens)).

**Response** `200 OK` — returns the token including the full value (shown once only).

```json
{
  "id": 2,
  "name": "Terraform CI",
  "token": "pat_a1b2c3d4e5f6...",
  "prefix": "pat_a1b2c3d4e5f6…",
  "scope": "read_only",
  "created_at": "2026-07-04T00:00:00Z",
  "expires_at": "2026-10-02T00:00:00Z"
}
```

**Response** `403 Forbidden` — a token-authenticated caller tried to create a token more capable than itself (or one that outlives it).

**Response** `422 Unprocessable Entity` — unknown `scope`, empty or over-long `name`, or `expires_in_days` outside 1–365.

---

### Revoke Token

```http
DELETE /api/tokens/{id}
```

**Response** `204 No Content`

**Response** `404 Not Found` — no such token owned by the caller.

---

## Users

Users are workspace-level. Role here is the workspace role (`admin`, or `editor` / `viewer` = member, which grants nothing by itself); per-project access is managed via Project Members. See [Roles and permissions](/guide/roles-and-permissions).

### List Users

```http
GET /api/users[?q=juan&limit=50&offset=0]
```

Workspace admin. Without `limit`, every account is listed. <Since v="0.3.0" /> With `limit` (1–500) the answer is one page, oldest account first, and the `X-Total-Count` header gives the number of accounts matching `q` (part of the name or email, case-insensitive; at most 200 characters). `offset` is at most 1,000,000. Invalid values: `400`, `invalid_page`.

**Response** `200 OK`

```json
[
  {
    "id": 1,
    "name": "Juan Dela Cruz",
    "email": "juan.delacruz@example.com",
    "role": "admin",
    "created_at": "2026-04-10T00:00:00Z"
  }
]
```

---

### Create User

```http
POST /api/users
Content-Type: application/json
```

```json
{
  "name": "Bob Jones",
  "email": "bob@example.com",
  "role": "viewer",
  "password": "their-initial-password"
}
```

- `role` must be `"admin"`, `"editor"`, or `"viewer"`
- `password` must be at least 8 characters
- `email` must be unique

**Response** `200 OK` — returns the created user (password hash is never returned).

**Response** `202 Accepted` <Since v="0.3.0" /> — for `"role": "admin"`: the account is created as a member (`"role": "viewer"`) and `admin_grant_request` holds the request another administrator approves (see [Administrator grants](#administrator-grants)). With no other administrator it answers `409` (`approver_required`) and creates nothing, unless the operator allows the [single-administrator bootstrap](#administrator-grants).

**Response** `409 Conflict` — email already in use.

```json
{ "error": "Email address is already in use." }
```

**Response** `422 Unprocessable Entity` — invalid input or password too short.

---

### Change Workspace Role <Since v="0.3.0" />

```http
PATCH /api/users/{id}
Content-Type: application/json
```

```json
{ "role": "admin" }
```

`admin`, or `editor` / `viewer` (both are workspace members). Workspace admin, from a dashboard session with a sign-in or re-authentication in the last 15 minutes; tokens are refused. Refused (`422`) for your own account (`self_change`) and for the last active administrator (`last_admin`). While single sign-on is required, refused (`409`, `last_emergency_admin`) for the last usable emergency administrator. A demotion removes emergency access. Audited (`admin.user.role.update`).

**Response** `200 OK` — `{ "id": 7, "role": "editor" }`

**Response** `202 Accepted` — a promotion to `admin` is a request another administrator approves: `{ "id": 7, "role": "viewer", "admin_grant_request": { "id": 12, "kind": "promote", "status": "pending" } }`. See [Administrator grants](#administrator-grants).

### Administrator grants <Since v="0.3.0" />

```http
GET  /api/admin-grant-requests
POST /api/admin-grant-requests/{id}/approve
POST /api/admin-grant-requests/{id}/reject
```

Making an account a workspace administrator (`POST /api/users` with `admin`, `PATCH /api/users/{id}` to `admin`), giving emergency access (`PUT /api/users/{id}/emergency-access` with `enabled: true`) and reactivating a disabled administrator (`POST /api/users/{id}/enable`) need two administrators, and so does shortening the audit log's retention (`kind` `audit_retention`, no `user_id`, the period in `retention_days`; see [Retention settings](#retention-settings)). These routes answer `202 Accepted` with `admin_grant_request` (`kind`: `promote`, `emergency_access` or `reactivate`); nothing changes until another administrator approves. A request for the same account and change that is still pending is reused. Requests expire after 7 days.

`approve` (`204 No Content`) applies the change. It needs a dashboard session with a recent sign-in (tokens: `403`, `session_required`). The approver must not be the requester or the account itself, and must have been an administrator, without interruption, since at least a day before the request (`403`, `independent_approver_required`); this is read from the account (`privileged_since`), not the audit log. The conditions are checked again (`409`, `grant_not_applicable`). `reject` records a rejection, or a cancellation for the requester's own request (`409`, `already_decided` or `expired` once decided). Audited: `admin.admin_grant.request`, `.approve`, `.reject`, plus the change itself (`admin.user.role.update`, `admin.user.emergency_access`, `admin.user.enable`).

With no other enabled administrator who could approve, the request is refused (`409`, `approver_required`). The operator can start the server with `CHECKGATE_ADMIN_BOOTSTRAP=allow`: while exactly one administrator is enabled, that administrator may then make the change directly from a dashboard session with a recent sign-in (`200`, `"bootstrap": true`, audited as `admin.admin_grant.bootstrap`). This works **once**: the bootstrap is consumed by its first use, by an approved administrator grant, or when two administrators are enabled, and afterwards the request is refused (`409`, `bootstrap_consumed`) even if the workspace is back to one administrator. The operator re-arms it deliberately with `CHECKGATE_ADMIN_BOOTSTRAP_REARM` (see [Recovering administrator access](/sso/enforcement#recovering-administrator-access)). Remove the variables once a second administrator exists. An approval is refused (`409`, `requester_not_admin`) when whoever asked is no longer an enabled administrator; refused approvals and other refused account changes are audited with outcome `denied`. The database refuses any administrator grant that was not approved this way, whichever code path attempts it. This protects against the application, not against someone with direct database access (who could set the approval marker, `checkgate.admin_grant`, in their own session): keep database credentials to the operators (see [What server operators can do](/self-hosting#what-server-operators-can-do)). Tenure starts when the database first sees the account privileged; for administrators from before the upgrade, see [Upgrading to 0.3.0](/operations/upgrading-to-0-3-0#roles-and-administrators).

### Personal access tokens of a user <Since v="0.3.0" />

```http
GET    /api/users/{id}/tokens
DELETE /api/users/{id}/tokens/{token_id}
DELETE /api/users/{id}/tokens
```

Workspace administrators list a person's tokens (never their values; same fields as `GET /api/tokens`) and revoke them permanently: one token with every token it created (`descendants_revoked` in the audit event `admin.user.token.revoke`), or all. Revoked tokens never come back: not by reactivating the account, changing sign-in settings, or a rollback. `204 No Content`; `404` for a token the person does not own.

### Disable, enable and end sessions <Since v="0.3.0" />

```http
POST   /api/users/{id}/disable
POST   /api/users/{id}/enable
GET    /api/users/{id}/sessions
DELETE /api/users/{id}/sessions
DELETE /api/users/{id}/sessions/{session_id}
```

Workspace admin. `disable` stops the account on every server: it can no longer sign in, its sessions end (and stay ended), its personal access tokens stop working until it is enabled again, and its open streams close. It is refused for your own account and for the last enabled administrator. `enable` reactivates it; reactivating an administrator needs a second administrator ([Administrator grants](#administrator-grants)). `GET …/sessions` lists live sessions (an administrator's read-only token may list them); `DELETE …/sessions` ends all of them (`{ "sessions_ended": n }`), `DELETE …/sessions/{session_id}` one (`204 No Content`). Every change is audited.

---

### Delete User

```http
DELETE /api/users/{id}
```

**Response** `204 No Content`

**Response** `422 Unprocessable Entity` — cannot delete yourself or the last admin.

---

## Account <Since v="0.3.0" />

The caller's own sessions, password and linked sign-in methods (**My account**
in the dashboard). Every route needs a dashboard session: tokens, including
service-account tokens, are refused (`403`), so a leaked token cannot sign its
owner out or change the password.

```http
GET    /api/account/sessions                 live sessions; "current" marks this one
DELETE /api/account/sessions/{id}            end one (the current one signs you out)
POST   /api/account/sessions/revoke-all      sign out everywhere, this browser too
POST   /api/account/password                 { "current_password", "new_password" }
GET    /api/account/identities               linked single sign-on identities
POST   /api/account/identities/link          { "provider", "password"? } → { "authorize_url" }
DELETE /api/account/identities/{id}          unlink; ends the sessions it started
POST   /api/account/reauthenticate           { "password" }
POST   /api/account/reauthenticate/sso       { "provider" } → { "authorize_url" }
```

- Changing the password ends every other session and gives this browser a new
  session; personal access tokens keep working. While single sign-on is
  required, only emergency administrators can change their password.
- Linking needs a password sign-in or re-authentication in the last five
  minutes, or the account password in `password`. The provider is asked to
  authenticate you again.
- `reauthenticate` confirms a sensitive change (see
  [Authentication](#authentication)) with your password or at your provider.

---

## Scheduled Changes

A scheduled change stores a flag `PATCH` to be applied automatically at a future time. Each is bound to a specific flag and environment; once applied, its `executed_at` is set and it can no longer be deleted. Writes require **editor** role or above.

### List Scheduled Changes

```http
GET /api/environments/{env_id}/scheduled-changes
```

Lists all scheduled changes in the environment, ordered by `scheduled_at`. Each response includes `attempts` and `last_error`. Failed changes remain pending and are retried after at least 60 seconds; a successful retry clears `last_error`. If approval is enabled after scheduling, the worker retains the change without applying it until the policy permits execution.

**Response** `200 OK`

```json
[
  {
    "id": "550e8400-e29b-41d4-a716-446655440000",
    "environment_id": "660e8400-e29b-41d4-a716-446655440001",
    "flag_key": "checkout_v2",
    "scheduled_at": "2026-07-20T09:00:00Z",
    "patch": { "is_enabled": true },
    "executed_at": null,
    "attempts": 0,
    "last_error": null,
    "created_at": "2026-07-04T00:00:00Z"
  }
]
```

---

### List Scheduled Changes for a Flag

```http
GET /api/environments/{env_id}/flags/{key}/scheduled-changes
```

Same shape as above, filtered to a single flag.

**Response** `200 OK` — array of scheduled changes for the flag.

---

### Create a Scheduled Change

```http
POST /api/environments/{env_id}/flags/{key}/scheduled-changes
Content-Type: application/json
```

Editor role or above. The target flag must already exist.

**Request Body**

```json
{
  "scheduled_at": "2026-07-20T09:00:00Z",
  "patch": { "is_enabled": true }
}
```

- `scheduled_at` — required, RFC-3339 / ISO-8601 timestamp; more than 30 seconds in the past is rejected
- `patch` — required, a JSON object validated against the current flag before scheduling

Returns `422 Unprocessable Entity` for an invalid patch or timestamp, and `409 Conflict` if the environment requires approval.

**Response** `200 OK` — returns the created scheduled change.

**Response** `404 Not Found` — the flag does not exist.

---

### Delete a Scheduled Change

```http
DELETE /api/environments/{env_id}/scheduled-changes/{id}
```

Editor role or above. Only changes that have not yet executed can be deleted.

**Response** `204 No Content`

**Response** `404 Not Found` — no such pending change, or it has already executed.

---

## Webhooks

Webhooks POST a JSON payload to an external URL when flags change in an environment. Delivery attempts are recorded in a per-webhook delivery log. All webhook routes require **admin** role. The `secret` is never returned after creation — responses expose only a `has_secret` boolean.

**Delivery.** Each event is a `POST` with `Content-Type: application/json` and
`User-Agent: Checkgate-Webhooks/1.0`:

```json
{
  "event": "flag.updated",
  "environment_id": "<uuid>",
  "flag_key": "new-checkout-flow",
  "flag": { "key": "new-checkout-flow", "is_enabled": true, "...": "..." },
  "actor_email": "admin@example.com",
  "metadata": null,
  "timestamp": "<unix seconds>"
}
```

Events include `flag.created`, `flag.updated`, `flag.deleted`, `flag.promoted`,
`flag.scheduled_change_applied`, and `change_request.opened` / `approved` / `rejected`.

- **Signature.** With a `secret`, the request carries
  `X-Checkgate-Signature: sha256=<hex>`: HMAC-SHA256 of the raw request body, keyed with the
  secret. Verify it against the exact bytes received, with a constant-time comparison.
- **Retries.** Up to 3 attempts, 1 s and then 5 s apart, only when the request fails to complete
  (connection or timeout errors). Any HTTP response, including a non-2xx one, is recorded and not
  retried.
- **Redirects are not followed** (a 3xx is recorded as the result), and at most 1 KiB of each
  response body is stored in the delivery log.

### List Webhooks

```http
GET /api/environments/{env_id}/webhooks
```

**Response** `200 OK`

```json
[
  {
    "id": "550e8400-e29b-41d4-a716-446655440000",
    "environment_id": "660e8400-e29b-41d4-a716-446655440001",
    "name": "Slack notifier",
    "url": "https://hooks.example.com/flag-changes",
    "has_secret": true,
    "enabled": true,
    "created_at": "2026-07-04T00:00:00Z"
  }
]
```

---

### Create a Webhook

```http
POST /api/environments/{env_id}/webhooks
Content-Type: application/json
```

Admin only.

**Request Body**

```json
{
  "name": "Slack notifier",
  "url": "https://hooks.example.com/flag-changes",
  "secret": "whsec_your_signing_secret",
  "enabled": true
}
```

- `name` — required
- `url` — required, non-empty. It may not name a link-local address (`169.254.0.0/16`, where
  cloud metadata services answer, `fe80::/10`), `fd00:ec2::254` or the unspecified address
  (`0.0.0.0/8`, `::`); a hostname that resolves only to such addresses fails at delivery.
  Loopback and private addresses are allowed for internal receivers unless the server runs
  with `WEBHOOK_ALLOW_PRIVATE_TARGETS=false` (since 0.2.1), which refuses them too (see
  [self-hosting](./self-hosting.md#webhook-and-integration-destinations)); restrict the
  server's egress at the network layer as well.
- `secret` — optional; used to sign delivery payloads. Never returned afterwards.
- `enabled` — optional, defaults to `true`

**Response** `200 OK` — returns the created webhook (with `has_secret`, not the secret).

**Response** `422 Unprocessable Entity` — empty `url`, or a refused address (above). The same
check applies to `url` in an update.

---

### Update a Webhook

```http
PATCH /api/environments/{env_id}/webhooks/{id}
Content-Type: application/json
```

Admin only. Only the provided fields are updated.

```json
{ "enabled": false }
```

**Response** `200 OK` — returns the updated webhook.

**Response** `404 Not Found` — webhook does not exist in this environment.

---

### Delete a Webhook

```http
DELETE /api/environments/{env_id}/webhooks/{id}
```

Admin only.

**Response** `204 No Content`

**Response** `404 Not Found` — webhook does not exist in this environment.

---

### List Webhook Deliveries

```http
GET /api/environments/{env_id}/webhooks/{id}/deliveries
```

Returns the 100 most recent delivery attempts for the webhook, newest first.

**Response** `200 OK`

```json
[
  {
    "id": 42,
    "webhook_id": "550e8400-e29b-41d4-a716-446655440000",
    "event": "flag.updated",
    "status_code": 200,
    "response_body": "ok",
    "error": null,
    "delivered_at": "2026-07-04T10:00:00Z"
  }
]
```

- `status_code` / `response_body` are `null` when the request never completed; `error` then holds the failure reason.

**Response** `404 Not Found` — webhook does not exist in this environment.

---

## Integrations (Slack / Microsoft Teams)

Chat integrations post a formatted message to a Slack or Microsoft Teams incoming webhook when
something changes in an environment. Setup and troubleshooting:
[Slack & Teams Alerts](/ecosystem/chat-alerts). Reading integrations needs access to the
environment; creating, changing, deleting and testing them requires **admin** role (the URL is a
credential that can post to the channel).

The incoming-webhook URL is never returned after creation: responses carry
`webhook_url_preview`, the last six characters.

**Integration object**

```json
{
  "id": "8f6c1c2e-1b7a-4d4e-9a55-0c4e2b6f1d3a",
  "environment_id": "<uuid>",
  "kind": "slack",
  "name": "#releases",
  "webhook_url_preview": "…Xy12Ab",
  "events": ["flag.updated", "change_request.opened"],
  "enabled": true,
  "created_at": "2026-11-19 08:00:00+00"
}
```

- `kind` — `slack` or `teams`.
- `events` — the events to post. **Empty means all.** Supported: `flag.created`, `flag.updated`,
  `flag.deleted`, `flag.promoted`, `change_request.opened`, `change_request.approved`,
  `change_request.rejected`.
- The URL must use `https://`; plain `http://` is accepted only for `localhost`, `127.0.0.1`
  and `::1` (a local relay).

### List Integrations

```http
GET /api/environments/{env_id}/integrations
```

**Response** `200 OK` — an array of integration objects.

### Create an Integration

```http
POST /api/environments/{env_id}/integrations
Content-Type: application/json
```

```json
{
  "kind": "slack",
  "name": "#releases",
  "webhook_url": "https://hooks.slack.com/services/T000/B000/XXXX",
  "events": ["flag.updated"],
  "enabled": true
}
```

`events` (default `[]`, all events) and `enabled` (default `true`) are optional.

**Response** `200 OK` — the created integration.

**Response** `422 Unprocessable Entity` — unknown `kind`, an empty or non-HTTPS URL (plain
`http://` is accepted only for `localhost`, `127.0.0.1` and `::1`, and not at all when
`WEBHOOK_ALLOW_PRIVATE_TARGETS=false`), a refused address (the same
rule as for [webhook URLs](#create-a-webhook)), or an unsupported event name.

### Update an Integration

```http
PATCH /api/environments/{env_id}/integrations/{id}
Content-Type: application/json
```

Any of `name`, `webhook_url`, `events`, `enabled`; omitted fields are unchanged.

**Response** `200 OK` — the updated integration. **`404`** if it does not exist in this
environment; **`422`** for an invalid URL or event name.

### Delete an Integration

```http
DELETE /api/environments/{env_id}/integrations/{id}
```

**Response** `204 No Content`. **`404`** if it does not exist in this environment. Deleting the
row stops Checkgate from posting; to invalidate the URL itself, remove the webhook in Slack or
Teams.

### Send a Test Message

```http
POST /api/environments/{env_id}/integrations/{id}/test
```

Sends a sample message (a `flag.updated` for flag `checkgate_test_flag`, rendered for the
integration's provider) to **this integration only**, and waits for the receiver's answer. It is
sent even when the integration is disabled or does not subscribe to `flag.updated`, so the wiring
can be checked before it is turned on; no other integration receives it. One attempt, no retries,
at most 10 seconds. The attempt is recorded in the integration's delivery log with event `test`.
Admin role required.

**Response** `200 OK`, whether or not the message was delivered:

```json
{ "delivered": false, "status_code": 404, "error": null }
```

| Field | Meaning |
| --- | --- |
| `delivered` | The receiver answered with a 2xx status |
| `status_code` | The receiver's HTTP status; `null` when it was never reached |
| `error` | Why nothing was delivered when the receiver was not reached (for example `timed out after 10 s`, `could not connect: Connection refused (os error 111)`); never contains the URL. `null` otherwise |

**`404`** if `{id}` is not an integration of this environment.

Before v0.1.31 the endpoint answered `202 Accepted` without a body and queued the sample as an
environment event, which reached every enabled integration subscribed to `flag.updated` and not
a disabled or filtered `{id}`.

### List Integration Deliveries

```http
GET /api/environments/{env_id}/integrations/{id}/deliveries
```

**Response** `200 OK` — the 50 most recent delivery attempts, newest first:

```json
[
  {
    "id": 31,
    "integration_id": "8f6c1c2e-1b7a-4d4e-9a55-0c4e2b6f1d3a",
    "event": "flag.updated",
    "status_code": 200,
    "response_body": "ok",
    "error": null,
    "delivered_at": "2026-11-19 08:00:01+00"
  }
]
```

`status_code` is `null` and `error` is set when the request could not be completed. At most
1 KiB of each response body is stored. Delivery retries and redirects behave as for
[webhooks](#webhooks).

---

## Audit Log

Two APIs: the **workspace audit log** <Since v="0.3.0" /> (every security and governance action, with search, export and retention; see the [Audit log guide](/guide/audit-log)), and each environment's **flag history** (unchanged since 0.2).

### Who may read

| Request | Allowed |
|---|---|
| Without `project_id` | Workspace administrators (session or token): every event |
| With `project_id` | Workspace administrators, and anyone holding `audit.read` in that project (role, group, or a service account's role). The `client` object and `actor.credential_id` of other people's events are `null` |

An event outside the caller's access is `404`. `403` codes: `project_required` (a non-administrator without `project_id`), `forbidden`. Search, details and export share these rules.

### Search events

```http
GET /api/audit/events?project_id=…&category=credentials&outcome=denied&from=2026-12-01T00:00:00Z&limit=50
```

| Param | Description |
|---|---|
| `project_id` | One project (see above). Omit for the whole workspace |
| `environment_id` | One environment |
| `category` | `authentication`, `administrators`, `identity`, `access`, `credentials`, `projects`, `flags`, `integrations`, `audit` |
| `action` | One action, e.g. `flag.update` (the catalog: `GET /api/audit/settings`) |
| `outcome` | `success`, `failure`, `denied` |
| `actor_type` | `user`, `service`, `sdk_key`, `system`, `anonymous` |
| `actor_id` | An account or service-account id |
| `target_type`, `target_id` | What was affected |
| `q` | Free text (≤ 100 characters): part of the action, the target id or the actor's recorded name. Not indexed: combine with a date range |
| `from`, `to` | RFC 3339; `from` inclusive, `to` exclusive |
| `limit` | 1–200, default 50 |
| `cursor` | `next_cursor` of the previous page |

Newest first, ordered by time then id. `422` with a `code` (`invalid_filter`, `invalid_date`, `invalid_cursor`) for a bad value; `503 query_timeout` if the query takes longer than 5 s; `429 audit_busy` when eight searches already run on the server.

**Response** `200 OK`

```json
{
  "events": [
    {
      "id": 4182,
      "occurred_at": "2026-12-13T10:04:11.204Z",
      "category": "flags",
      "action": "flag.update",
      "outcome": "success",
      "actor": {
        "type": "service", "id": 17, "display": "svc-17@service.checkgate.invalid",
        "current": "deployer", "deleted": false,
        "auth_method": "service_token", "credential_id": 9
      },
      "client": { "ip": "10.0.4.2", "user_agent": "terraform-provider-checkgate/0.3.0" },
      "target": { "type": "flag", "id": "checkout" },
      "project": { "id": "550e8400-…", "name": "Web" },
      "environment": { "id": "660e8400-…", "name": "Production" },
      "has_details": true
    }
  ],
  "next_cursor": "MTc2NTYyMDI1MTIwNDAwMDo0MTgy",
  "scope": "workspace"
}
```

`actor.display` is the name or address recorded at the time; `actor.current` the account's now (`null` when it has none or is gone, then `actor.deleted` is `true`). Lists omit `details`.

### Get an event

```http
GET /api/audit/events/{id}?project_id=…
```

The event as above, plus `details` (before/after values where they apply; never a secret).

### Export

```http
GET /api/audit/export?format=ndjson&from=2026-12-01T00:00:00Z&to=2026-12-08T00:00:00Z&category=credentials
```

The search filters (except `cursor` and `limit`), plus `format`: `csv` (default) or `ndjson` (JSON Lines). `from` is required. `to` is at most one minute before now on the database's clock, and never after the start of a Checkgate transaction (same database role and `application_name`) that is still open, by at most 15 minutes (default: that), so every event of the window has committed; a Checkgate transaction open longer than 15 minutes may have events missed by the next window (logged as a warning); the response header `X-Checkgate-Export-To` gives the end used, the `from` of the next incremental export (`422 invalid_date` when that is not after `from`). Chained this way, exports skip and repeat no event, provided every server connects to the database with the same role and does not override `application_name` (otherwise overlap them and de-duplicate by `id`). At most 31 days (`422 range_too_long`) and 1,000,000 events (`422 export_too_large`). Oldest first, streamed. At most two exports at a time per server and one per caller (`429 export_busy`). The caller's access is checked again while the export streams (at least every `SSE_SESSION_RECHECK_SECS`, and at once when a change is announced on any server; at most the two batches already queued still arrive); when it has ended, or after 15 minutes, or when the client reads nothing for a minute, the body ends abnormally (an incomplete chunked transfer): a download that did not complete is incomplete. Neither format has a trailer or end marker, so only a completed transfer proves an export is complete. Behaviour and limits: [Audit log export](/guide/audit-log#export). CSV cells that a spreadsheet would evaluate as a formula (starting with `=`, `+`, `-`, `@`, a tab, a carriage return or a line feed, also after leading whitespace, or with a fullwidth `＝ ＋ － ＠`) are prefixed with `'`. Each export is recorded as `audit.export`; one cut short records another (`denied` when access ended, `failure` otherwise, `details.reason` and `rows_sent`). A refused export (`403`) is recorded as `audit.export`, a refused search or event read as `audit.search`, outcome `denied`.

### Retention settings

```http
GET /api/audit/settings
PUT /api/audit/settings   { "retention_days": 90 }    // or null: keep forever
```

`GET` (any signed-in principal) returns `retention_days`, `source` (`operator`, `workspace` or `default`), `editable`, `min_days` (30), `max_days`, `last_purge_at`, `workspace_access`, the export limits and `categories` (each with its `actions`). `PUT` needs a workspace administrator's dashboard session with a recent sign-in (`403 session_required` with a token); `409 operator_managed` when `CHECKGATE_AUDIT_RETENTION_DAYS` is set on this server or on any other running one; `422 invalid_retention` outside 30–3650. A longer period, or `null` (forever), applies at once (`200`), audited as `audit.retention.update`.

A **shorter** period needs a second administrator: `PUT` answers `202 Accepted` with the unchanged settings plus `retention_request` (`{ "id", "kind": "audit_retention", "status": "pending", "retention_days" }`), audited as `admin.admin_grant.request`. Another administrator approves it through [Administrator grants](#administrator-grants) (same rules: not the requester, tenured, recent sign-in); the approval writes the period (audited as `admin.admin_grant.approve` and `audit.retention.update` with `request_id`), and is refused (`409 operator_managed`) while the operator pins the period on any running server. At most one is pending: asking for another period, or any direct change of the period, cancels it. With no other enabled administrator the request is refused (`409 approver_required`): a single administrator asks the operator to set `CHECKGATE_AUDIT_RETENTION_DAYS` (the bootstrap variable does not apply). `GET` gives administrators the pending request as `pending_reduction` and `reduction_needs_approval: true`.

### Flag history

A record of flag changes per environment that the API only adds to (not tamper-proof; see [Audit log limits](/guide/audit-log#limits-of-an-ordinary-database-table)). Each entry captures the actor, action, and before/after flag state. Since 0.3.0 each entry is written in the same transaction as the change, together with its workspace audit event (`details.flag_audit_id` links them).

### List flag history

```http
GET /api/environments/{env_id}/audit?flag_key=checkout_v2&limit=50&offset=0
```

**Query Parameters**

| Param | Default | Description |
|-------|---------|-------------|
| `flag_key` | — | Filter to a single flag |
| `limit` | `50` | Max results |
| `offset` | `0` | Pagination offset |

Entries are returned newest first.

**Response** `200 OK`

```json
[
  {
    "id": 128,
    "environment_id": "660e8400-e29b-41d4-a716-446655440001",
    "flag_key": "checkout_v2",
    "actor_email": "juan.delacruz@example.com",
    "action": "update",
    "before_data": { "is_enabled": false },
    "after_data": { "is_enabled": true },
    "metadata": null,
    "created_at": "2026-07-04T10:00:00Z"
  }
]
```

---

## SSE Stream

### Connect

```http
GET /stream
Authorization: Bearer sk_live_your_key
Accept: text/event-stream
```

Or for browser `EventSource`:

```
GET /stream?sdk_key=sk_live_your_key
```

Opens a persistent SSE connection scoped to the environment associated with the SDK key. The server sends:

1. A `connected` event immediately
2. One `update` event per existing flag in the key's environment (bootstrap)
3. A `ready` event once the bootstrap replay is complete
4. `update` events as flags change in that environment in real time
5. A `heartbeat` event whenever the stream has been quiet for `SSE_HEARTBEAT_INTERVAL_SECS` (default 15)

### Event: `connected`

```
event: connected
data: {"environment_id":"<uuid>","heartbeat_ms":15000}
```

Sent once when the connection is established. `heartbeat_ms` (0.1.31+) is the longest the
stream stays silent while healthy; a client should treat a stream that sends nothing for
several intervals as dead (the SDKs use 3) and reconnect. `environment_id` is `null` for session-cookie
(dashboard) connections, which aren't scoped to a single environment. SDK clients should start
staging the bootstrap replay that follows (keeping their current flags live until `ready`), and
use `environment_id` to route impression reporting (`POST /api/environments/{env_id}/impressions`).

### Event: `update`

```
event: update
data: {"type":"UPSERT","env_id":"<uuid>","flag":{"key":"my-flag","is_enabled":true,...},"revision":41}
```

```
event: update
data: {"type":"DELETE","env_id":"<uuid>","key":"my-flag","revision":42}
```

Every event carries the flag's `revision`. Each write to a flag gets a higher one, and a
`DELETE` carries the deleted row's last revision. Change events can arrive out of order —
post-commit work such as audit logging runs concurrently — so clients should ignore an `UPSERT`
older than the revision they hold for that flag (or not newer than the `DELETE` that removed it),
and a `DELETE` older than the revision they hold. Servers before 0.1.25 send no `revision`.

A segment change counts as a write to every flag that uses the segment: those flags get a new
revision and are republished with the new rules. The bootstrap replay also includes a `DELETE`
for each flag deleted in the last day, carrying its last revision, so a client that connects
after a delete can still reject a delayed event from before it.

### Event: `ready`

```
event: ready
data: "3"
```

Sent once the full bootstrap replay (the `update` events above) is complete — `data` is the
number of flags sent. SDK clients should resolve their `connect()` promise on this event rather
than guessing when bootstrap has finished. Sent on every (re)connection, not just the first.

### Event: `heartbeat`

```
event: heartbeat
data: {}
```

Sent when the stream has carried nothing else for `heartbeat_ms`; any other event resets the
timer, so a busy stream sends none. It keeps proxies from closing an idle stream and lets
clients detect a dead one. It is a named event, not an SSE comment, because `EventSource`
never surfaces comments; it has data because `EventSource` drops events without data.
Servers before 0.1.31 sent the comment `: keep-alive-text` every 15 s instead.

### Errors

`401` (unknown or revoked key) and `403` (key not allowed here) mean the key itself is
rejected: retrying does not help, and the SDKs stop. A session or personal access token
whose user can read no environment also gets `403` (since 0.2.1). `503` (instance draining, at
`SSE_MAX_CONNECTIONS`, or bootstrap queue full) carries `Retry-After`; retry with backoff.

### Reconnection

If the SSE connection drops, clients should reconnect with exponential backoff. On reconnect:

1. Server sends `connected` → SDK starts staging a fresh copy, still evaluating the old one
2. Server replays all current flags for the environment → SDK collects them in the staged copy
3. Server sends `ready` → SDK swaps the staged copy in as a whole, and resolves `connect()` if it
   hadn't already

This brings the SDK back to the server's state after updates missed while disconnected, and a
replay cut short by another disconnect never replaces a complete flag set with a partial one.
With a 0.1.31 server and SDK, a replay is also merged per flag with anything newer learned
meanwhile; ordering is per flag, not across flags
([configuration consistency](/operations/configuration-consistency)).

The server also closes streams itself to force this resync when it may have missed updates:
after its Redis subscription is re-established, once Redis is reachable again after a failed
publish, or when its periodic reconciliation with PostgreSQL finds a committed change that never
reached it (then only the affected environment's streams). These closes are spread over a few
seconds (`SSE_RESYNC_SPREAD_MS`) so clients do not reconnect in lockstep. A stream more than 256
events behind is closed the same way. The server also closes every stream when it shuts down.

### Refusals

`GET /stream` answers `503 Service Unavailable` with a `Retry-After` header (seconds, jittered)
when the instance is at `SSE_MAX_CONNECTIONS`, when no bootstrap slot frees up in time, or while
it drains for shutdown:

```json
{ "error": "Too many open streams on this instance.", "retry_after_seconds": 6 }
```

Treat it like any failed connection attempt: back off and retry (the official SDKs do, and fall
back to `/flags/snapshot` after repeated failures).

---

## Flags Snapshot (Poll Fallback)

```http
GET /flags/snapshot
Authorization: Bearer sk_live_your_key
```

Returns the full, segment-expanded flag set for the environment associated with the SDK key, as
a plain JSON array — the same shape each flag has in an SSE `update` event, but without the
`type`/`env_id` envelope:

```json
[
  { "key": "my-flag", "is_enabled": true, "rollout_percentage": null, "rules": [], "flag_type": "boolean", ... }
]
```

The response header `X-Checkgate-Environment-Id` identifies the environment for impression and conversion reporting. The response body remains a plain array, and the header is exposed through CORS.

### Revisioned snapshot (`?v=2`, since 0.1.31)

```http
GET /flags/snapshot?v=2
Authorization: Bearer sk_live_your_key
```

Returns the same flags with the revision of each and the environment's recent deletions:

```json
{
  "v": 2,
  "flags": [ { "key": "my-flag", "is_enabled": true, "rules": [], ... } ],
  "revisions": { "my-flag": 4182 },
  "tombstones": { "old-banner": 4011 }
}
```

- `revisions` — each flag's committed revision: the same number its SSE `update` events carry.
- `tombstones` — flags deleted within the tombstone retention (at least 24 hours) and not
  re-created, at the revision of the version deleted (what the `DELETE` event carried).
- `v` — the format answered. An unknown higher `v` gets the newest format the server knows; an
  older or unparsable one gets the plain array. Servers before 0.1.31 ignore the parameter.

Everything comes from one consistent read. Official SDKs from 0.1.31 request this format so they
can merge a poll with a stream replay per flag and never go back to an older version
([configuration consistency](/operations/configuration-consistency) describes the guarantee and its limits).
Revisions are ordered per flag only; do not compare the revisions of different flags.

Intended as a fallback for SDK clients when the SSE connection at `/stream` cannot be
established at all — e.g. a corporate proxy or firewall blocking long-lived connections. Official
SDKs poll this endpoint automatically after a configurable number of consecutive failed SSE
reconnects (default: 3), and stop polling as soon as SSE reconnects successfully.

Unlike `GET /api/environments/{env_id}/flags` (user or SDK-key auth, segment references left
unexpanded — intended for the dashboard UI), this route is keyed by SDK key alone, exactly like
`/stream`, and returns segment-expanded flags ready to evaluate against directly.

Returns `400` if called with session-cookie auth rather than an SDK key (the dashboard isn't
scoped to a single environment the way an SDK key is), `401` for missing/invalid credentials,
and `503` with `Retry-After` when no read slot frees up in time (it shares
`SSE_BOOTSTRAP_CONCURRENCY` with stream bootstraps).

---

## Health Check

Public endpoints — no authentication, never rate limited.

```http
GET /health/live
```

Liveness. `200` `{"status":"alive"}` whenever the process serves requests; never fails because
PostgreSQL or Redis is down.

```http
GET /health/ready
```

Readiness — whether the instance should receive traffic.

```json
{ "status": "ready", "checks": { "database": "ok", "redis": "ok" } }
```

| `status` | HTTP | Meaning |
|---|---|---|
| `ready` | 200 | PostgreSQL and the Redis subscription are up |
| `degraded` | 200 | Redis subscription down; serving, with changes from other instances recovered by reconciliation (`503` instead with `READY_REQUIRES_REDIS=true`) |
| `unavailable` | 503 | PostgreSQL did not answer within 2 s |
| `draining` | 503 | Shutting down |

```http
GET /health
```

Legacy check, unchanged: `200`, body `OK`, while the process serves requests.

Metrics are not served on this port; see `METRICS_ADDR` in
[Observability](./operations/observability.md).

---

## SDK Connections

```http
GET /api/health/connections
```

Lists the SSE connections currently open **on the server instance that answers
the request** — connections are tracked in that process's memory, so behind a
load balancer each instance reports only its own clients. Requires a session or
a personal access token (either scope); SDK keys get `403`.

Visibility follows project membership:

- **Workspace admins** see every connection, with the full client address.
- **Everyone else** sees only connections of environments in projects they are
  a member of, with `client_ip` reduced to its network (`/24` for IPv4, `/48`
  for IPv6). Connections with no environment (dashboard sessions, the legacy
  `SDK_KEY`) are visible to workspace admins only.

**Response** `200 OK`

```json
[
  {
    "connection_id": "9f2c4e1a7b3d5e60",
    "environment_id": "a1b2c3d4-…",
    "sdk_key_name": "Production",
    "client_ip": "203.0.113.0/24",
    "connected_at": 1767225600,
    "last_delivered_revision": 1042
  }
]
```

`last_delivered_revision` is the highest flag revision this instance has written to the
stream (`null` until the bootstrap replay was sent). It shows delivery as the server sees it,
not what the SDK applied; an SDK reports that itself with `getHealth()`.

```http
GET /api/health/environments
```

Per environment with open streams on this instance (same visibility rules, counts only):

```json
[
  {
    "environment_id": "a1b2c3d4-…",
    "connections": 12,
    "latest_revision": 1042,
    "connections_behind": 0,
    "oldest_connected_at": 1767225600
  }
]
```

`latest_revision` is the environment's highest committed flag revision (deletions included).
`connections_behind` counts streams not yet sent it: briefly non-zero while a change is in
flight; persistently non-zero means notifications are being lost (see `sync_divergences_total`).
