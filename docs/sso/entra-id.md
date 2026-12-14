# Microsoft Entra ID

**Status: implemented preset, real-tenant validation pending.** The preset follows Microsoft's
documentation and is tested against a simulated provider (tenant issuer,
`tid` and `oid`, group overage). Run a test sign-in before relying on it, and
tell us how it went.

## 1. Register the app in Entra ID

Entra admin center → App registrations → **New registration**:

- Supported account types: **this organizational directory only** (single
  tenant).
- Redirect URI: **Web**, the callback URL Checkgate shows
  (`https://flags.example.com/api/auth/oidc/entra/callback`).
- Certificates & secrets → **New client secret**; copy the value.
- Token configuration → **Add optional claim** → ID → **`auth_time`**.
  Checkgate needs it to confirm that someone signed in again when they link an
  account, confirm a sensitive change, use an invite or run a test sign-in.
  Without it those fail with "the identity provider did not say when you
  signed in".
- Optional: Token configuration → **Add groups claim**, or define app roles,
  for the claim preview.

## 2. Add it in Checkgate

**Access → Single sign-on** → **Add a provider** → **Microsoft Entra ID**:

| Field | Value |
|---|---|
| Issuer URL | `https://login.microsoftonline.com/<tenant ID>/v2.0` |
| Client ID | the Application (client) ID |
| Client secret | the secret's value |

The tenant ID is the Directory (tenant) ID on the app's Overview page.
Multi-tenant issuers (`common`, `organizations`, `consumers`) are refused:
they would let other organizations sign in. Checkgate only connects to
Entra ID on public addresses.

## Identity

People are identified by **tenant ID and object ID** (`tid:oid`), not by `sub`
(which differs per app registration) and never by email, UPN or
`preferred_username`. Every ID token must come from your tenant: a token from
another tenant is refused even if it is otherwise valid. Because `tid:oid` is
the same for every app registration in the tenant, you can move Checkgate to
a new app registration (new client ID) without anyone re-linking.

## Groups and roles

- `groups` (object IDs) and `roles` (app roles) are shown in the preview.
- Above 200 groups Entra ID leaves `groups` out and says so (group overage).
  Checkgate shows the list as **incomplete** and will never use a partial
  list. Prefer app roles, or groups assigned to the application.

## Limitations

- Disabling a user in Entra ID stops new sign-ins. An open Checkgate session
  lasts until it expires (8 hours by default). Disable the account in
  Checkgate to end it at once.
- National clouds other than `login.microsoftonline.us` are not accepted by
  the preset; use the generic preset there (without the tenant checks) only if
  you understand the difference.
