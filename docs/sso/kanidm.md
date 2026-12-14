# Kanidm

**Status: tested against a real provider in CI.** Checkgate's CI runs every change against a real Kanidm
1.12.3, configured with Kanidm's defaults: TLS with a private certificate
authority, the client-specific issuer, ES256 signatures, PKCE required, the
consent prompt on, strict redirect URLs, and accounts with a password and a
TOTP authenticator. The test covers sign-in, linking, group and custom claims,
key rotation and revocation, an outage and recovery, and requiring single
sign-on. Passkeys happen entirely at Kanidm and were not automated.

## 1. Create the client in Kanidm

```sh
kanidm system oauth2 create checkgate "Checkgate" https://flags.example.com
kanidm system oauth2 add-redirect-url checkgate https://flags.example.com/api/auth/oidc/kanidm/callback
kanidm system oauth2 enable-strict-redirect-url checkgate
kanidm system oauth2 update-scope-map checkgate checkgate_users openid profile email groups
kanidm system oauth2 show-basic-secret checkgate
```

Use the callback URL Checkgate shows for the provider (it ends in
`/api/auth/oidc/<short name>/callback`). Keep PKCE on (the default). Keep the
consent prompt if you like it: Checkgate does not need it off.

Optional: a custom claim for roles, shown in Checkgate's test sign-in preview:

```sh
kanidm system oauth2 update-claim-map checkgate checkgate_roles release_managers release-manager
```

## 2. Add it in Checkgate

**Access → Single sign-on** → **Add a provider** → **Kanidm**:

| Field | Value |
|---|---|
| Issuer URL | `https://<kanidm host>/oauth2/openid/checkgate` (Kanidm's issuer is specific to the client) |
| Client ID | `checkgate` |
| Client secret | the output of `show-basic-secret` |
| Roles claim (advanced) | `checkgate_roles`, if you created it |

Kanidm signs with **ES256**, which the preset allows. RS256 is only available
if you enable Kanidm's legacy crypto for the client (`warning-enable-legacy-crypto`);
Checkgate does not need it.

If Kanidm uses a private certificate authority, set `OIDC_EXTRA_CA_FILE` on
every Checkgate server to that CA's PEM file. Without it the connection test
reports a TLS failure and sign-in fails closed.

## 3. Test and turn it on

**Test connection**, then **Test sign-in**: you sign in at Kanidm (Kanidm asks
for your credentials again) and Checkgate shows your identity (your Kanidm
person UUID), your groups (`name@domain` and UUID forms) and roles. Then turn
the provider on.

## Identity and groups

- People are identified by Kanidm's `sub`, the person's UUID, scoped to this
  issuer. Renaming a person in Kanidm does not affect it.
- Kanidm sends `groups` when the `groups` scope is mapped. Checkgate shows
  them in the preview; they do not grant anything yet.

## Limitations

- Kanidm has no back-channel logout: removing someone from the scope-map
  group stops new sign-ins at once, but an open Checkgate session lasts until
  it expires (8 hours by default). Disable the account in Checkgate to end it
  immediately.
- Key rotation (`rotate-cryptographic-keys`) and revocation
  (`revoke-cryptographic-key`) are picked up automatically: an unknown key id
  triggers one refresh.
