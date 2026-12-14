# Keycloak

**Status: tested against a real provider in CI.** Checkgate's CI runs every change against a real Keycloak
26.8.2 over HTTPS with a private certificate authority: sign-in, linking, the
RFC 9207 `iss` parameter, PKCE, group and realm-role claims in the test
sign-in preview, key rotation, replayed callbacks, and failing closed without
the CA.

## 1. Create the client in Keycloak

In your realm → Clients → **Create client**:

- Client type **OpenID Connect**, client ID `checkgate`.
- **Client authentication** on (confidential), **Standard flow** only.
- **Valid redirect URIs**: the callback URL Checkgate shows
  (`https://flags.example.com/api/auth/oidc/keycloak/callback`).
- Advanced → **Proof Key for Code Exchange Code Challenge Method**: `S256`.
- Credentials → copy the **Client secret**.

Optional, for the claim preview:

- Client scopes → `checkgate-dedicated` → **Add mapper** → *Group Membership*,
  token claim name `groups`, *Add to ID token* on.
- A *User Realm Role* mapper with token claim name `realm_access.roles`,
  *Add to ID token* on (Keycloak puts realm roles only in the access token by
  default).

## 2. Add it in Checkgate

**Access → Single sign-on** → **Add a provider** → **Keycloak**:

| Field | Value |
|---|---|
| Issuer URL | `https://<keycloak host>/realms/<realm>` (`/auth/realms/<realm>` on old versions) |
| Client ID | `checkgate` |
| Client secret | from Credentials |

Set `OIDC_EXTRA_CA_FILE` if Keycloak uses a private certificate authority.
Set `KC_HOSTNAME` in Keycloak so the issuer it reports matches the URL
Checkgate uses; otherwise the connection test reports an issuer mismatch.

## 3. Test and turn it on

**Test connection** (it also reports that Keycloak sends the RFC 9207 `iss`
parameter, which Checkgate then requires), **Test sign-in**, then turn it on.

## Limitations

- Disabling a user in Keycloak stops new sign-ins; an open Checkgate session
  lasts until it expires. Disable the account in Checkgate to end it at once.
- Group and role claims are shown in the preview and not used for access yet.
