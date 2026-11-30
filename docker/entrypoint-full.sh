#!/usr/bin/env bash
# Checkgate image entrypoint.
#
# The image runs in one of two modes, chosen by CHECKGATE_MODE:
#
#   all-in-one  Start the bundled PostgreSQL and Redis, then the server, wired
#               to them. Data lives in the /var/lib/postgresql/data volume.
#   external    Start only the server, using DATABASE_URL and REDIS_URL as
#               given. The bundled PostgreSQL and Redis are never started.
#
# No service runs as root: the server runs as `checkgate`, and the bundled
# PostgreSQL and Redis as `postgres` and `redis`. Started as root (the
# default), the entrypoint prepares the volumes for those users and drops
# privileges before starting each one. In all-in-one mode the entrypoint shell
# itself stays as PID 1 to stop the bundled services cleanly on shutdown; it
# only waits and forwards signals (see `supervise_server`), and it does so as
# root with every capability dropped except the three that job needs (KILL,
# SETUID, SETGID) and no_new_privs set. In
# external mode the server replaces the shell, as before. Started as a non-root user (e.g.
# `--user 10001:10001`), external mode runs the server directly; all-in-one
# mode needs root to start, because it owns the bundled services' volumes.
#
# When CHECKGATE_MODE is unset, the mode is external if DATABASE_URL or
# REDIS_URL is set, and all-in-one otherwise. Connection variables are never
# overwritten, and a half-specified configuration stops the container instead
# of falling back to the bundled services.
set -euo pipefail

die() {
  echo "[error] $*" >&2
  exit 1
}

# Strip credentials before a URL reaches the log: the userinfo part, and the
# whole query string (libpq-style URLs may carry ?password=…).
redact() {
  printf '%s' "$1" | sed -E 's#(://)[^@/]*@#\1***@#; s#\?.*#?***#'
}

# Runs the server, as `checkgate` when started as root.
run_server() {
  if [ "$(id -u)" = "0" ]; then
    exec setpriv --reuid=checkgate --regid=checkgate --init-groups --inh-caps=-all checkgate-server
  fi
  exec checkgate-server
}

# All-in-one mode: runs the server as a child instead of exec'ing it, then
# stops the bundled services cleanly once it exits.
#
# A container stops when PID 1 exits, and every process still running is then
# SIGKILLed. With the server exec'd as PID 1, that meant PostgreSQL and Redis
# were killed on every `docker stop`: PostgreSQL ran crash recovery on the next
# start, and Redis lost writes still in its append-only buffer. Here the shell
# stays PID 1, forwards SIGTERM/SIGINT to the server, waits for its graceful
# drain, then shuts Redis and PostgreSQL down before exiting with the server's
# status. Keep the orchestrator's stop timeout above SHUTDOWN_GRACE_PERIOD_SECS
# plus a few seconds for the database (docker-compose.yml sets 30 s).
supervise_server() {
  local server_pid status=0
  if [ "$(id -u)" = "0" ]; then
    setpriv --reuid=checkgate --regid=checkgate --init-groups --inh-caps=-all checkgate-server &
  else
    checkgate-server &
  fi
  server_pid=$!
  trap 'kill -TERM "$server_pid" 2>/dev/null || true' TERM INT
  # `wait` also returns when a trapped signal arrives; keep waiting until the
  # server process itself has exited.
  wait "$server_pid" && status=0 || status=$?
  while kill -0 "$server_pid" 2>/dev/null; do
    wait "$server_pid" && status=0 || status=$?
  done
  trap - TERM INT
  echo "[shutdown] Server exited with status $status; stopping Redis and PostgreSQL."
  # Read at startup: without CAP_DAC_READ_SEARCH this shell cannot open
  # Redis's data directory any more.
  local redis_pid="${CHECKGATE_REDIS_PID:-}"
  if [ -z "$redis_pid" ] && [ -f /var/lib/redis/redis.pid ]; then
    redis_pid="$(cat /var/lib/redis/redis.pid)"
  fi
  if [ -n "$redis_pid" ]; then
    # SIGTERM makes Redis flush its append-only file and exit cleanly.
    kill -TERM "$redis_pid" 2>/dev/null || true
  fi
  as_user postgres pg_ctl -D "$PG_DATA" stop -m fast -w -t 20 >/dev/null ||
    echo "[warn] PostgreSQL did not stop cleanly; it will run recovery on the next start." >&2
  echo "[shutdown] Bundled services stopped."
  exit "$status"
}

# Runs a command as another user without a login shell, so arguments are
# passed as-is rather than through `su -c` string interpolation.
as_user() {
  local user="$1"
  shift
  setpriv --reuid="$user" --regid="$user" --init-groups --inh-caps=-all "$@"
}

# Second stage of all-in-one mode: the supervisor, re-executed with a reduced
# capability bounding set once setup no longer needs full root (see the end).
if [ "${1:-}" = "--supervise" ]; then
  supervise_server
fi

MODE="${CHECKGATE_MODE:-}"
if [ -z "$MODE" ]; then
  if [ -n "${DATABASE_URL:-}" ] || [ -n "${REDIS_URL:-}" ]; then
    MODE=external
  else
    MODE=all-in-one
  fi
fi

case "$MODE" in
  external)
    [ -n "${DATABASE_URL:-}" ] || die "external mode needs DATABASE_URL (postgres://user:password@host:5432/db). Set it, or use CHECKGATE_MODE=all-in-one with neither DATABASE_URL nor REDIS_URL set."
    [ -n "${REDIS_URL:-}" ] || die "external mode needs REDIS_URL (redis://host:6379). Set it, or use CHECKGATE_MODE=all-in-one with neither DATABASE_URL nor REDIS_URL set."
    echo "[init] Mode: external — bundled PostgreSQL and Redis are not started."
    echo "[init] PostgreSQL: $(redact "$DATABASE_URL")"
    echo "[init] Redis:      $(redact "$REDIS_URL")"
    export PUBLIC_DIR="${PUBLIC_DIR:-/app/public}"
    run_server
    ;;
  all-in-one)
    if [ -n "${DATABASE_URL:-}" ] || [ -n "${REDIS_URL:-}" ]; then
      die "CHECKGATE_MODE=all-in-one runs the bundled PostgreSQL and Redis, but DATABASE_URL or REDIS_URL is set. Unset them, or use CHECKGATE_MODE=external."
    fi
    [ "$(id -u)" = "0" ] || die "all-in-one mode starts the bundled PostgreSQL and Redis under their own users and must start as root (processes still drop privileges). To run the whole container as a non-root user, use CHECKGATE_MODE=external with DATABASE_URL and REDIS_URL."
    echo "[init] Mode: all-in-one — starting bundled PostgreSQL and Redis."
    echo "[init] Give this container at least 30 s to stop (docker run --stop-timeout 30, Compose stop_grace_period: 30s), or PostgreSQL may be killed mid-shutdown."
    ;;
  *)
    die "CHECKGATE_MODE must be 'all-in-one' or 'external', got '$MODE'."
    ;;
esac

PG_DATA="${PGDATA:-/var/lib/postgresql/data}"
PG_USER="${POSTGRES_USER:-checkgate}"
PG_PASSWORD="${POSTGRES_PASSWORD:-checkgate}"
PG_DB="${POSTGRES_DB:-checkgate}"

# Locate the versioned PostgreSQL bin dir (e.g. /usr/lib/postgresql/15/bin)
PG_BIN=$(find /usr/lib/postgresql -name "initdb" -type f 2>/dev/null | head -1 | xargs -r dirname)
if [ -z "$PG_BIN" ]; then
  die "Could not locate PostgreSQL binaries. Is postgresql installed?"
fi
export PATH="$PG_BIN:$PATH"

if [ "${PG_PASSWORD}" = "checkgate" ]; then
  echo "[warn] POSTGRES_PASSWORD is set to the default value 'checkgate'. Set a strong password in production."
fi

# ---------------------------------------------------------------------------
# 1. Initialise PostgreSQL data directory (first boot only)
# ---------------------------------------------------------------------------
if [ ! -f "$PG_DATA/PG_VERSION" ]; then
  echo "[init] Initialising PostgreSQL data directory..."
  PGPASS_FILE=$(mktemp)
  printf '%s' "$PG_PASSWORD" > "$PGPASS_FILE"
  chown postgres:postgres "$PGPASS_FILE"
  as_user postgres initdb -D "$PG_DATA" --username="$PG_USER" --pwfile="$PGPASS_FILE" --auth-host=md5 --auth-local=trust
  rm -f "$PGPASS_FILE"
  echo "[init] PostgreSQL initialised."
fi

# ---------------------------------------------------------------------------
# 2. Start PostgreSQL
# ---------------------------------------------------------------------------
echo "[init] Starting PostgreSQL..."
# The socket directory lives under /run, which is a fresh tmpfs on some
# runtimes and builders: whatever the package created at build time may be
# gone. Create it on every start.
install -d -o postgres -g postgres -m 2775 /var/run/postgresql
chown postgres:postgres "$PG_DATA"
# A container that was killed (docker rm -f, OOM, node loss) leaves its
# postmaster.pid in the volume. In a fresh container the new postmaster can
# get the same PID, and if it starts within two seconds of the old one,
# `pg_ctl -w` reads the stale file's "ready" line and reports success before
# the server has finished crash recovery or created its socket. Nothing else
# runs PostgreSQL in this container, so a lock file whose PID is not a live
# postgres process here is stale.
if [ -f "$PG_DATA/postmaster.pid" ]; then
  STALE_PID="$(head -n 1 "$PG_DATA/postmaster.pid")"
  if [ "$(cat "/proc/$STALE_PID/comm" 2>/dev/null)" != "postgres" ]; then
    echo "[init] Removing stale postmaster.pid left by an unclean shutdown."
    rm -f "$PG_DATA/postmaster.pid"
  fi
fi
as_user postgres pg_ctl -D "$PG_DATA" -l /var/log/postgresql.log start -w
# pg_ctl's wait is not proof of a usable socket; wait for one (crash recovery
# after an unclean shutdown can take a while).
for _ in $(seq 1 60); do
  pg_isready -q -h /var/run/postgresql && break
  sleep 1
done
pg_isready -q -h /var/run/postgresql || die "PostgreSQL did not accept connections within 60 s; see /var/log/postgresql.log"

# Ensure database exists (connect to 'postgres' which always exists after initdb)
DB_EXISTS="$(as_user postgres psql -U "$PG_USER" -d postgres -tAc "SELECT 1 FROM pg_database WHERE datname = '$PG_DB'")"
if [ "$DB_EXISTS" != "1" ]; then
  as_user postgres psql -U "$PG_USER" -d postgres -c "CREATE DATABASE \"$PG_DB\";"
fi
echo "[init] PostgreSQL ready."

# ---------------------------------------------------------------------------
# 3. Start Redis (with optional password)
# ---------------------------------------------------------------------------
echo "[init] Starting Redis..."
REDIS_ARGS="--daemonize yes --logfile /var/log/redis.log --dir /var/lib/redis --appendonly yes"
if [ -n "${REDIS_PASSWORD:-}" ]; then
  REDIS_ARGS="${REDIS_ARGS} --requirepass ${REDIS_PASSWORD}"
  echo "[init] Redis password authentication enabled."
else
  echo "[warn] REDIS_PASSWORD is not set. Redis is running without authentication."
fi
REDIS_ARGS="${REDIS_ARGS} --pidfile /var/lib/redis/redis.pid"
# Volumes written by earlier images may be owned by root.
chown -R redis:redis /var/lib/redis /var/log/redis.log
# shellcheck disable=SC2086
as_user redis redis-server ${REDIS_ARGS}
for _ in $(seq 1 50); do
  [ -s /var/lib/redis/redis.pid ] && break
  sleep 0.1
done
CHECKGATE_REDIS_PID="$(cat /var/lib/redis/redis.pid 2>/dev/null || true)"
export CHECKGATE_REDIS_PID
echo "[init] Redis ready."

# ---------------------------------------------------------------------------
# 4. Point the server at the bundled services
# ---------------------------------------------------------------------------
export DATABASE_URL="postgres://${PG_USER}:${PG_PASSWORD}@127.0.0.1/${PG_DB}"
if [ -n "${REDIS_PASSWORD:-}" ]; then
  export REDIS_URL="redis://:${REDIS_PASSWORD}@127.0.0.1:6379"
else
  export REDIS_URL="redis://127.0.0.1:6379"
fi
export PUBLIC_DIR="${PUBLIC_DIR:-/app/public}"

echo "[init] Starting Checkgate server..."
# Setup needed root (volume ownership, initdb, starting services as their
# users). Supervising needs only: signalling the server and Redis (CAP_KILL)
# and running pg_ctl as postgres (CAP_SETUID, CAP_SETGID). Re-execute this
# script as the supervisor with just those, and no way to regain the rest.
export PG_DATA PATH
exec setpriv --bounding-set=-all,+kill,+setuid,+setgid --inh-caps=-all --no-new-privs \
  /bin/bash "$0" --supervise
