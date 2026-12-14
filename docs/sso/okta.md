# Okta

**Status: implemented preset, real-tenant validation pending.** The preset follows Okta's
documentation and is tested against a simulated provider (custom
authorization server, `/userinfo`, groups). Run a test sign-in before relying
on it.

## 1. Create the app in Okta

Admin console → Applications → **Create App Integration** → **OIDC**, **Web
Application**:

- Sign-in redirect URI: the callback URL Checkgate shows
  (`https://flags.example.com/api/auth/oidc/okta/callback`).
- Grant type: Authorization Code. Under Client Credentials, require **PKCE**.
- Assign the people or groups who may sign in.
- Copy the client ID and secret.
- Optional: Sign On → OpenID Connect ID Token → **Groups claim filter**, for
  the claim preview.

## 2. Add it in Checkgate

**Access → Single sign-on** → **Add a provider** → **Okta**:

| Field | Value |
|---|---|
| Issuer URL | `https://<your Okta domain>` (org authorization server), or `https://<your Okta domain>/oauth2/<server ID>` (custom, including `default`) |
| Client ID / secret | from the app |

Use the issuer exactly as Okta shows it, without a trailing slash. Okta
custom URL domains work. Checkgate only connects to Okta on public addresses.

## Identity

People are identified by Okta's `sub` (the Okta user ID), scoped to the issuer.
An org authorization server and a custom one are different issuers: switching
between them is a new provider, and people link again.

Okta may send "thin" ID tokens without profile claims; the preset reads the
display name and email from `/userinfo` (whose `sub` must match). They are
for display only.

## Limitations

- Deactivating a user in Okta does not end their existing sessions in apps:
  their Checkgate session lasts until it expires. Disable the account in
  Checkgate to end it at once.
- Okta fails a sign-in when more than 100 groups match the groups claim
  filter; keep the filter narrow.
