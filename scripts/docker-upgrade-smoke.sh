#!/usr/bin/env bash
# Upgrade, rollback and re-upgrade with release images (v0.3.0 M9):
#
#   the released 0.2.1 image  →  the candidate image (migrations, sign-in,
#   data, project admin → Editor)  →  the documented rollback script and a
#   new SESSION_SECRET  →  0.2.1 again (data, admin label back)  →  the
#   candidate again (re-upgrade).
#
#   scripts/docker-upgrade-smoke.sh <candidate-image>
#
# One external PostgreSQL 16 and Redis 7, as in a real deployment. Needs
# docker, curl and python3. Everything it creates is removed on exit.
set -euo pipefail

CANDIDATE="${1:?usage: $0 <candidate-image>}"
# The released 0.2.1 image, pinned as in ci.yml.
V021="ghcr.io/checkgate-sh/checkgate:0.2.1@sha256:57c41aedcde288f2991395ee9d8a5396560f6b43ad857806195bee4874801c03"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUN_ID="cgupgrade-$$"
NET="$RUN_ID-net"
PG="$RUN_ID-pg"
REDIS="$RUN_ID-redis"
APP="$RUN_ID-app"
SECRET_A="upgrade-session-secret-A-0123456789-0123456789-0123456789"
SECRET_B="upgrade-session-secret-B-0123456789-0123456789-0123456789"
SETUP_TOKEN="upgrade-setup-token-0123456789abcdef"
DB_URL="postgres://cg:upgrade-db-secret@$PG:5432/checkgate?sslmode=disable"
WORK="$(mktemp -d)"

log() { echo "==> $*"; }
fail() {
  echo "FAIL: $*" >&2
  docker logs "$APP" >&2 2>/dev/null || true
  exit 1
}
cleanup() {
  docker rm -f "$APP" "$PG" "$REDIS" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

docker image inspect "$CANDIDATE" >/dev/null 2>&1 || fail "image $CANDIDATE not found — build it first"
docker network create "$NET" >/dev/null
docker run -d --name "$PG" --network "$NET" \
  -e POSTGRES_USER=cg -e POSTGRES_PASSWORD=upgrade-db-secret -e POSTGRES_DB=checkgate \
  postgres:16 >/dev/null
docker run -d --name "$REDIS" --network "$NET" redis:7 >/dev/null
for _ in $(seq 1 60); do
  docker exec "$PG" pg_isready -U cg -d checkgate >/dev/null 2>&1 && break
  sleep 1
done
sql() { docker exec "$PG" psql -U cg -d checkgate -Atc "$1"; }

# start IMAGE SECRET — one server on the shared database; waits until healthy.
start() {
  docker rm -f "$APP" >/dev/null 2>&1 || true
  rm -f "$WORK/cookies"
  docker run -d --name "$APP" --network "$NET" -p 127.0.0.1::3000 --stop-timeout 30 \
    -e DATABASE_URL="$DB_URL" -e REDIS_URL="redis://$REDIS:6379" \
    -e SESSION_SECRET="$2" -e COOKIE_SECURE=false -e SETUP_TOKEN="$SETUP_TOKEN" \
    "$1" >/dev/null
  for _ in $(seq 1 120); do
    [ "$(docker inspect -f '{{.State.Running}}' "$APP")" = "true" ] || fail "$1 stopped while starting"
    PORT="$(docker port "$APP" 3000/tcp 2>/dev/null | head -1 | sed 's/.*://')"
    [ -n "$PORT" ] && curl -sf "http://127.0.0.1:$PORT/health" >/dev/null && return 0
    sleep 1
  done
  fail "$1 did not become healthy"
}
stop() { docker stop -t 30 "$APP" >/dev/null; }

# api METHOD PATH [BODY] — prints the HTTP status; the body is in $WORK/body.
api() {
  local data=()
  [ -z "${3:-}" ] || data=(--data "$3")
  curl -s -o "$WORK/body" -w '%{http_code}' -X "$1" \
    -H 'Content-Type: application/json' -H 'X-Checkgate-Request: true' \
    -b "$WORK/cookies" -c "$WORK/cookies" ${data[@]+"${data[@]}"} \
    "http://127.0.0.1:$PORT$2"
}
expect() { [ "$2" = "$1" ] || fail "$3: expected HTTP $1, got $2 ($(cat "$WORK/body"))"; }
body() { python3 -c "import json,sys; d=json.load(open(sys.argv[1])); print(eval(sys.argv[2], {}, {'d': d}))" "$WORK/body" "$1"; }

LOGIN='{"email":"admin@upgrade.test","password":"upgrade-password-1"}'
login() { expect 200 "$(api POST /api/auth/login "$LOGIN")" "$1: administrator sign-in"; }
# check_state LABEL ROLE — the flag is there and Pat's project role is ROLE.
check_state() {
  expect 200 "$(api GET "/api/environments/$ENV_ID/flags/upgrade-flag")" "$1: flag"
  [ "$(body "d['rollout_percentage']")" = "40" ] || fail "$1: flag rollout changed"
  expect 200 "$(api GET "/api/projects/$PROJECT/members")" "$1: members"
  local role
  role="$(body "[m['role'] for m in d if m['email'] == 'pat@upgrade.test'][0]")"
  [ "$role" = "$2" ] || fail "$1: Pat's project role is $role, expected $2"
}

# ---------------------------------------------------------------------------
log "0.2.1: setup, a flag, a project admin"
start "$V021" "$SECRET_A"
code="$(curl -s -o "$WORK/body" -w '%{http_code}' -X POST "http://127.0.0.1:$PORT/api/setup/complete" \
  -H 'Content-Type: application/json' -H 'X-Checkgate-Request: true' -H "X-Checkgate-Setup-Token: $SETUP_TOKEN" \
  --data '{"workspace_name":"Upgrade","project_name":"Upgrade","name":"Admin","email":"admin@upgrade.test","password":"upgrade-password-1"}')"
expect 200 "$code" "0.2.1 setup"
login "0.2.1"
expect 200 "$(api GET /api/projects)" "projects"
PROJECT="$(body "d[0]['id']")"
expect 200 "$(api GET "/api/projects/$PROJECT/environments")" "environments"
ENV_ID="$(body "d[0]['id']")"
code="$(api POST "/api/environments/$ENV_ID/flags" '{"key":"upgrade-flag","is_enabled":true,"rollout_percentage":40,"rules":[]}')"
[ "$code" = "200" ] || [ "$code" = "201" ] || fail "create flag: HTTP $code ($(cat "$WORK/body"))"
expect 200 "$(api POST /api/users '{"name":"Pat","email":"pat@upgrade.test","password":"pat-password-123","role":"editor"}')" "create Pat"
PAT_ID="$(body "d['id']")"
code="$(api POST "/api/projects/$PROJECT/members" "{\"user_id\":$PAT_ID,\"role\":\"admin\"}")"
[ "$code" = "200" ] || [ "$code" = "201" ] || fail "add Pat as project admin: HTTP $code ($(cat "$WORK/body"))"
check_state "0.2.1" admin
stop

# ---------------------------------------------------------------------------
log "upgrade to the candidate: migrations, sign-in, data, admin → editor"
start "$CANDIDATE" "$SECRET_A"
[ "$(sql "SELECT count(*) FROM _sqlx_migrations WHERE version >= 20261211000031")" = "13" ] ||
  fail "the candidate did not apply the 13 0.3.0 migrations"
login "0.3.0"
check_state "0.3.0" editor
expect 200 "$(api GET '/api/audit/events?limit=20')" "audit log"
python3 -c "import json,sys; e=json.load(open(sys.argv[1]))['events']; assert any(x['action']=='auth.login' for x in e), [x['action'] for x in e]" "$WORK/body" ||
  fail "the 0.3.0 sign-in is not in the audit log"
stop

# ---------------------------------------------------------------------------
log "rollback: documented script, new SESSION_SECRET, then 0.2.1"
docker cp "$ROOT/scripts/rollback/v0.3.0-to-v0.2.1.sql" "$PG:/tmp/rollback.sql"
docker exec "$PG" psql -U cg -d checkgate -v ON_ERROR_STOP=1 \
  -c "SET checkgate.session_secret_rotated = 'yes'" -f /tmp/rollback.sql >/dev/null
[ "$(sql "SELECT count(*) FROM _sqlx_migrations WHERE version >= 20261211000031")" = "0" ] ||
  fail "the rollback left 0.3.0 migration records"
start "$V021" "$SECRET_B"
login "0.2.1 after rollback"
check_state "0.2.1 after rollback" admin
stop

# ---------------------------------------------------------------------------
log "re-upgrade to the candidate"
start "$CANDIDATE" "$SECRET_A"
[ "$(sql "SELECT count(*) FROM _sqlx_migrations WHERE version >= 20261211000031")" = "13" ] ||
  fail "the re-upgrade did not apply the migrations"
login "re-upgrade"
check_state "re-upgrade" editor
stop

log "OK: 0.2.1 → candidate → rollback → 0.2.1 → candidate"
