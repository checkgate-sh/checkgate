---
title: "Governance — Approvals, Audit Log, Scheduled Changes & Access Control"
description: "Move fast without breaking things: Checkgate's governance layer — role-based access control, an audit log, change-request approvals, scheduled changes, flag lifecycle metadata, cross-environment diff, and scoped personal access tokens."
---

# Governance

As a flag system grows, "who can change what, when, and how do we review it?" matters as much as
evaluation. Checkgate layers governance on top of flags without slowing down the common case.

## Roles & access control

Workspace administrators can do everything. Everyone else gets permissions per project through a **role**:

- **Viewer** reads.
- **Editor** changes flags, segments and experiments and approves changes.
- **Project admin** also manages members, environments and SDK keys.
- **Custom roles** hold any set of project permissions.

Environments can be **protected**, so that changing them takes an extra permission. Webhooks and chat alerts stay with workspace administrators. See [Roles and permissions](/guide/roles-and-permissions) for the full list and the rules that stop privilege escalation.

## Change requests (approvals)

Each environment has a **`require_approval`** toggle. When it's on, a flag `PATCH` is **not**
applied immediately — it's captured as a pending **change request** that a *different* person
with the `change.approve` permission must review (self-approval is blocked). Since 0.2.0 the same goes for **creating** a flag
that would serve anything: an enabled flag, or a disabled one with its own off value, becomes a
pending `create` request, and nothing reaches SDKs until it is approved.

- **Approve** applies the original patch atomically against whatever the flag's current state is
  at approval time — so an approval always lands cleanly on top of the latest data, not a stale
  snapshot. If the update fails, the request remains pending and can be retried.
- **Approving a creation** inserts the flag then; the audit log names the reviewer as actor and
  keeps the requester. If the key was created in the meantime, approval returns `409` and the
  request stays pending.
- **Reject** / **withdraw** never touch the flag (a rejected creation leaves no flag at all).
- It's scoped per environment, so Production can require review while Development stays
  frictionless.

Replacing an existing flag through POST, deleting a flag, promoting into a protected environment, scheduling a change, and editing segments return `409 Conflict` while approval is enabled. Submit a flag PATCH for review instead. Creating an **inert** flag — disabled, with no `disabled_value` (it serves the built-in `false`) — still applies at once, so teams can add a flag and then propose turning it on. Before 0.2.0 any new flag, enabled ones included, applied at once.

This gives you a pull-request-style gate on your highest-risk changes. See the
[Change Requests API](/api-reference#change-requests).

A queued request only helps if someone knows it's waiting — wire the environment up to
[Slack or Teams alerts](/ecosystem/chat-alerts) so `change_request.opened` lands in the channel
your reviewers already watch.

::: warning Automation & approvals
If an environment requires approval, programmatic updates (Terraform, the operator, scripts) can't
apply synchronously — the change is queued for review. Since 0.2.0 that includes creating a flag
that is not inert (the Go client returns `ErrApprovalRequired`). Point infrastructure-as-code at a
non-gated environment, or approve out of band. The [Terraform provider](/ecosystem/terraform)
surfaces this explicitly rather than hanging.
:::

## Scheduled changes

Queue a flag change to apply at a future time — a launch at 9am, a rollout bump overnight, a
kill-switch flip after a maintenance window. A background worker applies due changes
(multi-instance safe). Manage them on the **Scheduled** page or via the
[Scheduled Changes API](/api-reference#scheduled-changes).

## Flag lifecycle

Keep a growing flag set tidy with dashboard-only metadata that never affects evaluation:

- **Tags** — free-form labels for search and filtering.
- **Owner email** — who's responsible for the flag.
- **Archival** — a reversible soft-delete that hides a flag from the default list with zero
  evaluation impact: SDKs keep receiving and evaluating an archived flag exactly as before, so
  archive a flag only once no code reads it (or delete it to stop serving it).

These live on a metadata wrapper and are never sent to SDKs or over SSE.

## Cross-environment diff

The **Compare environments** view shows where two environments diverge — flags that exist in only
one, or that differ in evaluation-relevant fields (rollout, rules, variants, prerequisites; tags
and ownership are ignored). Each difference offers a one-click sync, complementing the per-flag
**Promote** action for keeping Staging and Production aligned.

## Personal access tokens

For CI/CD, Terraform and other automation, use a [service account](/guide/service-accounts) token;
a **personal access token** acts as you, for your own scripts. SDK keys are public and can only
reach the SDK endpoints (stream, snapshot, reading flags, impressions and events):

- A token acts as its owning user (same role, same project memberships) and can be capped to
  **`read_only`**, or to **`propose`**: reads, plus proposing flag changes that someone else must
  approve — every edit becomes a pending change request, and the token can never create a flag
  or approve, reject or apply anything. Use it for AI agents
  ([MCP server](/ecosystem/mcp)).
- Tokens are **SHA-256 hashed at rest** and support optional expiry. You create your own;
  workspace administrators can also list and revoke anyone's tokens (**Users**), and disabling an
  account stops all of its tokens.
- Without [single sign-on enforcement](/sso/enforcement#personal-access-tokens), a token can be
  created without an expiry. Set `expires_in_days` and rotate tokens instead.
- A token cannot mint a more-privileged replacement for itself (`read_only` < `propose` <
  `read_write`).

Manage your tokens under **My account → Personal access tokens** (open **My account** from your
name at the bottom of the sidebar), or via the
[Personal Access Tokens API](/api-reference#personal-access-tokens).

## See also

- [Core Concepts](/guide/concepts) — flags, environments, and roles.
- [Enterprise Setup](/enterprise-setup) — deploying Checkgate for a whole organization.
- [Terraform provider](/ecosystem/terraform) & [Kubernetes operator](/ecosystem/kubernetes) —
  manage flags as code under the same governance.
