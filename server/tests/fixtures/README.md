# Test fixtures

`oidc_test_rsa2048.pk8` is a 2048-bit RSA private key (PKCS#8 DER) generated
for the OpenID Connect tests only. The in-process mock identity provider and
the `identity::jose` unit tests sign ID tokens with it. It protects nothing
and must never be used outside tests.
