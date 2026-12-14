---
title: Upgrading to 0.3.0
description: Upgrading a Checkgate server from 0.2.x to 0.3.0 — back up first, thirteen database migrations, sessions and roles change, Kubernetes operator action required, and how to roll back to 0.2.1.
---

# Upgrading to 0.3.0

0.3.0 adds single sign-on, roles and groups, service accounts, two-person administrator
approvals and a workspace audit log. The upgrade changes the database, how people stay signed
in and what "project admin" means. Read this page before you start; most installations need
about fifteen minutes and one short maintenance window.

## At a glance

| | |
|---|---|
| Database migrations | **13**, applied automatically when the first 0.3.0 server starts |
| Back up first | **Yes**. A rollback script exists, but a backup is the only complete undo |
| Mixed versions | Not recommended. Stop every 0.2.x server before starting 0.3.0 ([why](#before-you-upgrade)) |
| Required configuration | `SESSION_SECRET` of at least 32 bytes (shorter now stops the server). Everything else is optional |
| SDKs | The SDK protocol and evaluation engine are unchanged: 0.2.x SDKs keep working with a 0.3.0 server, so you can upgrade them later |
| Kubernetes operator | **Action required**: label token Secrets and list your servers ([details](#kubernetes-operator)) |
| Rollback to 0.2.1 | Supported with `scripts/rollback/v0.3.0-to-v0.2.1.sql` ([details](#rolling-back-to-0-2-1)) |

## Before you upgrade

1. **Decide pending change requests.** Requests made on 0.2.x record only an email address,
   which does not prove who made them. After the upgrade nobody can approve them and their
   authors cannot withdraw them; a reviewer can still reject them and an administrator can
   cancel them. Approve or reject them now.
2. **Check your administrators.** In 0.3.0, making someone a workspace administrator, giving
   emergency access or reactivating an administrator needs a **second administrator's
   approval**, and the approver must have been an administrator for **24 hours before the
   request was made**. Tenure starts at the upgrade for administrators created on 0.2.x, so a
   request made during the first day after the upgrade can never be approved (it lapses after
   seven days): make such requests after 24 hours. If you will need a new administrator soon,
   create them on 0.2.x before you upgrade. With only one administrator, see [Roles and administrators](#roles-and-administrators).
3. **Check `SESSION_SECRET`.** It must be at least 32 bytes. Generate a new one with
   `openssl rand -base64 48` if needed (changing it signs everybody out once).
4. **Back up the database** with the PostgreSQL client tools of your server's major version:

   ```bash
   pg_dump --format=custom --file=checkgate-before-0.3.0.dump "$DATABASE_URL"
   ```

   Keep the dump until you are sure you will not roll back.
5. **Stop every 0.2.x server.** The first 0.3.0 server migrates the database. A 0.2.x server
   still running against it does not honour signing out, ended sessions, disabled accounts or
   token revocation, keeps issuing 0.2.x cookies, writes nothing to the audit log and cannot
   create administrators (the database refuses unapproved grants). A 0.2.x server also refuses
   to start once the database has 0.3.0 migrations, so it cannot come back by accident. It also
   reads every custom role as viewer, which may read the audit log. SDKs keep evaluating flags
   from memory while the servers are down and reconnect on their own.

## Upgrade

Update the image tag (or binary) to 0.3.0 and start the servers. With Docker Compose, from your
deployment directory:

```bash
docker compose pull checkgate
docker compose up -d checkgate
```

The server applies the migrations before it accepts traffic. Start one server first and wait
until `/health/ready` answers `200`, then start the others.

Optional new settings, all off or empty by default:

| Variable | What it is for |
|---|---|
| `CHECKGATE_PUBLIC_URL`, `CHECKGATE_SECRET_KEY` | Needed before you turn on [single sign-on](/sso/). Use the same values on every server |
| `CHECKGATE_AUDIT_RETENTION_DAYS` | Fix the [audit log](#audit-log) retention for every server (default: keep forever) |
| `CHECKGATE_ADMIN_BOOTSTRAP=allow` | Let a lone administrator add a second one, **once** ([details](#roles-and-administrators)) |

The full list is in [Self-hosting](/self-hosting#environment-variables).

## Sessions and tokens

- **Sessions are now kept on the server** and can be ended: signing out, "Sign out everywhere",
  a password change and disabling an account end them on every server at once.
- **Existing 0.2.x sign-ins keep working for up to seven days**, each as a revocable server-side
  session, then people sign in again. Their expiry is never extended. Once you
  [require single sign-on](/sso/enforcement), they stop at once for everyone without emergency
  access.
- **Personal access tokens keep working** as before. Administrators can now list and revoke a
  person's tokens (Users), and disabling an account stops all of its tokens at once. A token
  created without an expiry never expires unless you [require single sign-on](/sso/enforcement),
  which adds a maximum age and an inactivity limit.
- **Automation should move to service accounts.** A personal access token acts as its person:
  it stops when they leave, and its changes are recorded under their name. To move a CI job,
  Terraform, the Kubernetes operator or an MCP client:
  1. Create a service account (**Access → Service accounts**) and give it the project role the
     job needs (Editor to change flags, Viewer to read them).
  2. Create a token for it (1–365 days) and store it in your CI secret store or Kubernetes
     Secret. Pass it in an environment variable (`CHECKGATE_TOKEN`), not on a command line.
  3. Run the job once with the new token, then revoke the old personal access token
     (**My account → Personal access tokens**).

  Service-account tokens start with `cgs_`. A service account can propose changes but never
  approve them. See [Service accounts](/guide/service-accounts).

## Roles and administrators

- **Project roles.** Members who were project `admin` in 0.2.x become **Editor**, which has
  exactly the rights 0.2.x gave an `admin`. 0.3.0 adds a real **Project admin** role (members,
  environments, SDK keys and the project) and custom roles: give them where you want them
  ([Roles and permissions](/guide/roles-and-permissions)).
- **Two-person administrator grants.** New administrators, emergency access and reactivating an
  administrator need the approval of a second administrator with 24 hours of tenure
  (**Access → Approvals**). Shortening audit retention needs one too.
- **Only one administrator?** Start one server with `CHECKGATE_ADMIN_BOOTSTRAP=allow` and make
  the change through that server (behind a load balancer, other servers answer
  `approver_required`), or set it on every server. The administrator may then add a second one
  directly from a dashboard session, **once**; the
  bootstrap is used up by that change, by any approved grant, or as soon as two administrators
  are enabled. Remove the variable afterwards. If you are later back to one administrator, the
  operator can re-arm the bootstrap once with `CHECKGATE_ADMIN_BOOTSTRAP_REARM` (audited). See
  [Recovering administrator access](/sso/enforcement#recovering-administrator-access).
- **Disabling an account** signs it out, stops its tokens and withdraws what it left waiting
  (its pending change requests, scheduled changes and administrator requests) and what was
  waiting for it (administrator grants and recovery requests for the account, and unused
  single sign-on invites to it). Re-enabling the account does not bring them back.

## Kubernetes operator

Upgrade the operator with the server. Two actions are required, otherwise `FeatureFlag`s stop
syncing:

1. **Label every token Secret** a `FeatureFlag` uses. The 0.3.0 operator reads only Secrets
   labelled `checkgate.sh/operator-token=true`:

   ```bash
   kubectl get featureflags -A -o jsonpath='{range .items[*]}{.metadata.namespace}{" "}{.spec.server.tokenSecretRef.namespace}{" "}{.spec.server.tokenSecretRef.name}{"\n"}{end}' \
     | while read ns secret_ns name; do
         [ -n "$name" ] || { name="$secret_ns"; secret_ns="$ns"; }   # no tokenSecretRef.namespace
         echo "$secret_ns $name"
       done | sort -u | while read ns name; do
         kubectl label --overwrite secret -n "$ns" "$name" checkgate.sh/operator-token=true
       done
   ```

   An unlabelled Secret makes its `FeatureFlag` `Ready=False` (reason `SecretNotLabelled`) and
   nothing is sent. `--require-token-label=false` keeps the 0.2.x behaviour for a transition.
2. **List the servers tokens may be sent to** with `--allowed-server-urls`, for example
   `--allowed-server-urls=https://flags.example.com`. The operator does not start without it;
   `--allow-any-server-url` keeps the 0.2.x behaviour (any server) for now.

Also re-apply the CRD and the ClusterRole (`config/rbac/role.yaml`) before starting the new
operator, and consider moving its token to a service account (above). Details:
[Kubernetes operator](/ecosystem/kubernetes).

## Audit log

0.3.0 records sign-ins, account and access changes, tokens, single sign-on, flag changes and
approvals in a workspace [audit log](/guide/audit-log). Events from before the upgrade are not
added; each flag's own history (Flag history) is kept as before.

- **Events are kept forever by default.** The table grows with every sign-in and change, so
  watch the database size and choose a retention period (30 days to 10 years) in
  **Workspace → Audit log**, or fix it for every server with `CHECKGATE_AUDIT_RETENTION_DAYS`.
  Shortening it needs a second administrator.
- **It is not tamper-proof**: anyone with write access to the database can change it. Export it
  regularly to storage you control if you need an independent copy.

## Rolling back to 0.2.1

Roll back only if 0.3.0 does not work for you. If you have not made changes you need to keep,
restoring the backup is simpler: stop every 0.3.0 server, restore the dump into a **new, empty**
database (restoring over the upgraded one fails, because the 0.3.0 tables refer to the old
ones), point `DATABASE_URL` at it and start 0.2.1:

```bash
createdb checkgate_restored          # with your usual connection options
pg_restore --no-owner --dbname "postgres://USER@HOST:5432/checkgate_restored" checkgate-before-0.3.0.dump
```

Otherwise, keep your data and run the rollback script:

1. Decide or cancel pending administrator and recovery requests under **Approvals**. They
   survive the rollback and, after a re-upgrade, are decided against the accounts' state at
   that time. Unused sign-in invites also survive; they expire 24 hours after they were created.
2. Stop every 0.3.0 server.
3. Set a **new** `SESSION_SECRET` for 0.2.1. 0.2.1 keeps sessions in the cookie only, so a new
   secret is the only way to refuse cookies that 0.3.0 had ended. Everybody signs in again.
4. Run the script, confirming the new secret:

   ```bash
   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 \
     -c "SET checkgate.session_secret_rotated = 'yes'" \
     -f scripts/rollback/v0.3.0-to-v0.2.1.sql
   ```

   The script stops, without changing anything, while an environment is protected or single
   sign-on is required, because 0.2.1 can enforce neither. Add
   `-c "SET checkgate.environment_protection_dropped = 'yes'"` and/or
   `-c "SET checkgate.sso_enforcement_dropped = 'yes'"` before `-f` to accept that.
5. Start the 0.2.1 servers.

What the rollback keeps and changes, so that 0.2.1 never gives anyone more than 0.3.0 did:

- **Disabled accounts** stay unable to sign in or use their tokens under 0.2.1.
- **Roles.** Project admins from before the upgrade get their 0.2.1 `admin` label back (an
  editor's rights). Members with a custom role become viewers, or are removed from the project
  if their role lacks `project.read` or `audit.read` (a 0.2.1 viewer has both); they are listed
  in `rollback_parked_project_members`.
- **Groups.** 0.2.1 reads direct project memberships only. Every group's project role is moved
  to `rollback_parked_group_grants`, and memberships that came from an identity provider are
  deleted (they return at the next sign-in after a re-upgrade).
- **Scheduled changes** that 0.3.0 was holding because the author may no longer change flags
  there (or only through a group), or because a change from before 0.3.0 has no recorded author
  in a protected environment, are moved to `rollback_parked_scheduled_changes`, not applied.
  Changes in environments that require approval stay: 0.2.1 holds them too.
- **Service accounts.** Every service-account token is deleted and their project roles are moved
  to `rollback_parked_service_account_grants`. Switch automation back to personal access tokens
  before rolling back.
- **Single sign-on.** 0.2.1 has none: people sign in with their passwords. Providers, linked
  identities and encrypted client secrets stay in the database, unused. If single sign-on was
  required, personal access token limits are kept: each token's maximum age is written into its
  expiry (which 0.2.1 enforces), and tokens already refused as unused expire at once.
- **Administrator approvals.** The database guard is dropped, so 0.2.1 can create
  administrators directly. Pending requests stay; after a re-upgrade they can only be approved
  if whoever asked is still an administrator.
- **Audit log.** Nothing is deleted. While 0.2.1 runs, nothing is added: there is a gap in the
  log for that period, and a re-upgrade does not fill it.

**Upgrading again** after a rollback: back up, stop the 0.2.1 servers and start 0.3.0 as above.
Roles come back from their 0.2.1 labels (an `admin` becomes Editor: give Project admin and custom
roles again). The `rollback_parked_*` tables are not restored automatically: give group and
service-account roles back from them, and create new service-account tokens. A rollback never
brings back a revoked token or an ended session. Administrators made on 0.2.1 start a new
24-hour tenure, and the one-time bootstrap stays used if it was used before.

## After the upgrade

- Sign in, open **Workspace → Audit log** and check that your sign-in is recorded.
- Check that SDKs are connected (**Insights → SDK health**).
- Run your automation once (CI, Terraform, operator) and check it in the audit log.
- Then continue with [single sign-on](/sso/), [roles](/guide/roles-and-permissions) and
  [service accounts](/guide/service-accounts) at your own pace.
