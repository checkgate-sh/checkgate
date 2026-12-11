#!/usr/bin/env bash
# Starts a throwaway Keycloak for the OpenID Connect tests (server/tests/oidc_keycloak.rs).
#
# HTTPS only on https://localhost:8443, with a certificate from a private CA
# generated here, so the tests also exercise OIDC_EXTRA_CA_FILE. Every
# credential in this directory is for tests only.
#
#   test/idp/keycloak/start.sh [OUT_DIR]   # prints the variables to export
#   docker rm -f cg-keycloak               # stop it
set -euo pipefail

# Keycloak 26.8.2, pinned by digest.
IMAGE="quay.io/keycloak/keycloak@sha256:b12c63c23040beff917078db3d32acfefae21383dc96362cd4b47dd7a9e3ec43"
HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:-${RUNNER_TEMP:-/tmp}/checkgate-keycloak}"
mkdir -p "$OUT"

openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=Checkgate test CA" \
  -keyout "$OUT/ca.key" -out "$OUT/ca.pem" >/dev/null 2>&1
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" \
  -keyout "$OUT/server.key" -out "$OUT/server.csr" >/dev/null 2>&1
printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n' > "$OUT/san.ext"
openssl x509 -req -in "$OUT/server.csr" -CA "$OUT/ca.pem" -CAkey "$OUT/ca.key" -CAcreateserial \
  -days 2 -extfile "$OUT/san.ext" -out "$OUT/server.crt" >/dev/null 2>&1
chmod 644 "$OUT/server.key" "$OUT/server.crt"

docker rm -f cg-keycloak >/dev/null 2>&1 || true
docker run -d --name cg-keycloak -p 8443:8443 \
  -e KC_BOOTSTRAP_ADMIN_USERNAME=admin -e KC_BOOTSTRAP_ADMIN_PASSWORD=admin-ci-password \
  -v "$OUT:/certs:ro" -v "$HERE/realm-checkgate.json:/opt/keycloak/data/import/realm-checkgate.json:ro" \
  "$IMAGE" start-dev --import-realm \
  --hostname=https://localhost:8443 --https-port=8443 --http-enabled=false \
  --https-certificate-file=/certs/server.crt --https-certificate-key-file=/certs/server.key >/dev/null

for _ in $(seq 1 90); do
  if curl -fsS --cacert "$OUT/ca.pem" https://localhost:8443/realms/checkgate/.well-known/openid-configuration >/dev/null 2>&1; then
    echo "export CHECKGATE_TEST_KEYCLOAK_URL=https://localhost:8443"
    echo "export CHECKGATE_TEST_KEYCLOAK_CA=$OUT/ca.pem"
    exit 0
  fi
  sleep 2
done
docker logs cg-keycloak | tail -40 >&2
echo "Keycloak did not become ready" >&2
exit 1
