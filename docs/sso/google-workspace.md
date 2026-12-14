# Google Workspace

**Status: implemented preset, real-tenant validation pending.** The preset follows Google's
documentation and is tested against a simulated provider (the `hd` claim and
both issuer forms). Run a test sign-in before relying on it.

## 1. Create the OAuth client

Google Cloud console → APIs & Services:

- OAuth consent screen: **Internal** (only your Workspace users).
- Credentials → **Create credentials** → **OAuth client ID** → **Web
  application**. Authorized redirect URI: the callback URL Checkgate shows
  (`https://flags.example.com/api/auth/oidc/google/callback`).
- Copy the client ID and secret.

## 2. Add it in Checkgate

**Access → Single sign-on** → **Add a provider** → **Google Workspace**:

| Field | Value |
|---|---|
| Issuer URL | `https://accounts.google.com` (always) |
| Client ID / secret | from the OAuth client |
| Allowed Workspace domains | your primary domain, for example `acme.com` |

At least one domain is required. Checkgate accepts a Google account only if
its `hd` (hosted domain) claim is one of them: personal Gmail accounts and
other organizations are refused, whatever their email address says. Google's
ID tokens carry the issuer as `https://accounts.google.com` or
`accounts.google.com`; Checkgate accepts both, for Google only.

## Identity

People are identified by Google's `sub`, which never changes and is never
reused. The email address is display only.

## Limitations

- **Confirming it is you.** Google does not let an application require a new
  sign-in (no `prompt=login` or `max_age`). For linking, invites, test
  sign-ins and confirming sensitive changes, Checkgate shows Google's account
  chooser and asks for `auth_time`, but Google may reuse its own session. This
  is weaker than with the other providers: protect your Google session (for
  example with 2-Step Verification and short Workspace session lengths).
- No groups: Google ID tokens have no groups claim (groups need the Directory
  API, which Checkgate does not call).
- Suspending a Workspace user stops new sign-ins; an open Checkgate session
  lasts until it expires. Disable the account in Checkgate to end it at once.
