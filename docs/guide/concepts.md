---
title: "Core Concepts — Projects, Environments, Flags, Targeting & Rollouts"
description: "Understand Checkgate's building blocks: the workspace/project/environment hierarchy, flag schema, targeting rule operators, deterministic rollout hashing, user context, impression tracking, and the SSE update channel."
---

# Core Concepts

## Hierarchy

Checkgate organizes everything into a four-level hierarchy:

```
Workspace (singleton — one per installation)
  └── Projects  (e.g. "Mobile App", "Web App", "API Service")
        ├── Members  (per-project user roles)
        └── Environments  (e.g. Production, Staging, Development)
              ├── SDK Keys  (per-environment, auth for SDK clients)
              ├── Flags     (per-environment configuration)
              └── Impressions
```

Each **project** is a fully isolated space: its own environments, flags, SDK keys, and team members. Changes in one project never affect another.

## Projects

A project represents a single application or service. You might have separate projects for your mobile app, your backend API, and an internal tooling suite — each with independent flag configurations and team membership.

### Creating Projects

The first project is created during the **setup wizard**. Additional projects can be added from the **Projects** page (admin only). The first project comes with four environments (below); a project created later starts with none, so add its environments before creating flags.

### Project Membership

Users can be members of one or more projects with a per-project role. A **workspace admin** always has full access to all projects regardless of membership.

## Environments

Environments are isolated flag namespaces within a project. Every flag belongs to exactly one environment, so Production, Staging, and Development each have their own independent configuration.

The first project (created by the setup wizard) is seeded with four environments:

| Environment | Color | Notes |
|-------------|-------|-------|
| Production | Red | |
| Staging | Amber | |
| UAT | Violet | |
| Development | Green | Default — used when no environment is specified, and the environment of the SDK key created at setup |

The active environment is shown in the dashboard sidebar and can be switched at any time. The **Promote** action copies a flag's configuration from one environment to another in a single atomic transaction.

## Flags

A feature flag is the central object in Checkgate. Every flag has:

| Field | Type | Description |
|-------|------|-------------|
| `key` | `string` | Unique identifier within an environment (e.g. `new-checkout-flow`) |
| `is_enabled` | `boolean` | Master on/off switch |
| `rollout_percentage` | `number \| null` | 0–100 percentage rollout, or null for 100% |
| `description` | `string \| null` | Human-readable description |
| `rules` | `TargetingRule[]` | Optional targeting rules |

### Flag Key Naming

Use lowercase kebab-case or snake_case for flag keys: `new-checkout-flow`, `beta_dashboard`, `dark-mode-v2`. Keys must contain only ASCII alphanumerics, underscores, or hyphens, and are at most 100 characters. Keys are immutable after creation — to rename a flag, delete and recreate it.

Flag keys are unique **per environment**. The same key can exist in multiple environments with different configurations.

## Targeting Rules

Targeting rules let you enable a flag for specific users regardless of the rollout percentage.

A rule has three parts:

| Field | Type | Description |
|-------|------|-------------|
| `attribute` | `string` | User attribute to match (e.g. `email`, `plan`) |
| `operator` | `Operator` | How to compare the attribute |
| `values` | `string[]` | List of values to match against |

### Operators

| Operator | Description | Example |
|----------|-------------|---------|
| `equals` | Exact match (any value in the list) | `plan` equals `["enterprise"]` |
| `not_equals` | No match in the list | `plan` not_equals `["free"]` |
| `contains` | Substring match | `email` contains `["@acme.com"]` |
| `starts_with` | Prefix match | `region` starts_with `["eu-"]` |
| `ends_with` | Suffix match | `email` ends_with `["@contractor.com"]` |
| `greater_than` | Numeric `>` (any value) | `age` greater_than `["18"]` |
| `greater_than_or_equal` | Numeric `≥` | `age` greater_than_or_equal `["18"]` |
| `less_than` | Numeric `<` | `cart_total` less_than `["100"]` |
| `less_than_or_equal` | Numeric `≤` | `score` less_than_or_equal `["0.5"]` |

The numeric operators parse both the attribute and the rule values as numbers (integers or
floats). A non-numeric attribute value never matches, so a `greater_than` rule will not admit
users whose attribute is missing or non-numeric.

### Rule Evaluation

- Rules are evaluated in order; **first match wins**
- If a rule matches, the flag returns `true` immediately (bypasses rollout %)
- If no rule matches, evaluation falls through to the rollout percentage
- A user missing the targeted attribute satisfies `not_equals` (they are "not X"), but fails all other operators

### Example: Internal Beta

Enable a flag for all employees regardless of the 5% global rollout:

```json
{
  "key": "ai-assistant",
  "is_enabled": true,
  "rollout_percentage": 5,
  "rules": [
    {
      "attribute": "email",
      "operator": "ends_with",
      "values": ["@yourcompany.com"]
    }
  ]
}
```

Result:
- `alice@yourcompany.com` → `true` (rule match)
- `bob@customer.com` → 5% chance of `true` (rollout hash)

## Segments

A **segment** is a reusable, named set of targeting rules — define an audience like
"Internal Employees" or "Beta Users" once, then reference it from any flag instead of
copy-pasting the same rules everywhere.

```json
// Segment "internal-employees"
{
  "key": "internal-employees",
  "name": "Internal employees",
  "rules": [
    { "attribute": "email", "operator": "ends_with", "values": ["@yourcompany.com"] }
  ]
}
```

```json
// A flag referencing the segment by key
{
  "key": "ai-assistant",
  "is_enabled": true,
  "rollout_percentage": 5,
  "rules": [
    { "segment_key": "internal-employees" }
  ]
}
```

- Segments are **expanded server-side** into their concrete rules before flags are broadcast,
  so SDKs stay simple — they never need to know segments exist.
- Editing a segment automatically re-broadcasts every flag that references it, so audiences
  update everywhere at once.
- A rule that references a `segment_key` can also carry a `variant`, which propagates to the
  segment's rules that don't specify their own.

See the [Segments guide](/guide/segments) for full details, and the
[API reference](/api-reference#segments) for the CRUD endpoints.

## Rollout Percentage

The rollout percentage enables gradual feature releases. Checkgate uses **deterministic consistent hashing** (MurmurHash3) to assign users to buckets:

- The same user always gets the same result for the same flag
- Buckets are stable across restarts and server instances
- Increasing from 10% to 20% enables the flag for a new cohort without disrupting the existing 10%

### Special Values

- `null` (no rollout) — effectively 100%; all users get `true` if enabled
- `0` — no one gets `true` (useful to disable without deleting)
- `100` — everyone gets `true`

## Weighted Variants (A/B Testing)

For string, integer, and JSON flags, `variants` distributes traffic across **multiple**
values by weight — e.g. a 60/30/10 split across `"control"` / `"treatment-a"` /
`"treatment-b"` — instead of always returning a single `default_value`. This is the
building block for A/B/n experiments.

```json
{
  "key": "checkout-experiment",
  "is_enabled": true,
  "flag_type": "string",
  "variants": [
    { "weight": 60, "value": "control" },
    { "weight": 30, "value": "treatment-a" },
    { "weight": 10, "value": "treatment-b" }
  ]
}
```

- Applies only when the flag is enabled, the user is inside `rollout_percentage`, and no
  targeting rule matched — rules and rollout still take priority, exactly as they do for
  `default_value`.
- Weights don't need to sum to 100 — they're normalized against their total (`[6, 3, 1]`
  behaves identically to `[60, 30, 10]`).
- Bucketing is deterministic and sticky per user (same MurmurHash3 approach as rollout
  percentage, salted independently so variant assignment doesn't correlate with which users
  pass the rollout gate).
- Leave `variants` empty (the default) to keep returning `default_value` as before — fully
  backward compatible.

## Prerequisite Flags

A flag can require another flag to be enabled — or resolved to a specific value — before its
own rules and rollout are even considered. This is checked **first**, ahead of targeting rules
and the rollout percentage: if any prerequisite is unsatisfied, the flag evaluates as disabled
regardless of its own `is_enabled`/rules/rollout configuration.

```json
{
  "key": "advanced-search",
  "is_enabled": true,
  "prerequisites": [
    { "flag_key": "search-v2-infra" },
    { "flag_key": "theme", "required_value": "dark" }
  ]
}
```

- `flag_key` — the prerequisite flag's key.
- `required_value` (optional) — the specific value the prerequisite must resolve to. Omit it to
  just require the prerequisite be enabled (the common case for boolean prerequisites, which
  have no other meaningful value to check).
- Prerequisites are evaluated recursively — a prerequisite can itself have prerequisites — with
  a depth limit that fails closed on cycles (e.g. flag A requiring flag B which requires flag A
  back) or excessively deep chains, rather than looping forever.
- A prerequisite referencing a flag that no longer exists is treated as unsatisfied (fails
  closed) rather than silently passing.
- Leave `prerequisites` empty (the default) for a flag that evaluates independently — fully
  backward compatible.

## User Context

When evaluating a flag, you provide a user context:

```typescript
client.isEnabled('flag-key', 'user-id', {
  email: 'alice@example.com',
  plan: 'pro',
  region: 'eu-west-1',
})
```

- `user-id` — the stable identifier used for rollout hashing (typically your database user ID or UUID)
- Attributes — arbitrary key-value pairs used for targeting rule matching

Attributes are used locally for rule evaluation and are **not sent to the server** unless you enable `sendEvaluationContext`, which adds them to reported impressions.

## Impression Tracking

SDKs can report flag evaluation events back to the server asynchronously. This powers the **Impressions** dashboard page.

An impression payload:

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

- Sent as a batch `POST` to `/api/environments/{env_id}/impressions`
- Authenticated with an SDK Bearer key
- Fire-and-forget — evaluation is never blocked waiting for the report
- Up to 500 impressions per batch

### Impressions Dashboard

The Impressions page has two tabs:

**Analytics** — aggregate statistics per flag: total evaluations, true/false split, unique user count, last seen timestamp.

**Stream** — a live evaluation log that auto-refreshes every 3 seconds. Useful for debugging "why isn't this flag working for that user?". Filters by flag key, user ID, and evaluated value. Click any row to expand the full evaluation context JSON.

Impressions also feed two higher-level analytics views:

- **[Exposure dashboards](/guide/experimentation#exposure-dashboards)** — for a given flag, which users are being exposed to which variant, with a per-variant distribution and a daily timeline.
- **[Experiments (A/B testing)](/guide/experimentation#a-b-testing)** — pair a flag with a conversion goal event and Checkgate computes each variant's conversion rate, uplift, and statistical significance.

## Governance

For larger teams, Checkgate adds a governance layer on top of flags — an **audit log** of every
change, per-environment **change-request approvals**, **scheduled changes**, flag **lifecycle**
metadata (tags, owner, archival), a **cross-environment diff**, and revocable tokens for automation
([service accounts](/guide/service-accounts) and personal access tokens). See the [Governance guide](/guide/governance) for the full picture.

## Users and Roles

- A **workspace admin** has every permission in every project, and manages users, roles, projects, single sign-on, webhooks and chat alerts.
- Everyone else is a workspace **member** with no access of their own. They are given access per project on **Project settings → Members**. Each membership has a role, independent of any other project:

| Project role | Access |
|------|--------|
| `viewer` | Read flags, segments, experiments, analytics and the audit log |
| `editor` | Viewer, plus change flags (protected environments included), segments and experiments, and approve change requests |
| `admin` (Project admin) | Editor, plus manage the project's members, environments and SDK keys |
| Custom | Any set of project permissions, defined by a workspace admin |

- Removing a user from a project revokes their access to that project's flags and environments; it does not delete their account.

See [Roles and permissions](/guide/roles-and-permissions) for every permission, protected environments and the rules against privilege escalation.

Users authenticate with **email and password**, or with [single sign-on](/sso/) (OpenID Connect), through the dashboard login page. The first admin account is created during the setup wizard. Additional users are managed from the **Users** page (workspace admin only).

Sessions are stored on the server; see [Authentication](#authentication).

## SDK Keys

SDK keys (`sk_live_...`) authenticate SDK clients. Each key is tied to a specific **environment** — so the key implicitly identifies both the project and the environment that SDK clients will receive flags from. SDK keys ship inside apps, so they only reach the SDK endpoints (streaming and reading that environment's flags, reporting its impressions and events); programmatic API access uses a [service account](/guide/service-accounts) token or a personal access token.

- Keys are managed on **Project settings → SDK keys**
- Multiple keys per project are supported (e.g. one per service or platform)
- One key is auto-generated for the default (**Development**) environment on first boot
- Keys are shown in full only once — copy them immediately after creation
- Revoking a key rejects new requests with it immediately (401). Streams already open in the key's environment close within a few seconds on every instance (`SSE_RESYNC_SPREAD_MS`); the revoked key's clients are refused when they reconnect, and other clients of that environment reconnect once
- The legacy `SDK_KEY` environment variable is also accepted for backwards compatibility. It is **not** bound to an environment: it reaches every environment of every project, and it cannot be revoked in the dashboard (see [Environment variables](/self-hosting#environment-variables)). Don't use it in new deployments

## SSE Stream

The SSE stream (`GET /stream`) is the connection between the server and each SDK client. It uses the W3C Server-Sent Events standard.

### Events

| Event | Payload | Description |
|-------|---------|-------------|
| `connected` | `{"environment_id": "<uuid>", "heartbeat_ms": 15000}` | Connection established; the bootstrap replay follows |
| `update` | JSON string | A flag was upserted or deleted (bootstrap replay and live changes) |
| `ready` | flag count | Bootstrap replay complete; the SDK applies it and resolves `connect()` |
| `heartbeat` | `{}` | After 15 s of silence; SDKs treat 3 missed intervals as a dead stream |

### Update Payload

```json
// Upsert
{"type": "UPSERT", "env_id": "<uuid>", "flag": { ...flag object... }, "revision": 41}

// Delete
{"type": "DELETE", "env_id": "<uuid>", "key": "flag-key", "revision": 42}
```

The stream is **scoped to the environment identified by the SDK key**. When a client connects, the server looks up the key's `environment_id`, bootstraps only the flags for that environment, and filters all live updates to that environment. Clients only ever see flags for their own project and environment.

## Authentication

People sign in to the dashboard and get a session. Programs use a bearer token: SDKs an SDK key, automation a service-account token, scripts a person's personal access token. The [API reference](/api-reference#authentication) lists what each credential may call.

| Credential | Used by |
|---|---|
| Session (email and password, or [single sign-on](/sso/)) | People in the dashboard |
| SDK key (`sk_live_…`) | SDKs, for one environment |
| Service-account token (`cgs_…`) | CI/CD, Terraform, the Kubernetes operator, the MCP server ([service accounts](/guide/service-accounts)) |
| Personal access token (`pat_…`) | Scripts acting as a person |

### Dashboard Users (Session Cookie)

People sign in with **email and password**, or with single sign-on, at `/login`. On success, the server creates a server-side session and issues an HttpOnly cookie (`__Host-cg_session`, or `cg_session` when `COOKIE_SECURE=false`) holding a random session id. The cookie is:

- `HttpOnly` — not accessible to JavaScript
- `SameSite=Strict` — not sent on cross-origin requests (primary CSRF protection)
- AES-256-GCM encrypted, and only an opaque id: the session itself lives in PostgreSQL
- Valid for 7 days by default (`SESSION_MAX_AGE_HOURS`; single sign-on sessions 8 hours, `SSO_SESSION_MAX_AGE_MINUTES`), with an optional idle limit (`SESSION_IDLE_TIMEOUT_MINUTES`)

Because sessions are stored on the server, signing out, **Sign out everywhere**, changing your password, or an administrator disabling an account or ending its sessions takes effect on every server instance at the next request. Live dashboard streams close at once. For sessions from 0.2.x, see [Upgrading to 0.3.0](/operations/upgrading-to-0-3-0#sessions-and-tokens).

### SDK Clients (Bearer Token)

SDK clients authenticate with an SDK key:

```http
Authorization: Bearer sk_live_your_key_here
```

For browser `EventSource` connections that cannot set custom headers, the key can also be passed as a query parameter:

```
GET /stream?sdk_key=sk_live_your_key_here
```

All API and stream endpoints require authentication. There is no "open mode."
