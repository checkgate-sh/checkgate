# Requiring single sign-on

By default people may sign in with a password or with single sign-on. You can
**require** single sign-on for the whole workspace: then only your identity
provider lets people in, except **emergency administrators**, who keep their
password for when the provider is unavailable.

## Before you turn it on

**Access → Single sign-on → Require single sign-on** lists anything still missing.
Checkgate refuses to turn it on until:

1. An enabled provider is **verified**: an administrator completed a
   [test sign-in](./#test-sign-in) since its last change to issuer, client,
   identity or tenant settings.
2. At least one **emergency administrator** can sign in: an enabled
   administrator with a password and emergency access (Users → **More** →
   **Give emergency access**).
3. **You** can sign in afterwards: your account is linked to a verified
   provider, or you are an emergency administrator.

It also tells you how many people have no linked sign-in yet. Send them an
**invite** (Users → **More** → **Single sign-on invite**) before or after
turning it on.

## What changes when it is on

- **Password sign-in** is refused for everyone except emergency
  administrators ("This workspace requires single sign-on").
- **Open password sessions end** on every server at their next request,
  except those of emergency administrators. Single sign-on sessions continue.
  If that includes your own session, you are signed out and sign in with
  single sign-on.
- **Sessions from before 0.3.0** end too, except those of emergency
  administrators ([upgrade details](/operations/upgrading-to-0-3-0#sessions-and-tokens)).
- **Passwords** cannot be changed or used to confirm anything, except by
  emergency administrators.
- **Unlinking** the last sign-in method is refused.
- **Personal access tokens** get lifetime limits (below).

Turning it off restores password sign-in; tokens are no longer limited.

## Personal access tokens

While single sign-on is required:

- New tokens must expire within the **maximum** (90 days by default, 1–90).
  A token requested without an expiry gets the maximum.
- Tokens that existed before get the maximum counted **from when enforcement
  was turned on**: a token that never expired now expires after 90 days
  (renew it before then).
- A token unused for the **inactivity limit** (30 days by default) stops
  working.
- A token stops working once its owner has not **signed in through single
  sign-on** for the **sign-in limit** (30 days by default, 1–90). It is
  counted from the owner's last single sign-on sign-in, or from when this rule
  started applying if that is later, so no token stops working the moment
  you turn enforcement on or upgrade. Emergency administrators, who sign in
  with a password by design, are not subject to it. <Since v="0.3.0" />
- A token created by another token can never outlive it.
- Expired and inactive tokens fail closed (HTTP 401).
- **A token refused once stays refused.** Relaxing a limit, turning
  enforcement off, or the owner signing in again never makes it work again:
  Checkgate ends it for good the first time it is refused, and again for
  every token the policy refuses whenever you change the policy.
- [Service-account](/guide/service-accounts) tokens are not subject to these
  rules: they always expire within a year and are managed by administrators.

::: warning Turning someone off at the provider is not immediate
Checkgate does not hear from your provider when someone leaves. Their
personal access tokens keep working until they expire, go unused for the
inactivity limit, or reach the sign-in limit, and an open session lasts until
it expires (8 hours by default). **Disable the account in Checkgate** (Users)
to stop all of its sessions and tokens at once, or revoke their tokens (Users
→ access). Checkgate does not offer SCIM deprovisioning.
:::

## Emergency administrators

An emergency administrator may sign in with a password while single sign-on
is required. Give emergency access to one or two administrators, keep their
passwords in your break-glass process, and use those accounts only when
needed. Checkgate refuses to remove emergency access from, disable, or delete
the **last** usable emergency administrator while single sign-on is required.
It also refuses to turn off or delete the last verified provider, or change
what decides identity on it, while enforcement is on.

Giving emergency access needs a **second administrator's approval** (see
[Roles and permissions](/guide/roles-and-permissions)). In a workspace with a
single administrator, nobody can approve: use the one-time bootstrap (step 2
of [Recovering administrator access](#recovering-administrator-access)).
Requiring single sign-on needs a usable emergency administrator, so plan this
step first.

## Sensitive changes need a recent sign-in

Changing the policy, emergency access, invites, or provider settings needs a
dashboard session (personal access tokens cannot) with a password sign-in or
a confirmation in the last **15 minutes**. The dashboard asks you to confirm
with your password (emergency administrators) or at your provider.

## Provider outages and recovery

- **The provider is down:** people already signed in keep working until their
  session expires. Emergency administrators sign in with their password and
  can turn enforcement off if the outage lasts. Flag evaluation and SDKs are
  never affected.
- **Checkgate cannot reach the provider for more than 48 hours:** cached keys
  expire and sign-in with that provider fails until it is reachable (see
  [Outages](./#outages)).
- **Every emergency account is lost:** see
  [Recovering administrator access](#recovering-administrator-access).
- **Someone's identity changed at the provider** (for example the account was
  recreated): send them an invite. Redeeming it replaces the account's old
  identity at that provider and ends that identity's sessions.

## Invites

An invite is a single-use link, valid for 24 hours, shown once. Whoever opens
it signs in at a provider, and that identity is linked to the invited account
and signed in. The code stays in the link's fragment, so it never reaches
server logs. Creating an invite is audited with the administrator who created
it, and so is its use. An invite is as powerful as the account it is for:
send it only to that person, through a channel you trust.

## Multiple servers

The policy is one row in PostgreSQL. Turning enforcement on, changing
emergency access, disabling or deleting accounts, password sign-ins and
legacy-session conversions all lock that row first, so they are consistent
across every server.

## Recovering administrator access

Use the first step that works. Every step is recorded in the audit log.

1. **Another administrator can still sign in** (an emergency administrator
   signs in with their password while single sign-on is required). For a
   member, send a sign-in invite (Users → **More** → **Single sign-on
   invite**). For a workspace administrator or an emergency administrator,
   the invite works only after a second administrator approves it under
   **Access → Approvals**: someone who is neither the one who asked nor the
   account itself, and has been an administrator since at least a day before
   the request ([details](/guide/groups-and-provisioning#recovering-an-administrator-s-sign-in)).
2. **Only one administrator is enabled, so nobody can approve.** The server
   operator starts one server with `CHECKGATE_ADMIN_BOOTSTRAP=allow`. That
   administrator then adds a second administrator, gives emergency access, or
   reactivates an administrator, directly, from a dashboard session with a
   recent sign-in. The bootstrap works **once** per workspace: its first use,
   an approved administrator grant, or two enabled administrators use it up,
   and it stays used up even if only one administrator is left later (the
   server then logs "remove CHECKGATE_ADMIN_BOOTSTRAP now"). To allow it once
   more, the operator also sets `CHECKGATE_ADMIN_BOOTSTRAP_REARM` to a new
   value (any text, such as an incident number) and restarts. The re-arm is
   applied at startup, once per value, and is refused while two or more
   administrators are enabled; both outcomes are audited
   (`admin.admin_grant.bootstrap_rearm`, actor `operator`). Remove both
   variables once the second administrator exists.
3. **No administrator can sign in** (single sign-on is required and every
   emergency account is lost). The operator sets
   `CHECKGATE_SSO_RECOVERY=admin-password` on one server and restarts it. On
   that server, workspace administrators who have a password may sign in with
   it, for **one-hour** sessions. The server logs a warning at startup, and the
   start and every such sign-in are audited. Restore an emergency
   administrator or link your identity again from **My account**, then remove
   the variable. If only one administrator is left, continue with step 2.

If `CHECKGATE_SECRET_KEY` was lost or changed, enter the providers' client
secrets again (see [Rotating secrets](/self-hosting#rotating-secrets)).

## Rolling back to 0.2.1

See [Upgrading to 0.3.0](/operations/upgrading-to-0-3-0#rolling-back-to-0-2-1).
