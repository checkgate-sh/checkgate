<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/banner-light.svg">
    <img src="assets/banner-light.svg" alt="Checkgate — Ship with confidence. Roll out with control. Open-source, self-hosted feature management with local evaluation and real-time synchronization." width="100%">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/checkgate-sh/checkgate/actions/workflows/ci.yml"><img src="https://github.com/checkgate-sh/checkgate/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/checkgate-sh/checkgate/releases/latest"><img src="https://img.shields.io/github/v/release/checkgate-sh/checkgate?label=release&color=4f46e5" alt="Latest release"></a>
  <a href="https://www.npmjs.com/package/@checkgate/node"><img src="https://img.shields.io/npm/v/@checkgate/node?label=%40checkgate%2Fnode&color=4f46e5" alt="@checkgate/node on npm"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-4f46e5" alt="License: Apache 2.0"></a>
  <a href="https://checkgate-sh.github.io/checkgate/"><img src="https://img.shields.io/badge/docs-checkgate--sh.github.io-4f46e5" alt="Documentation"></a>
</p>

<p align="center">
  <a href="https://checkgate-sh.github.io/checkgate/"><b>Documentation</b></a> ·
  <a href="docs/guide/quickstart.md"><b>Quickstart</b></a> ·
  <a href="docs/sdks/index.md"><b>SDKs</b></a> ·
  <a href="docs/self-hosting.md"><b>Self-hosting</b></a> ·
  <a href="docs/operations/upgrading-to-0-3-0.md"><b>Upgrading to 0.3.0</b></a> ·
  <a href="CHANGELOG.md"><b>Changelog</b></a>
</p>

<h3 align="center">Open-source feature management for teams that need performance, control and enterprise governance.</h3>

Checkgate turns features on and off without a deploy: for a percentage of users, for the users
your rules select, or for nobody, with one switch. Flags are evaluated **inside your process**
by the SDK, and changes reach every running SDK **as they happen** over a live connection. You
run it on your own infrastructure, with single sign-on, roles, approvals and an audit log for
the teams that need them.

> [!IMPORTANT]
> **Upgrading from 0.2.x?** 0.3.0 migrates the database and changes sessions and project roles,
> and Kubernetes operator users must label their token Secrets and list their servers. Read
> [Upgrading to 0.3.0](docs/operations/upgrading-to-0-3-0.md) and back up first.

## Why Checkgate

- **No network call per flag check.** Each SDK keeps its environment's flags in memory and
  evaluates them with the same Rust engine, in Node.js, Python, the browser, React Native and
  Flutter. Your request path never waits on Checkgate, and keeps answering from the last known
  flags if the server is unreachable.
- **Live updates.** One Server-Sent Events stream per SDK delivers changes as they happen, with
  heartbeats, reconnects and a polling fallback. No redeploy, no restart.
- **Release control.** Targeting rules, reusable segments, percentage rollouts, multivariate
  flags, prerequisites, scheduled changes, and change requests that someone else must approve.
- **Governance for real teams.** Single sign-on, roles and groups, protected environments,
  service accounts for automation, two-person approval for administrator rights, and a
  searchable, exportable audit log.
- **Yours to run.** One Rust server with PostgreSQL and Redis, or an all-in-one image. The
  dashboard ships its own fonts and assets, so it works in air-gapped networks. Apache 2.0.

## How it works

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/architecture/overview-dark.svg">
    <img src="assets/architecture/overview-light.svg" width="100%" alt="How Checkgate works. Sync path: a flag changes in the dashboard or API; the Checkgate server commits it to PostgreSQL, fans it out to every server instance through Redis, and pushes it over a Server-Sent Events stream to each SDK, which reconnects with backoff and polls the snapshot only if a stream cannot be established. Evaluation path: your code calls isEnabled(), and the SDK answers from its local flag store with its Rust engine, inside your process, with no network request.">
  </picture>
</p>

The server distributes configuration; it never evaluates your application's flag checks. If the
stream drops, the SDK keeps serving the last flags it received. See
[Architecture](docs/guide/architecture.md) and [Reliability](docs/operations/reliability.md).

## Quickstart

You need Docker (running) and Node.js 22 or later. From a clone, one script starts a local,
development-only Checkgate, completes setup, creates the flag `new-checkout` (on for the `pro`
plan) and writes an SDK key to `quickstart/.env`:

```bash
git clone https://github.com/checkgate-sh/checkgate.git && cd checkgate
./quickstart/start.sh --seed
cd quickstart/node && npm install && node --env-file=../.env index.mjs
```

The example evaluates the flag in-process and prints `new-checkout: user-pro=true  user-free=false`.
Sign in at <http://localhost:3000> with the printed credentials, switch `new-checkout` off, and
the running example prints the new answer without a restart. `./quickstart/start.sh --down`
removes everything. The script generates throwaway secrets: never reuse its settings outside
your machine.

In your own code:

```typescript
import { CheckgateClient } from '@checkgate/node'

const client = new CheckgateClient({
  serverUrl: 'http://localhost:3000',
  sdkKey: process.env.CHECKGATE_SDK_KEY!,
})
await client.connect()

client.isEnabled('new-checkout', 'user-123', { plan: 'pro' }) // local: no network request
```

Python and troubleshooting: [Five-minute quickstart](docs/guide/quickstart.md). For a real
deployment: [Getting started](docs/guide/getting-started.md) and [Self-hosting](docs/self-hosting.md).

## Features

**Feature management**
- Boolean, string, integer and JSON flags; targeting rules on any attribute; reusable segments.
- Sticky percentage rollouts, weighted variants and prerequisite flags.
- Scheduled changes, environment comparison and promotion, an evaluation playground that shows
  what an SDK would answer and why, impressions, exposure and experiments.

**Release governance**
- Per-environment change requests: a second person approves; self-approval is blocked.
- Protected environments that only roles with that permission may change.
- Flag history per flag, and a workspace [audit log](docs/guide/audit-log.md) of sign-ins,
  access changes, tokens and flag changes, with search, CSV / JSON Lines export and a retention
  period. It is an ordinary database table, not tamper-proof storage: export it if you need an
  independent copy.

**Identity and access**
- [Single sign-on](docs/sso/index.md) with OpenID Connect, groups from your provider and
  accounts created at first sign-in. Kanidm and Keycloak are tested against real providers in
  CI; the Microsoft Entra ID, Okta and Google Workspace presets are implemented with real-tenant
  validation pending; any other OpenID Connect provider is protocol-tested.
- Built-in and custom [roles](docs/guide/roles-and-permissions.md), groups, and project
  administrators. New workspace administrators need a second administrator's approval.
- [Service accounts](docs/guide/service-accounts.md) for CI/CD, Terraform, Kubernetes and AI
  agents: their own scoped, expiring tokens, never a person's.
- Revocable sessions: disabling an account signs it out everywhere and stops its tokens.

**Self-hosting and operations**
- Docker image (all-in-one or with your own PostgreSQL and Redis), health and readiness probes,
  Prometheus metrics, structured logs, rolling restarts.
- No external calls from the dashboard: fonts and assets are bundled, compressed and cached.
- A tested [rollback path](docs/operations/upgrading-to-0-3-0.md#rolling-back-to-0-2-1) to 0.2.1.

## Dashboard

<table>
  <tr>
    <td width="50%"><img src="assets/screenshots/01-dashboard.png" alt="Checkgate overview for the Production environment: flag counts, recent flags with rollout and status, and an upcoming scheduled change"></td>
    <td width="50%"><img src="assets/screenshots/03-flag-editor.png" alt="Flag editor drawer: key, description, type, on/off switch, rollout percentage and targeting rules"></td>
  </tr>
  <tr>
    <td><b>Overview</b> — flags, rollouts and upcoming changes per environment.</td>
    <td><b>Flag editor</b> — rollout percentage, targeting rules and prerequisites.</td>
  </tr>
  <tr>
    <td><img src="assets/screenshots/04-change-requests.png" alt="Pending change requests in Production, each with Approve and Reject actions"></td>
    <td><img src="assets/screenshots/09-audit-log.png" alt="Workspace audit log with retention setting, filters, CSV export and recent events"></td>
  </tr>
  <tr>
    <td><b>Change requests</b> — someone other than the requester approves.</td>
    <td><b>Audit log</b> — search, filter, export and retention.</td>
  </tr>
  <tr>
    <td><img src="assets/screenshots/10-roles.png" alt="Roles page with the built-in Viewer, Editor and Project admin roles and a custom Release manager role"></td>
    <td><img src="assets/screenshots/11-service-accounts.png" alt="Service accounts for a deploy pipeline, Terraform and typed-flag generation, each with its project and token status"></td>
  </tr>
  <tr>
    <td><b>Roles</b> — built-in and custom, per project.</td>
    <td><b>Service accounts</b> — automation with its own tokens.</td>
  </tr>
</table>

The v0.3.0 dashboard with example data. More in the [dashboard tour](docs/guide/dashboard.md).

## SDKs and integrations

| Runtime | Package | Notes |
|---|---|---|
| Node.js | [`@checkgate/node`](docs/sdks/nodejs.md) (NAPI) | npm |
| Python | [`checkgate`](docs/sdks/python.md) (PyO3) | PyPI · CPython 3.11+ |
| Browser | [`@checkgate/web`](docs/sdks/web.md) (WebAssembly) | npm |
| React Native | [`@checkgate/react-native`](docs/sdks/react-native.md) (JSI) | npm · Android build verified in CI; iOS not certified |
| Flutter | [`checkgate_flutter`](docs/sdks/flutter.md) (FFI) | pub.dev · bundles no engine: you build and link it |
| OpenFeature | [`@checkgate/openfeature-provider`](docs/sdks/openfeature.md) (Node.js server) | npm |
| Express · Fastify · NestJS | [`@checkgate/node-integrations`](docs/sdks/node-frameworks.md) | npm |
| SSR and edge | [`@checkgate/ssr`](docs/ecosystem/ssr.md), [`@checkgate/edge`](docs/ecosystem/edge.md) | npm |
| Typed flags | [`@checkgate/cli`](docs/ecosystem/cli.md) | npm |
| AI agents | [`@checkgate/mcp-server`](docs/ecosystem/mcp.md) | npm · read-only by default; can propose changes, never apply or approve them |
| Infrastructure as code | [Terraform / OpenTofu provider](docs/ecosystem/terraform.md) | build from source (not on the Terraform Registry) |
| Kubernetes | [Operator](docs/ecosystem/kubernetes.md) (`FeatureFlag` resources) | build from source; no published image |

Every SDK runs the same evaluation engine and checks the same shared test vectors. Which
packages your stack needs: [Which SDK do I need?](docs/sdks/index.md)

## Performance

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/benchmarks/performance-dark.svg">
    <img src="assets/benchmarks/performance-light.svg" width="100%" alt="Checkgate v0.1.31 performance, measured on a 4-core laptop with the server limited to 1 vCPU and 512 MiB, each figure next to v0.1.30 measured in the same session: Node SDK isEnabled() median 1.0 µs (v0.1.30: 7.2 µs); 591 req/s snapshot throughput at 1,000 concurrent clients, median of runs (v0.1.30: 489); 1.51 ms server CPU time per request (v0.1.30: 1.92 ms), peak RSS 59 MiB; update propagation p99 198 ms at 1,000 SDK clients pooled over 6 runs, p50 39 ms, median run p99 84 ms (v0.1.30: 75 ms), none of 1.2 million deliveries missed.">
  </picture>
</p>

These are the published **v0.1.31** results (4-core Intel laptop, server limited to 1 vCPU /
512 MiB, 3 runs per measurement), not a guarantee for your workload. **0.3.0 has not yet been
re-measured on a qualified benchmark host**, so no 0.3.0 performance figures are claimed. The
evaluation engine is unchanged since 0.2.1. Methodology, every run and the raw data:
[Public benchmarks](docs/performance/benchmarks.md).

## Infrastructure cost

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/benchmarks/cost-dark.svg">
    <img src="assets/benchmarks/cost-light.svg" width="100%" alt="Checkgate v0.1.31 infrastructure cost, measured on one server limited to 1 vCPU and 512 MiB with PostgreSQL and Redis: 10,000 streaming clients held at 14.7 % of one core and 448 MiB idle, with 6.5 KB of heartbeats per client per hour. For 1,000 clients, streaming needs 8.7 GB of traffic a month (calculated) and delivers a change in 33 ms (p50); polling every 60, 30 or 10 seconds needs 669, 1,340 or 4,020 GB and leaves flags 30, 15 or 5 seconds stale (p50). Projected at AWS us-east-1 list prices accessed 2026-11-19: $38.56 a month for 100 to 10,000 streaming clients, and $89.80, $150.08 or $390.94 for 1,000 clients polling. A projection, not a quote; polling here returns the whole flag set every time.">
  </picture>
</p>

v0.1.31 figures. Measured, calculated and projected figures are kept apart, and PostgreSQL and Redis are included.
Prices are dated list prices, not a quote. Method, assumptions and sources:
[Infrastructure cost and efficiency](docs/performance/cost-efficiency.md).

## Documentation

- **Start:** [What is Checkgate?](docs/guide/what-is-checkgate.md) · [Quickstart](docs/guide/quickstart.md) · [Getting started](docs/guide/getting-started.md) · [Core concepts](docs/guide/concepts.md)
- **Build:** [SDKs](docs/sdks/index.md) · [Integrations](docs/ecosystem/ssr.md) · [REST API and SSE reference](docs/api-reference.md)
- **Govern:** [Single sign-on](docs/sso/index.md) · [Roles and permissions](docs/guide/roles-and-permissions.md) · [Service accounts](docs/guide/service-accounts.md) · [Approvals](docs/guide/governance.md) · [Audit log](docs/guide/audit-log.md)
- **Operate:** [Self-hosting](docs/self-hosting.md) · [Upgrading to 0.3.0](docs/operations/upgrading-to-0-3-0.md) · [Reliability](docs/operations/reliability.md) · [Observability](docs/operations/observability.md) · [Production security settings](docs/self-hosting.md#security)
- **Project:** [Roadmap](docs/roadmap.md) · [Changelog](CHANGELOG.md)

## Contributing

Issues and pull requests are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[Apache License 2.0](LICENSE).
