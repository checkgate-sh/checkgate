---
title: Upgrading to 0.2.1
description: Upgrading a Checkgate server from 0.2.0 to 0.2.1 — no database migration, rolling upgrade and rollback supported, new optional settings.
---

# Upgrading to 0.2.1

Upgrading further? See [Upgrading to 0.3.0](./upgrading-to-0-3-0.md).

## At a glance

| | |
|---|---|
| Database migrations | **None** |
| Required configuration changes | None. New settings are optional (below) |
| SDK compatibility | The SDK protocol is unchanged; SDKs of 0.2.0 and 0.2.1 work with either server |
| Mixed versions (rolling upgrade) | **Supported.** Replace instances one at a time. Changes written on either version reach the streams of both |
| Rollback to 0.2.0 | Start the 0.2.0 binary; no database step |

Tested with release builds of 0.2.0 and 0.2.1 sharing one PostgreSQL and Redis: 0.2.1 started
on the 0.2.0 database, changes written on each version reached streams on the other, and 0.2.0
started again on the database afterwards with the data intact.

## New settings

| Variable | Default | What it does |
|---|---|---|
| `SSE_SESSION_RECHECK_SECS` | `30` | How often a dashboard or token stream re-checks its user's access ([self-hosting](/self-hosting)) |
| `LOGIN_MAX_FAILURES_PER_CLIENT` | `5` | Failed logins per account from one client before that client is locked out ([Login lockout](/self-hosting#login-lockout)) |
| `LOGIN_MAX_FAILURES_PER_ACCOUNT` | `50` | Failed logins per account from all clients before the account is locked |
| `WEBHOOK_ALLOW_PRIVATE_TARGETS` | `true` | `false` refuses loopback and private-network webhook destinations ([details](/self-hosting#webhook-and-integration-destinations)) |
| `PLAYGROUND_MAX_CONCURRENT` | ¼ of `DB_MAX_CONNECTIONS`, 1–4 | Playground evaluations at once per instance |

An invalid value stops the server at start, with a message naming the setting.

## Behaviour changes

- **Login lockout** counts failures per client address and account. Behind a reverse proxy, set
  `TRUSTED_PROXIES`; otherwise every client shares the proxy's address and five failures lock
  the account for everyone, as in 0.2.0. Across all clients an account now locks after 50
  failures per window (0.2.0: 5); set `LOGIN_MAX_FAILURES_PER_ACCOUNT=5` to keep the 0.2.0
  ceiling.
- **Removing a project member** closes that user's open streams on every instance. A user who
  can read no environment gets `403` from `/stream` (0.2.0 opened an empty stream). During a
  rolling upgrade, streams on instances still running 0.2.0 close only when those instances are
  replaced or the client reconnects.
- **The evaluation playground** can answer `503` with `Retry-After` when an instance is already
  running `PLAYGROUND_MAX_CONCURRENT` evaluations.
- **`/health/ready`** checks the database at most once per second per instance; it reports a
  lost database within 3 seconds.
- **Docker:** give the all-in-one container 30 seconds to stop (`docker run --stop-timeout 30`,
  Compose `stop_grace_period: 30s`).
- **Kubernetes operator:** re-apply the CRD before upgrading the operator
  (`kubectl apply -f config/crd/bases/`); the 0.2.0 CRD drops the status fields 0.2.1 records.
  A `FeatureFlag` whose token Secret is in another namespace
  (`spec.server.tokenSecretRef.namespace`) is now refused (`SecretNotAllowed`): move the Secret
  into the FeatureFlag's namespace or start the operator with `--allow-cross-namespace-secrets`
  — before deleting such a `FeatureFlag`: a refused one is deleted without touching Checkgate,
  so its flag and pending change requests would stay.
  Duplicate pending change requests left by operator 0.2.0 are not withdrawn automatically:
  reject or withdraw them in Checkgate. Two `FeatureFlag` objects for the same environment and
  key now resolve to one manager (the older); the other reports a `Conflict` condition.

## Upgrade

1. Back up the database (as before every upgrade).
2. Replace instances one at a time with 0.2.1.

## Rolling back

Stop the 0.2.1 instances and start 0.2.0. If you set any of the new variables, 0.2.0 ignores
them.
