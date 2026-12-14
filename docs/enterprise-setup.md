---
title: "Enterprise Setup — Migrating from LaunchDarkly to Checkgate"
description: "A guide for engineering teams migrating from LaunchDarkly to self-hosted Checkgate. Covers infrastructure provisioning, AWS deployment, dashboard onboarding, and SDK integration."
---

# Enterprise Setup Guide: Migrating from LaunchDarkly

This guide is designed for engineering teams looking to transition from a managed service like LaunchDarkly to a self-hosted Checkgate environment. It focuses on high-performance, data-sovereign feature flagging.

## Phase 1: Infrastructure Provisioning

Checkgate is designed to be "stateless" and "self-healing," meaning it can be scaled horizontally behind a load balancer as long as all instances share the same PostgreSQL and Redis backends.

### 1. The Database (PostgreSQL)
Checkgate uses PostgreSQL for long-term persistence of flags, user roles, and audit logs.
- **Requirement**: A standard PostgreSQL instance (RDS, Cloud SQL, or self-hosted).
- **Automation**: Checkgate handles its own schema management. When you provide a `DATABASE_URL`, the server automatically runs migrations on startup, creating and updating tables as needed. No manual SQL scripts are required.

### 2. The Real-Time Sync (Redis)
Checkgate uses Redis for inter-instance communication and real-time updates.
- **Requirement**: A standard Redis instance (ElastiCache, MemoryStore, or self-hosted).
- **The Sync Engine**: Checkgate uses the **Redis Pub/Sub** pattern. When a flag is updated on one server instance, it broadcasts a message via Redis. Every instance receives it and pushes it to its connected SDKs of that environment.
- **Resilience**: If Redis is temporarily unavailable, flags keep being served from PostgreSQL (SSE bootstrap, snapshot polling, REST) and SDKs keep evaluating their local copies; once Redis is back, SSE clients are told to reconnect and re-bootstrap so no change is missed.

---

## Phase 2: Production Deployment

For production environments, we recommend deploying the **Checkgate Docker image** to an orchestrator like AWS ECS (Fargate), AWS EC2, or Kubernetes.

### Example: AWS ECS / EC2 Start
```bash
# --stop-timeout 30: room for the server's 20 s graceful drain (Docker's default is 10 s)
docker run -d -p 3000:3000 --stop-timeout 30 \
  -e DATABASE_URL="postgres://user:pass@your-rds-endpoint:5432/checkgate" \
  -e REDIS_URL="redis://your-elasticache-endpoint:6379" \
  -e SESSION_SECRET="$(openssl rand -hex 32)" \
  -e SETUP_TOKEN="$(openssl rand -hex 32)" \
  -e TRUSTED_PROXIES="10.0.0.0/16" \
  -e COOKIE_SECURE="true" \
  ghcr.io/checkgate-sh/checkgate:<version>
```

Passing `DATABASE_URL` and `REDIS_URL` runs the image in **external mode**: it
starts only the server and dashboard, never the bundled PostgreSQL or Redis, and
exits with a clear error if either URL is missing. Every replica must share the
same database, Redis, `SESSION_SECRET` and `SETUP_TOKEN`. Set `TRUSTED_PROXIES`
to the addresses your load balancer connects from so rate limits apply per
client. See [Self-Hosting](./self-hosting.md) for every option.

---

## Phase 3: The Dashboard Onboarding

Once your Control Plane is accessible (e.g., at `https://flags.internal.com`), you will be redirected to the setup wizard at `/setup` on first visit:

0. **Setup token** — the `SETUP_TOKEN` value you deployed with. It proves you
   operate this installation, so nobody else can claim it first.
1. **Workspace name** — your company or team name, shown on the login page.
2. **Admin account** — your name, work email, and a password (minimum 8 characters).
3. **SDK key** — auto-generated on first boot for the default (Development) environment; copy it now for use in your applications.

After completing the wizard you are logged in as the first admin. Additional users are created from the **Users** page, and SDK keys for other environments under **Project settings → SDK keys**.

Then set up identity and automation:

1. Set `CHECKGATE_PUBLIC_URL` and `CHECKGATE_SECRET_KEY` on every server (see
   [Self-Hosting](./self-hosting.md#environment-variables)).
2. Add a second workspace administrator. With only one, the server operator
   starts one server with `CHECKGATE_ADMIN_BOOTSTRAP=allow` once (see
   [Recovering administrator access](/sso/enforcement#recovering-administrator-access)).
3. Configure [single sign-on](/sso/) and give one or two administrators
   emergency access before you [require it](/sso/enforcement).
4. Create [service accounts](/guide/service-accounts) for CI/CD, Terraform and
   the Kubernetes operator instead of personal access tokens.

---

## Phase 4: App Integration (SDKs)

Transitioning from LaunchDarkly involves replacing the LD client with a Checkgate SDK.

### example: Flutter / Dart Integration
```dart
// 1. Initialize the client
final checkgate = CheckgateClient(
  serverUrl: "https://flags.internal.com",
  sdkKey: "sk_live_...",
);

await checkgate.connect();

// 2. Evaluate flags locally (no request per evaluation)
bool showNewFeature = checkgate.isEnabled("new_feature_v2", currentUserId, {"plan": "pro"});
```

## Why Enterprise Teams Choose Checkgate
- **Data Sovereignty**: flags, user identities and evaluation data stay on your infrastructure; no third-party service receives them. Browser and mobile SDKs download their environment's targeting rules to the device, so keep personal data such as email addresses out of client-side rules.
- **In-Process Evaluation**: Decisions happen in microseconds inside your application's memory, in the shared Rust core.
- **Cost Transparency**: No per-user, per-seat, or per-flag pricing. Evaluation cost does not grow with users; server cost grows with connected clients (one server held 10,000 idle streams at 1 vCPU / 512 MiB in our [cost benchmark](/performance/cost-efficiency); `SSE_MAX_CONNECTIONS` defaults to 10,000 per instance).
