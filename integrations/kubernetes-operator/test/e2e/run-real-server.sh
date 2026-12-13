#!/usr/bin/env bash
# Runs the operator's real-server test (TestRealServerApproval) against a
# freshly started Checkgate server: first-run setup, an operator user and a
# reviewer, approval required on the seeded environment.
#
#   SERVER_BIN    path to a built server binary (cargo build -p server)
#   DATABASE_URL  an empty PostgreSQL database
#   REDIS_URL     a Redis instance
#   PORT          optional, default 3197
set -euo pipefail

: "${SERVER_BIN:?set SERVER_BIN to the server binary}"
: "${DATABASE_URL:?set DATABASE_URL}"
: "${REDIS_URL:?set REDIS_URL}"
PORT="${PORT:-3197}"
BASE="http://127.0.0.1:$PORT"
HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
SETUP_TOKEN="op-e2e-setup-$(openssl rand -hex 16)"
PASSWORD="op-e2e-password-1"

SESSION_SECRET="op-e2e-secret-0123456789-0123456789-0123456789-0123456789" \
  SETUP_TOKEN="$SETUP_TOKEN" COOKIE_SECURE=false PORT="$PORT" \
  PUBLIC_DIR="$WORK/public" RUST_LOG=warn DATABASE_URL="$DATABASE_URL" REDIS_URL="$REDIS_URL" \
  "$SERVER_BIN" >"$WORK/server.log" 2>&1 &
SRV=$!
cleanup() {
  kill "$SRV" 2>/dev/null || true
  wait "$SRV" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT
mkdir -p "$WORK/public"

for _ in $(seq 1 60); do curl -sf "$BASE/health" >/dev/null && break; sleep 1; done
curl -sf "$BASE/health" >/dev/null || { cat "$WORK/server.log"; exit 1; }

# api METHOD PATH [BODY] [COOKIE_JAR] — prints the response body, fails on non-2xx.
api() {
  local jar="${4:-$WORK/admin.jar}"
  curl -sf -X "$1" "$BASE$2" -b "$jar" -c "$jar" \
    -H 'Content-Type: application/json' -H 'X-Checkgate-Request: true' \
    ${3:+--data "$3"}
}
json() { python3 -c "import json,sys; print(json.load(sys.stdin)$1)"; }

ENV_ID="$(curl -sf "$BASE/api/setup/key" -H "X-Checkgate-Setup-Token: $SETUP_TOKEN" | json "['environment_id']")"
curl -sf -X POST "$BASE/api/setup/complete" -c "$WORK/admin.jar" \
  -H 'Content-Type: application/json' -H 'X-Checkgate-Request: true' \
  -H "X-Checkgate-Setup-Token: $SETUP_TOKEN" \
  --data "{\"workspace_name\":\"Operator e2e\",\"project_name\":\"P\",\"name\":\"Reviewer\",\"email\":\"reviewer@op-e2e.test\",\"password\":\"$PASSWORD\"}" >/dev/null

PROJECT="$(api GET /api/projects | json "[0]['id']")"
api POST "/api/projects/$PROJECT/environments/$ENV_ID/require-approval" '{"require_approval":true}' >/dev/null

OP_ID="$(api POST /api/users "{\"name\":\"Operator\",\"email\":\"operator@op-e2e.test\",\"role\":\"viewer\",\"password\":\"$PASSWORD\"}" | json "['id']")"
api POST "/api/projects/$PROJECT/members" "{\"user_id\":$OP_ID,\"role\":\"editor\"}" >/dev/null
api POST /api/auth/login "{\"email\":\"operator@op-e2e.test\",\"password\":\"$PASSWORD\"}" "$WORK/op.jar" >/dev/null

REVIEWER_TOKEN="$(api POST /api/tokens '{"name":"reviewer","scope":"read_write"}' | json "['token']")"
OPERATOR_TOKEN="$(api POST /api/tokens '{"name":"operator","scope":"read_write"}' "$WORK/op.jar" | json "['token']")"
# A second token of the operator's user: requests made with it are not the
# operator's even though the server records the same requester.
OPERATOR_TOKEN_2="$(api POST /api/tokens '{"name":"same-account","scope":"read_write"}' "$WORK/op.jar" | json "['token']")"

# v0.3.0: the operator as a service account (an automation identity, not a
# person): an editor role in the project and two of its tokens. Its
# permissions are capped (it never approves); the reviewer is a person.
SA_ID="$(api POST /api/service-accounts '{"name":"k8s-operator","description":"operator e2e"}' | json "['id']")"
api PUT "/api/service-accounts/$SA_ID/projects/$PROJECT" '{"role":"editor"}' >/dev/null
SA_TOKEN="$(api POST "/api/service-accounts/$SA_ID/tokens" '{"name":"op","scope":"read_write","expires_in_days":1}' | json "['token']")"
SA_TOKEN_2="$(api POST "/api/service-accounts/$SA_ID/tokens" '{"name":"op-2","scope":"read_write","expires_in_days":1}' | json "['token']")"

cd "$HERE/../.."
# run_as LABEL OPERATOR_TOKEN OPERATOR_TOKEN_2
run_as() {
  echo "=== TestRealServerApproval: operator as $1 ==="
  CHECKGATE_E2E_URL="$BASE" CHECKGATE_E2E_ENV="$ENV_ID" \
    CHECKGATE_E2E_OPERATOR_TOKEN="$2" CHECKGATE_E2E_OPERATOR_TOKEN_2="$3" \
    CHECKGATE_E2E_REVIEWER_TOKEN="$REVIEWER_TOKEN" \
    go test -count=1 -run TestRealServerApproval -v ./internal/controller/ || {
      echo "=== server log ==="; cat "$WORK/server.log"; exit 1;
    }
}
run_as "a person's personal access tokens" "$OPERATOR_TOKEN" "$OPERATOR_TOKEN_2"
run_as "a service account's tokens" "$SA_TOKEN" "$SA_TOKEN_2"

# The service account never approves, even through the API directly.
PENDING="$(curl -sf "$BASE/api/environments/$ENV_ID/change-requests?status=pending" -H "Authorization: Bearer $REVIEWER_TOKEN" | json "")"
STATUS="$(curl -s -o /dev/null -w '%{http_code}' -X POST "$BASE/api/environments/$ENV_ID/change-requests/999999/approve" \
  -H "Authorization: Bearer $SA_TOKEN" -H 'Content-Type: application/json' --data '{}')"
[ "$STATUS" = 403 ] || { echo "service token approve: HTTP $STATUS (want 403)"; exit 1; }
echo "service account cannot approve (403); pending after both runs: $PENDING"
