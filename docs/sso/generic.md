# Other OpenID Connect providers

**Status: protocol-tested.** The **OpenID Connect** preset is for providers
that follow OpenID Connect Core and Discovery. Checkgate tests that standard
behaviour; specific vendors (Authentik, ZITADEL, Rauthy, Auth0 and others)
are not tested. Run a test sign-in first.

Requirements on the provider:

- The authorization code flow for a confidential client
  (`client_secret_basic` or `client_secret_post`).
- PKCE with S256.
- Asymmetrically signed ID tokens: RS256/384/512, PS256/384/512, ES256/384 or
  EdDSA (Ed25519). Unsigned and HS256 tokens are always refused.
- A discovery document at `<issuer>/.well-known/openid-configuration` whose
  `issuer` equals the issuer you enter, character for character.
- A stable `sub` for each person.
- For linking, invites, test sign-ins and confirming sensitive changes:
  support for `prompt=login` and `max_age=0`, and an `auth_time` claim.

Optional settings (Advanced): which algorithms to accept, the client
authentication method, and the claims to show as groups and roles in the
preview (a claim name or a dotted path such as `realm_access.roles`).
