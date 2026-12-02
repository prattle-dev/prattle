# Sourced by the e2e scripts, which set APP: a scratch PostgreSQL for a fixture's server, from
# scripts/test-tools.sh (which fetches the binaries into ~/.cache/prattle-test-tools unless
# PRATTLE_TEST_PG_BIN is set). Nothing is exported, so the agents under test never see the database.
#   db_start <dir>   starts one in <dir> (which mustn't exist yet), and records it in <dir>.env
#   db_url <dir>     prints its PRATTLE_DATABASE_URL
#   db_stop <dir>    stops it and deletes <dir> and <dir>.env
db_start() {
  local bin=${PRATTLE_TEST_PG_BIN:-}
  [ -n "$bin" ] || bin=$(eval "$("$APP/scripts/test-tools.sh" fetch "$HOME/.cache/prattle-test-tools")" && printf %s "$PRATTLE_TEST_PG_BIN")
  { printf 'export PRATTLE_TEST_PG_BIN=%q\n' "$bin"; PRATTLE_TEST_PG_BIN=$bin "$APP/scripts/test-tools.sh" postgres "$1"; } > "$1.env"
}
# shellcheck source=/dev/null
db_url() { (. "$1.env" && printf %s "$PRATTLE_TEST_DATABASE_URL"); }
db_stop() {
  [ -f "$1.env" ] || return 0
  # shellcheck source=/dev/null
  (. "$1.env" && "$APP/scripts/test-tools.sh" stop "$1")
  rm -f "$1.env"
}
