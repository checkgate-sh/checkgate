# Single sign-on

People can sign in to the Checkgate dashboard with your organization's
OpenID Connect provider. Password sign-in keeps working unless you
[require single sign-on](./enforcement).

## Providers

Checkgate has one OpenID Connect engine. A **preset** adds the rules each provider
needs: the shape of its issuer, its signing algorithms, how a person is
identified, and tenant or domain restrictions.

| Provider | Preset | How Checkgate tested it |
|---|---|---|
| [Kanidm](./kanidm) | `kanidm` | **Tested against a real provider in CI** (Kanidm 1.12.3): TLS with a private CA, ES256, PKCE, consent, password + TOTP |
| [Keycloak](./keycloak) | `keycloak` | **Tested against a real provider in CI** (Keycloak 26.8.2): realm issuer, RFC 9207, group and role claims, key rotation |
| [Microsoft Entra ID](./entra-id) | `entra` | **Implemented preset, real-tenant validation pending.** Built from Microsoft's documentation and tested against a simulated provider |
| [Okta](./okta) | `okta` | **Implemented preset, real-tenant validation pending.** Built from Okta's documentation and tested against a simulated provider |
| [Google Workspace](./google-workspace) | `google` | **Implemented preset, real-tenant validation pending.** Built from Google's documentation and tested against a simulated provider |
| [Other providers](./generic) | `generic` | **Protocol-tested** (standard OpenID Connect). Specific vendors, such as Authentik, ZITADEL, Rauthy and Auth0, are not tested |

"Real-tenant validation pending" means Checkgate has not signed in to a real
tenant of that provider. For any provider without a real-provider test, run a
[test sign-in](#test-sign-in) before you rely on it.

## Before you start

Set these on every Checkgate server:

- `CHECKGATE_PUBLIC_URL`: the address people use to open Checkgate, for
  example `https://flags.example.com`. Callback URLs are built from it.
- `CHECKGATE_SECRET_KEY` (32 random bytes, base64: `openssl rand -base64 32`)
  if Checkgate stores the client secret. To keep the secret out of the
  database, set `CHECKGATE_OIDC_<SHORT_NAME>_CLIENT_SECRET` (or `…_FILE`)
  **and** `CHECKGATE_OIDC_<SHORT_NAME>_ISSUER` instead; the secret is only
  ever sent to that issuer.
- `OIDC_EXTRA_CA_FILE` if the provider uses a certificate from a private
  certificate authority (common for self-hosted Kanidm and Keycloak).

## Set up a provider

In **Access → Single sign-on** (workspace administrators):

1. **Add a provider** and choose its card. The form asks only for what that
   provider needs and explains where to find it.
2. Register the **callback URL** shown (copy button) at the provider, as a
   confidential client with the authorization code flow.
3. **Test connection**: Checkgate fetches the provider's metadata and keys and
   reports each check in plain words.
4. <span id="test-sign-in"></span>**Test sign-in**: you sign in at the provider yourself. Checkgate
   shows what it received, mapped: the identity it would use, the tenant or
   domain, and any groups and roles. Nothing is linked and nobody is signed
   in. A provider is **verified** after a test sign-in since its last change;
   [requiring single sign-on](./enforcement) needs a verified provider.
5. Turn the provider on.

Creating, changing or deleting a provider needs a sign-in (or a confirmation
with your password or provider) from the last 15 minutes in the dashboard.
Personal access tokens cannot change single sign-on settings.

## How people get access

A provider identity signs in only after it is **linked** to a Checkgate
account, or, if you turn it on, gets a new account at its first sign-in
([accounts at first sign-in](/guide/groups-and-provisioning#accounts-at-first-sign-in)).
Checkgate never links accounts by email address.

- **From My account → Single sign-on**: the person confirms it is them
  (a recent sign-in, their password, or their provider) and signs in at the
  provider, which is asked to authenticate them again.
- **With an invite** (Users → **More** → **Single sign-on invite**): a single-use link, valid for 24
  hours, shown once. Whoever opens it signs in at a provider and that identity
  is linked to the account. Send it through a channel you trust. Invites are
  how people get access when single sign-on is required and they have no
  password session. For an administrator, the administrator who asks holds
  the link, and it works only after another administrator approves; the
  approver never sees it
  ([recovery](/guide/groups-and-provisioning#recovering-an-administrator-s-sign-in)).

Unlinking an identity ends the sessions it started.

## What Checkgate checks

Every sign-in: the authorization code flow with PKCE (S256), `state` bound to
the browser, `nonce`, the issuer (exactly, or Google's documented second
form), a single audience equal to the client ID, `azp`, `iat`, `nbf` and
`exp`, the signature against the provider's published keys (asymmetric
algorithms only), the RFC 9207 `iss` parameter when the provider advertises
it, and the preset's rules (Entra ID tenant, Google Workspace domain). If an
administrator changes what decides identity while someone is signing in, that
sign-in ends.

A person is identified by the provider's issuer and subject (`sub`), or by
tenant and object ID for Entra ID. The email address is shown, never used.

Groups and roles are read and validated for the test sign-in preview and, when
you map them, put people in Checkgate groups at every sign-in. Missing or
incomplete claims give no group access at all. See
[Groups and provisioning](/guide/groups-and-provisioning).

## Sessions and leaving the organization

SSO sessions last `SSO_SESSION_MAX_AGE_MINUTES` (8 hours by default).

::: warning Deactivating someone at your provider is not immediate
Providers do not tell Checkgate when they disable someone. Their open session
lasts until it expires. If single sign-on is **not required**, their personal
access tokens keep working until they expire, and a token created without an
expiry never does. If it **is** required, tokens also stop after the
inactivity and sign-in limits ([details](./enforcement#personal-access-tokens)).
Their group access from the provider ends within the group grant period (24
hours by default; see [Groups and provisioning](/guide/groups-and-provisioning#groups-from-your-identity-provider)).
To remove access at once, **disable the account in Checkgate** (Users). This
is not SCIM provisioning.
:::

Turning a provider off or deleting it signs out everyone who signed in with it.

## Network behaviour

With no provider configured, Checkgate makes no requests to identity
providers. Otherwise:

- Metadata and keys are fetched when needed (no background polling) and
  cached. Keys follow `Cache-Control` between 5 minutes and 24 hours; an
  unknown signing key triggers at most one refresh every 5 minutes. Cached
  metadata and keys are used through an outage, but never more than 48 hours
  after the last successful fetch (see [below](#outages)).
- Every request goes to an `https` address that passes the same destination
  checks as webhooks. Link-local addresses (`169.254.0.0/16`, `fe80::/10`,
  including the common cloud metadata address `169.254.169.254`) and AWS's
  `fd00:ec2::254` are always refused; other providers' metadata addresses on
  private ranges (such as `100.100.100.200`) only when private issuers are. Private networks are allowed for private issuers unless
  `OIDC_ALLOW_PRIVATE_ISSUERS=false`.
- A **public** issuer's token, key and user-info endpoints must also be
  public. A discovery document cannot send Checkgate into your private
  network. If a public issuer legitimately uses private endpoints, list it in
  `OIDC_PRIVATE_ENDPOINT_ISSUERS` (comma-separated, exact issuers).
  Microsoft Entra ID, Okta and Google are always public.
- No redirects are followed; `HTTP(S)_PROXY` is ignored (only
  `OIDC_HTTPS_PROXY` is used, and then the proxy must enforce its own
  destination rules). Each request has 5 seconds and 64 KiB; a whole sign-in
  ends within 10 seconds.

## Outages

A provider outage affects only new sign-ins with that provider. Flag
evaluation, the SDK stream and snapshot, and other providers are not
affected, and password sign-in keeps working (for emergency administrators
when single sign-on is required).

**Why 48 hours of cached keys.** During an outage, Checkgate keeps using the
last metadata and keys it fetched, so short provider incidents do not lock
people out. It stops after 48 hours: a key the provider revoked during a
longer outage must not stay trusted indefinitely. If an outage lasts longer,
sign-in with that provider fails until it is reachable again; use an
emergency administrator account meanwhile.

## Rolling back to 0.2.1

0.2.1 has no single sign-on. See [Upgrading to 0.3.0](/operations/upgrading-to-0-3-0#rolling-back-to-0-2-1).
