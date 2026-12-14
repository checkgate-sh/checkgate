#!/usr/bin/env bash
# Starts a throwaway Kanidm 1.12.3 for the OpenID Connect tests
# (server/tests/oidc_kanidm.rs), with docker compose.
#
# - TLS only (Kanidm refuses plain HTTP) on https://localhost:8444, with a
#   certificate from a private CA generated here: the tests also exercise
#   OIDC_EXTRA_CA_FILE.
# - An OAuth2 confidential client "checkgate" with Kanidm's defaults kept:
#   per-client issuer, ES256 signing, PKCE required, consent prompt on,
#   strict redirect URL. Scope map openid/profile/email/groups for group
#   cg_users; custom claim checkgate_roles=release-manager for cg_release.
# - Two persons, alice and bob, each with a password and a TOTP
#   authenticator (Kanidm requires multi-factor authentication by default).
#
# Every credential here is for tests only.
#
#   test/idp/kanidm/start.sh [OUT_DIR]     # prints the variables to export
#   docker compose -f test/idp/kanidm/compose.yml down -v   # stop and clean up
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:-${RUNNER_TEMP:-/tmp}/checkgate-kanidm}"
mkdir -p "$OUT/certs" "$OUT/home"
chmod 777 "$OUT/home"
export KANIDM_CERTS="$OUT/certs" KANIDM_HOME="$OUT/home"
C="$OUT/certs"

# Private CA and a P-256 server certificate for localhost.
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=Checkgate Kanidm test CA" \
  -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" \
  -keyout "$C/ca.key" -out "$C/ca.pem" >/dev/null 2>&1
openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -subj "/CN=localhost" \
  -keyout "$C/key.pem" -out "$C/server.csr" >/dev/null 2>&1
printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=serverAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n' > "$C/san.ext"
openssl x509 -req -in "$C/server.csr" -CA "$C/ca.pem" -CAkey "$C/ca.key" -CAcreateserial \
  -days 2 -extfile "$C/san.ext" -out "$C/server.crt" >/dev/null 2>&1
cat "$C/server.crt" "$C/ca.pem" > "$C/chain.pem"
chmod 644 "$C"/*.pem "$C"/*.crt
rm -f "$C/ca.key"

compose() { docker compose -f "$HERE/compose.yml" "$@"; }
compose down -v >/dev/null 2>&1 || true
compose up -d kanidm >/dev/null 2>&1

for _ in $(seq 1 60); do
  if curl -fsS --cacert "$C/ca.pem" https://localhost:8444/status >/dev/null 2>&1; then
    break
  fi
  sleep 1
done
curl -fsS --cacert "$C/ca.pem" https://localhost:8444/status >/dev/null

ADMIN_PW="$(docker exec cg-kanidm kanidmd recover-account idm_admin 2>&1 \
  | sed -n 's/.*new_password: "\([^"]*\)".*/\1/p' | tail -1)"
[ -n "$ADMIN_PW" ] || { echo "could not recover idm_admin" >&2; exit 1; }
kcli() { compose run --rm -T -e KANIDM_PASSWORD="$ADMIN_PW" tools kanidm "$@" >/dev/null; }
kout() { compose run --rm -T tools kanidm "$@"; }
kcli login -D idm_admin

kcli group create cg_users
kcli group create cg_release
for who in alice bob; do
  kcli person create "$who" "$who example"
  kcli person update "$who" --mail "$who@kanidm.test"
  kcli group add-members cg_users "$who"
done
kcli group add-members cg_release alice

kcli system oauth2 create checkgate "Checkgate" https://checkgate.test
kcli system oauth2 add-redirect-url checkgate https://checkgate.test/api/auth/oidc/kanidm/callback
kcli system oauth2 enable-strict-redirect-url checkgate
kcli system oauth2 update-scope-map checkgate cg_users openid profile email groups
kcli system oauth2 update-claim-map checkgate checkgate_roles cg_release release-manager
SECRET="$(kout system oauth2 show-basic-secret checkgate | tail -1 | tr -d '\r')"

# Kanidm checks password quality (zxcvbn): long, mixed, test-only.
# (No user name inside: zxcvbn refuses that.)
kanidm_password() {
  case "$1" in
    alice) printf 'Vq7#Lm2!xR9-ciTest-k4w' ;;
    *) printf 'Wp3%%Hn8!yS6-ciTest-j5z' ;;
  esac
}
enrol() {
  local reset
  reset="$(kout person credential create-reset-token "$1" | grep -o 'use-reset-token [a-z0-9-]*' | cut -d' ' -f2)"
  python3 -I "$HERE/provision.py" https://localhost:8444 "$C/ca.pem" "$reset" "$(kanidm_password "$1")"
}
ALICE_TOTP="$(enrol alice)"
BOB_TOTP="$(enrol bob)"

echo "export CHECKGATE_TEST_KANIDM_URL=https://localhost:8444"
echo "export CHECKGATE_TEST_KANIDM_CA=$C/ca.pem"
echo "export CHECKGATE_TEST_KANIDM_SECRET=$SECRET"
echo "export CHECKGATE_TEST_KANIDM_ALICE_TOTP=$ALICE_TOTP"
echo "export CHECKGATE_TEST_KANIDM_BOB_TOTP=$BOB_TOTP"
echo "export CHECKGATE_TEST_KANIDM_ALICE_PASSWORD=$(kanidm_password alice)"
echo "export CHECKGATE_TEST_KANIDM_BOB_PASSWORD=$(kanidm_password bob)"
echo "export CHECKGATE_TEST_KANIDM_ADMIN_PASSWORD=$ADMIN_PW"
echo "export CHECKGATE_TEST_KANIDM_DIR=$OUT"
