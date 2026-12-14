#!/usr/bin/env bash
# Terraform CLI acceptance (v0.3.0 M9): the real `terraform` binary drives the
# provider built from this tree against a freshly started Checkgate server,
# authenticated with a service-account token:
#
#   init → validate → plan (changes) → apply → plan (no changes)
#   → out-of-band change → refresh (apply -refresh-only) sees it
#   → plan (drift) → apply restores it → destroy → nothing left.
#
# This is different from the provider's CRUD tests (TestRealServer*, run by
# scripts/service-token-e2e.sh), which call the provider's Go functions
# without Terraform.
#
# The provider is not on the Terraform Registry: it is installed from a
# filesystem mirror through a CLI configuration file, so `terraform init`
# runs as it would for a user and downloads nothing for checkgate.
#
#   SERVER_BIN    path to a built server binary (cargo build -p server)
#   DATABASE_URL  an empty PostgreSQL database
#   REDIS_URL     a Redis instance
#   PORT          optional, default 3197
#   terraform and go on PATH
set -euo pipefail

: "${SERVER_BIN:?set SERVER_BIN to the server binary}"
: "${DATABASE_URL:?set DATABASE_URL}"
: "${REDIS_URL:?set REDIS_URL}"
PORT="${PORT:-3197}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BASE="http://127.0.0.1:$PORT"
WORK="$(mktemp -d)"
SETUP_TOKEN="tf-cli-setup-$(openssl rand -hex 16)"
PASSWORD="tf-cli-password-1"
PROVIDER_VERSION="0.0.1"

terraform version

SESSION_SECRET="tf-cli-secret-0123456789-0123456789-0123456789-0123456789" \
  SETUP_TOKEN="$SETUP_TOKEN" COOKIE_SECURE=false PORT="$PORT" \
  PUBLIC_DIR="$WORK/public" RUST_LOG=warn DATABASE_URL="$DATABASE_URL" REDIS_URL="$REDIS_URL" \
  "$SERVER_BIN" >"$WORK/server.log" 2>&1 &
SRV=$!
fail() {
  echo "FAIL: $*" >&2
  echo "=== server log ===" >&2
  cat "$WORK/server.log" >&2
  exit 1
}
cleanup() {
  kill "$SRV" 2>/dev/null || true
  wait "$SRV" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT
mkdir -p "$WORK/public"

for _ in $(seq 1 60); do curl -sf "$BASE/health" >/dev/null && break; sleep 1; done
curl -sf "$BASE/health" >/dev/null || fail "server did not start"

# api METHOD PATH [BODY] — the administrator's session; prints the body, fails on non-2xx.
api() {
  curl -sf -X "$1" "$BASE$2" -b "$WORK/admin.jar" -c "$WORK/admin.jar" \
    -H 'Content-Type: application/json' -H 'X-Checkgate-Request: true' \
    ${3:+--data "$3"}
}
# status METHOD PATH — the HTTP status only.
status() {
  curl -s -o /dev/null -w '%{http_code}' -X "$1" "$BASE$2" -b "$WORK/admin.jar" \
    -H 'X-Checkgate-Request: true'
}
json() { python3 -c "import json,sys; print(json.load(sys.stdin)$1)"; }

curl -sf "$BASE/api/setup/key" -H "X-Checkgate-Setup-Token: $SETUP_TOKEN" >/dev/null
curl -sf -X POST "$BASE/api/setup/complete" -c "$WORK/admin.jar" \
  -H 'Content-Type: application/json' -H 'X-Checkgate-Request: true' \
  -H "X-Checkgate-Setup-Token: $SETUP_TOKEN" \
  --data "{\"workspace_name\":\"Terraform CLI\",\"project_name\":\"P\",\"name\":\"Admin\",\"email\":\"admin@tf-cli.test\",\"password\":\"$PASSWORD\"}" >/dev/null

PROJECT="$(api GET /api/projects | json "[0]['id']")"
ENV_ID="$(api POST "/api/projects/$PROJECT/environments" '{"name":"Terraform","slug":"tf-cli"}' | json "['id']")"
SA_ID="$(api POST /api/service-accounts '{"name":"terraform-cli","description":"Terraform CLI acceptance"}' | json "['id']")"
api PUT "/api/service-accounts/$SA_ID/projects/$PROJECT" '{"role":"editor"}' >/dev/null
SA_TOKEN="$(api POST "/api/service-accounts/$SA_ID/tokens" '{"name":"tf","scope":"read_write","expires_in_days":1}' | json "['token']")"

echo "=== Build the provider into a filesystem mirror ==="
TARGET="$(go env GOOS)_$(go env GOARCH)"
MIRROR="$WORK/mirror"
PLUGIN_DIR="$MIRROR/registry.terraform.io/checkgate-sh/checkgate/$PROVIDER_VERSION/$TARGET"
mkdir -p "$PLUGIN_DIR"
(cd "$ROOT/integrations/terraform-provider-checkgate" &&
  go build -o "$PLUGIN_DIR/terraform-provider-checkgate_v$PROVIDER_VERSION" .)
cat >"$WORK/terraformrc" <<EOF
provider_installation {
  filesystem_mirror {
    path    = "$MIRROR"
    include = ["registry.terraform.io/checkgate-sh/checkgate"]
  }
  direct {
    exclude = ["registry.terraform.io/checkgate-sh/checkgate"]
  }
}
EOF

mkdir -p "$WORK/config"
cat >"$WORK/config/main.tf" <<'EOF'
terraform {
  required_providers {
    checkgate = {
      source = "checkgate-sh/checkgate"
    }
  }
}

# server_url and token come from CHECKGATE_URL / CHECKGATE_TOKEN.
provider "checkgate" {}

variable "environment_id" {
  type = string
}

resource "checkgate_segment" "internal" {
  environment_id = var.environment_id
  key            = "internal-employees"
  name           = "Internal employees"
  rules = jsonencode([
    { attribute = "email", operator = "ends_with", values = ["@example.com"] }
  ])
}

resource "checkgate_flag" "new_homepage" {
  environment_id     = var.environment_id
  key                = "tf-cli-homepage"
  description        = "Managed by the Terraform CLI acceptance test"
  is_enabled         = true
  rollout_percentage = 25
  tags               = ["web", "terraform"]
}

data "checkgate_flag" "read_back" {
  environment_id = var.environment_id
  key            = checkgate_flag.new_homepage.key
}

output "read_back_rollout" {
  value = data.checkgate_flag.read_back.rollout_percentage
}
EOF

cd "$WORK/config"
export TF_CLI_CONFIG_FILE="$WORK/terraformrc" TF_IN_AUTOMATION=1 TF_INPUT=0
export CHECKGATE_URL="$BASE" CHECKGATE_TOKEN="$SA_TOKEN" TF_VAR_environment_id="$ENV_ID"

# plan_exit — terraform plan -detailed-exitcode: 0 no changes, 2 changes.
plan_exit() {
  local rc=0
  terraform plan -detailed-exitcode -no-color >"$WORK/plan.txt" 2>&1 || rc=$?
  cat "$WORK/plan.txt"
  [ "$rc" -ne 1 ] || fail "terraform plan errored"
  return "$rc"
}
flag_field() {
  api GET "/api/environments/$ENV_ID/flags/tf-cli-homepage" | json "['$1']"
}

echo "=== init ==="
terraform init -no-color
grep -q 'checkgate-sh/checkgate' .terraform.lock.hcl || fail "lock file does not record the provider"

echo "=== validate ==="
terraform validate -no-color

echo "=== plan: everything to create ==="
rc=0; plan_exit || rc=$?
[ "$rc" -eq 2 ] || fail "first plan should propose changes (exit $rc)"
grep -q '3 to add' "$WORK/plan.txt" || grep -q '2 to add' "$WORK/plan.txt" || fail "unexpected plan summary"

echo "=== apply ==="
terraform apply -auto-approve -no-color
[ "$(flag_field rollout_percentage)" = "25" ] || fail "flag not created as declared"
[ "$(flag_field is_enabled)" = "True" ] || fail "flag not enabled"
[ "$(terraform output -raw read_back_rollout)" = "25" ] || fail "data source did not read the flag back"
[ "$(status GET "/api/environments/$ENV_ID/segments/internal-employees")" = "200" ] || fail "segment not created"

echo "=== plan: no changes after apply ==="
rc=0; plan_exit || rc=$?
[ "$rc" -eq 0 ] || fail "plan after apply should be empty (exit $rc)"

echo "=== out-of-band change, then refresh ==="
api PATCH "/api/environments/$ENV_ID/flags/tf-cli-homepage" '{"rollout_percentage":60}' >/dev/null
terraform apply -refresh-only -auto-approve -no-color
terraform state show -no-color checkgate_flag.new_homepage | grep -Eq 'rollout_percentage += 60' ||
  fail "refresh did not record the out-of-band change"

echo "=== plan: drift back to the configuration ==="
rc=0; plan_exit || rc=$?
[ "$rc" -eq 2 ] || fail "plan should propose restoring the rollout (exit $rc)"
grep -Eq 'rollout_percentage += 60 -> 25' "$WORK/plan.txt" || fail "plan does not restore the rollout"
terraform apply -auto-approve -no-color
[ "$(flag_field rollout_percentage)" = "25" ] || fail "apply did not restore the rollout"

echo "=== destroy ==="
terraform destroy -auto-approve -no-color
[ "$(status GET "/api/environments/$ENV_ID/flags/tf-cli-homepage")" = "404" ] || fail "flag still exists after destroy"
[ "$(status GET "/api/environments/$ENV_ID/segments/internal-employees")" = "404" ] || fail "segment still exists after destroy"
[ -z "$(terraform state list)" ] || fail "state not empty after destroy"

echo "=== audit: every change by the service account ==="
api GET "/api/audit/events?actor_type=service&category=flags&limit=200" | python3 -c "
import json, sys
events = json.load(sys.stdin)['events']
assert events, 'no flag audit events by the service account'
assert all(e['actor']['id'] == $SA_ID and e['actor']['auth_method'] == 'service_token' for e in events), events
print(f'{len(events)} flag events attributed to the service account')
"

echo "Terraform CLI acceptance: OK"
