---
title: Service accounts
description: "Give CI/CD pipelines, Terraform, the Kubernetes operator, the MCP server and backend automation their own identity and expiring, scoped tokens, instead of a person's personal access token."
---

# Service accounts

A service account is an identity for automation: a CI/CD pipeline, Terraform,
the Kubernetes operator, the MCP server, or one of your own backend jobs. It
is not a person. It has no email address or password, cannot sign in to the
dashboard, is never in a group, and keeps working when the person who set it
up leaves.

Workspace administrators manage service accounts under **Workspace → Service
accounts** (or `/api/service-accounts`).

## What a service account can do

A service account gets a role in each project you choose, like a member does:
**Viewer**, **Editor**, **Project admin**, or one of your custom roles. Its
permissions come only from those roles, and some are never given to a service
account, whatever the role:

| Never, for a service account | Why |
|---|---|
| Approve or reject change requests | Automation proposes; a person decides |
| Manage project members or group roles | No identity administration |
| Create or revoke SDK keys | It cannot mint credentials |
| Create or delete environments, change approval or protection | It cannot remove the controls that apply to it |
| Rename or delete the project | Nor delete what those controls protect |

Everything else follows the normal rules:

- In an environment that **requires approval**, its flag change becomes a
  change request that a person approves.
- In a **protected** environment, it needs a role with "Change flags and
  segments in protected environments".
- It sees only the projects it has a role in.
- It is never a workspace administrator, and cannot reach user, group,
  role, single sign-on, webhook or integration settings, or anyone's personal
  tokens or account settings.

The service account's page shows, for each project, what it can do and what
its role holds that it never gets.

## Tokens

A service account authenticates with tokens that start with `cgs_`:

- **Shown once.** Checkgate stores only a SHA-256 fingerprint. Copy the token
  into your secret store when you create it.
- **Always expire**, after 1 to 365 days. There is no token without an expiry.
- **Scoped** like personal access tokens: **Read only**, **Propose** (reads,
  and flag changes that someone must approve), or **Read and write**
  (everything its roles allow).
- **At most 10** live tokens per service account.
- **Created only by an administrator in the dashboard**, after a recent
  sign-in. No token can create another token: not a service-account token,
  and not an administrator's personal access token.
- **Last used** is recorded (at most every five minutes), so you can find
  tokens nobody uses.

Send it like any other token:

```bash
curl -H "Authorization: Bearer $CHECKGATE_TOKEN" \
  https://flags.example.com/api/environments/<environment-id>/flags
```

### Rotating a token

**Rotate** replaces a token with a new one of the same name and scope, shown
once. Choose when the old one ends: at once, after an hour, or after a day
(so a deployment can switch over). A token can be rotated once; to rotate
again, rotate the new one.

### Revoking, disabling, deleting

- **Revoke** ends a token now, on every server. Nothing brings it back.
- **Revoke all** ends every token of the service account.
- **Disable** stops the service account and revokes **every** token it has.
  **Enable** restores its project roles but no token: create new ones. Use
  disable when a token may have leaked.
- **Delete** removes the service account with its tokens and roles.

**What it left waiting is withdrawn.** <Since v="0.3.0" /> Disabling or
deleting a service account also rejects every change request it filed that
is still pending (reason: "Withdrawn: the service account was disabled"),
and cancels every scheduled change it set that has not run, in the same
step. A reviewer can therefore never approve, by mistake, a change that
automation filed before it was stopped, and nothing it scheduled runs if it
is enabled again. Approving a pending request whose requester is a disabled
service account is refused (`409`). Each withdrawn request and cancelled
schedule is a separate audit event. To keep a proposal, a person files it
again.

In an incident (a token may have leaked):

1. **Disable** the service account: every token stops at once, on every
   server, and its pending requests and schedules are withdrawn.
2. Review the [audit log](/guide/audit-log) for what it did: filter
   **Who → Service account**, or search its name.
3. Create a new token when the cause is fixed, then **Enable** it. Nothing
   from before comes back.

Revoking tokens alone (without disabling) keeps its pending requests: use it
for routine rotation, not for an incident.

Open streams (`/stream`) opened with its tokens close within seconds of any of
these, and of losing a project role.

Every change (creation, roles, tokens, disabling) is recorded in the
workspace audit log. Changes a service account makes are recorded under its
own name, never a person's.

## Moving automation from personal tokens

Personal access tokens keep working: nothing changes for existing
integrations until you switch them. To move one:

1. Create a service account named after the integration (`deploy-pipeline`,
   `terraform-prod`, `flag-operator`).
2. Give it the smallest role that works in each project it needs (often
   **Editor**, or a custom role with only the permissions it uses).
3. Create a token with the narrowest scope and a lifetime you will rotate
   within. Store it where the integration reads secrets.
4. Switch the integration to the new token, confirm it works (its **Last
   used** updates), then revoke the old personal access token.

| Integration | Where the token goes | Scope |
|---|---|---|
| CI/CD (GitHub Actions, GitLab, …) | A CI secret, read as `CHECKGATE_TOKEN` | Read and write, or Propose for pipelines that should only propose |
| CLI (`checkgate typegen`) | `CHECKGATE_TOKEN` | Read only |
| Terraform provider | `CHECKGATE_TOKEN` in the environment (keep it out of `.tf` files and state) | Read and write |
| Kubernetes operator | The Secret named by `spec.server.tokenSecretRef` | Read and write |
| MCP server | `CHECKGATE_TOKEN` | Propose (recommended) or Read only |
| Backend jobs | Your secret manager | As narrow as the job allows |

What differs from a person's token:

- A service account never approves or rejects, so an approval environment
  always needs a person to decide its change requests. A pipeline that
  approved other people's requests with someone's token must keep using a
  person's token for that step.
- A service account cannot create SDK keys, members or environments. Keep
  those steps with a person, or with an administrator's token.
- The MCP server reads its token's scope from `GET /api/tokens`; with a
  service-account token that list holds only the calling token, so it works
  the same.

Each of these integrations is tested in CI with a service-account token
against a real server: the Terraform provider (create, update, delete; an
approval environment ends the apply with "requires approval"; a role
without protected-environment writes is refused there), the Kubernetes
operator (its full approval workflow), the MCP server (it proposes and
withdraws, never approves) and the CLI (`typegen` within the project role,
refused for another project).

## When the server is rolled back

If you roll a 0.3.0 database back to 0.2.1 with the rollback script, every
service-account token is deleted (0.2.1 would refuse them anyway) and their
project roles are moved to `rollback_parked_service_account_grants`. After
upgrading again, give the roles back and create new tokens. A rollback never
brings back a revoked token or an old role.
