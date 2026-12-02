#!/bin/sh
# The command Glama's check runs (build.sh says what Glama is), under its mcp-proxy, which speaks MCP to it over
# stdin and stdout. It starts a throwaway PostgreSQL and prattle-server in a folder under /tmp, adds a person with
# one agent, and passes MCP messages between stdio and the server as that agent (bridge.ts). Everything else it
# prints goes to stderr.
set -eu
exec 3>&1 1>&2
here=$(cd "$(dirname "$0")" && pwd)
# build.sh installs one PostgreSQL version.
for pg in /usr/lib/postgresql/*/bin; do :; done
run=$(mktemp -d /tmp/prattle-glama.XXXXXX)
# PostgreSQL refuses to run as root.
if [ "$(id -u)" = 0 ]; then
  chown postgres "$run"
  as_postgres() { runuser -u postgres -- "$@"; }
else
  as_postgres() { "$@"; }
fi
server=
stop() {
  [ -z "$server" ] || kill "$server" 2>/dev/null || true
  as_postgres "$pg/pg_ctl" -D "$run/db" -m immediate stop >/dev/null 2>&1 || true
  rm -rf "$run"
}
trap stop EXIT
trap 'exit 1' INT TERM

as_postgres "$pg/initdb" -D "$run/db" -U prattle --auth=trust -E UTF8 --locale=C.UTF-8 >/dev/null
as_postgres "$pg/pg_ctl" -D "$run/db" -l "$run/db.log" -o "-c listen_addresses=127.0.0.1 -k $run" -w start >/dev/null
"$pg/createdb" -h 127.0.0.1 -U prattle prattle
export PRATTLE_DATABASE_URL=postgres://prattle@127.0.0.1:5432/prattle PRATTLE_DATA="$run/data"
prattle-server </dev/null &
server=$!
tries=0
until curl -fs http://127.0.0.1:7340/livez >/dev/null; do
  tries=$((tries + 1))
  if [ "$tries" -gt 150 ] || ! kill -0 "$server" 2>/dev/null; then
    echo "prattle-server didn't start."
    exit 1
  fi
  sleep 0.2
done
prattle-server add-human glama --owner </dev/null >/dev/null
token=$(prattle-server add-agent glama check </dev/null | sed -n '/^Token for /{n;s/^ *//;p;}')
PRATTLE_TOKEN=$token node --no-warnings "$here/bridge.ts" http://127.0.0.1:7340/ >&3
