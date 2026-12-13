#!/usr/bin/env bash
# Service-account tokens (v0.3.0) in the integrations that have no live job
# of their own, against one freshly started Checkgate server:
#
#   - the Terraform provider's Configure/Create/Read/Update/Delete
#     (TestRealServerServiceToken): an editor service account in an open, an
#     approval-required and (with a narrower custom role) a protected
#     environment;
#   - the CLI's typegen (cli/test/real-server.test.js): a viewer service
#     account reads its project's flags and is refused another project's.
#
# The Kubernetes operator (integrations/kubernetes-operator/test/e2e) and the
# MCP server (integrations/mcp-server/test/e2e.test.js) run their own
# service-account scenarios.
#
#   SERVER_BIN    path to a built server binary (cargo build -p server)
#   DATABASE_URL  an empty PostgreSQL database
#   REDIS_URL     a Redis instance
#   PORT          optional, default 3198
set -euo pipefail

: "${SERVER_BIN:?set SERVER_BIN to the server binary}"
: "${DATABASE_URL:?set DATABASE_URL}"
: "${REDIS_URL:?set REDIS_URL}"
PORT="${PORT:-3198}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BASE="http://127.0.0.1:$PORT"
WORK="$(mktemp -d)"
SETUP_TOKEN="tf-e2e-setup-$(openssl rand -hex 16)"
PASSWORD="tf-e2e-password-1"

SESSION_SECRET="tf-e2e-secret-0123456789-0123456789-0123456789-0123456789" \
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

# api METHOD PATH [BODY] — the administrator's session; prints the body, fails on non-2xx.
api() {
  curl -sf -X "$1" "$BASE$2" -b "$WORK/admin.jar" -c "$WORK/admin.jar" \
    -H 'Content-Type: application/json' -H 'X-Checkgate-Request: true' \
    ${3:+--data "$3"}
}
json() { python3 -c "import json,sys; print(json.load(sys.stdin)$1)"; }

APPROVAL_ENV="$(curl -sf "$BASE/api/setup/key" -H "X-Checkgate-Setup-Token: $SETUP_TOKEN" | json "['environment_id']")"
curl -sf -X POST "$BASE/api/setup/complete" -c "$WORK/admin.jar" \
  -H 'Content-Type: application/json' -H 'X-Checkgate-Request: true' \
  -H "X-Checkgate-Setup-Token: $SETUP_TOKEN" \
  --data "{\"workspace_name\":\"Terraform e2e\",\"project_name\":\"P\",\"name\":\"Admin\",\"email\":\"admin@tf-e2e.test\",\"password\":\"$PASSWORD\"}" >/dev/null

PROJECT="$(api GET /api/projects | json "[0]['id']")"
api POST "/api/projects/$PROJECT/environments/$APPROVAL_ENV/require-approval" '{"require_approval":true}' >/dev/null
OPEN_ENV="$(api POST "/api/projects/$PROJECT/environments" '{"name":"Open","slug":"tf-open"}' | json "['id']")"
PROTECTED_ENV="$(api POST "/api/projects/$PROJECT/environments" '{"name":"Protected","slug":"tf-protected"}' | json "['id']")"
api POST "/api/projects/$PROJECT/environments/$PROTECTED_ENV/protected" '{"protected":true}' >/dev/null

SA_ID="$(api POST /api/service-accounts '{"name":"terraform","description":"Terraform e2e"}' | json "['id']")"
api PUT "/api/service-accounts/$SA_ID/projects/$PROJECT" '{"role":"editor"}' >/dev/null
SA_TOKEN="$(api POST "/api/service-accounts/$SA_ID/tokens" '{"name":"tf","scope":"read_write","expires_in_days":1}' | json "['token']")"

# A second service account whose custom role writes flags but not in
# protected environments.
ROLE_ID="$(api POST /api/roles '{"name":"Flags, unprotected only","permissions":["project.read","flag.write"]}' | json "['id']")"
SA2_ID="$(api POST /api/service-accounts '{"name":"terraform-limited","description":"Terraform e2e"}' | json "['id']")"
api PUT "/api/service-accounts/$SA2_ID/projects/$PROJECT" "{\"role_id\":$ROLE_ID}" >/dev/null
LIMITED_TOKEN="$(api POST "/api/service-accounts/$SA2_ID/tokens" '{"name":"tf","scope":"read_write","expires_in_days":1}' | json "['token']")"

echo "=== Terraform provider as a service account ==="
cd "$ROOT/integrations/terraform-provider-checkgate"
CHECKGATE_E2E_URL="$BASE" CHECKGATE_TOKEN="$SA_TOKEN" CHECKGATE_E2E_ENV="$OPEN_ENV" \
  CHECKGATE_E2E_APPROVAL_ENV="$APPROVAL_ENV" CHECKGATE_E2E_PROTECTED_ENV="$PROTECTED_ENV" \
  CHECKGATE_E2E_LIMITED_TOKEN="$LIMITED_TOKEN" \
  go test -count=1 -run TestRealServerServiceToken -v ./internal/provider/ || {
    echo "=== server log ==="; cat "$WORK/server.log"; exit 1;
  }

# Every change it made is attributed to the service account.
api GET "/api/audit/events?actor_type=service&category=flags&limit=200" | python3 -c "
import json, sys
events = json.load(sys.stdin)['events']
assert events, 'no audit events by the service account'
assert all(e['actor']['id'] in ($SA_ID, $SA2_ID) and e['actor']['auth_method'] == 'service_token' for e in events), events
print(f'{len(events)} flag events attributed to the service account')
"

echo "=== CLI typegen as a service account ==="
CLI_SA_ID="$(api POST /api/service-accounts '{"name":"codegen","description":"CLI e2e"}' | json "['id']")"
api PUT "/api/service-accounts/$CLI_SA_ID/projects/$PROJECT" '{"role":"viewer"}' >/dev/null
CLI_TOKEN="$(api POST "/api/service-accounts/$CLI_SA_ID/tokens" '{"name":"ci","scope":"read_only","expires_in_days":1}' | json "['token']")"
api POST "/api/environments/$OPEN_ENV/flags" '{"key":"cli-sa-flag","is_enabled":false,"rollout_percentage":0,"rules":[]}' >/dev/null
OTHER_PROJECT="$(api POST /api/projects '{"name":"Elsewhere"}' | json "['id']")"
OTHER_ENV="$(api POST "/api/projects/$OTHER_PROJECT/environments" '{"name":"Else","slug":"else"}' | json "['id']")"
cd "$ROOT/cli"
CHECKGATE_E2E_URL="$BASE" CHECKGATE_E2E_SERVICE_TOKEN="$CLI_TOKEN" CHECKGATE_E2E_ENV="$OPEN_ENV" \
  CHECKGATE_E2E_FLAG=cli-sa-flag CHECKGATE_E2E_OTHER_ENV="$OTHER_ENV" \
  node --test test/real-server.test.js || { echo "=== server log ==="; cat "$WORK/server.log"; exit 1; }
