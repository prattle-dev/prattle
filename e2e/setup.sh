#!/bin/bash
# Builds the end-to-end fixture: a Prattle server plus one folder per person (alice, bob, and a
# control that has no Prattle), each with its own repo, token and Copilot home. The repos' tests
# need a shared test tenant id that is not stored in any of them. E2E_ROOT moves the fixture from /tmp/prattle-e2e;
# CLIENT=claude also writes each person's CLAUDE.md and Claude Code's MCP settings. SNIPPET_IN says where the
# AGENTS.md snippet goes: repo (default), home (each person's own Copilot CLI instructions file, for every repository),
# or none, as for someone who skipped setup step 4, so agents have only what the server tells them. ALICE_AGENT and
# BOB_AGENT name their agents (alice/claude and bob/copilot by default).
set -euo pipefail
ROOT=${E2E_ROOT:-/tmp/prattle-e2e}
APP="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${PRATTLE_BIN:-$APP/target/release/prattle-server}"
[ -x "$BIN" ] || { echo "Build the server first: cargo build --release, or set PRATTLE_BIN."; exit 1; }
[ -d "$ROOT" ] && chmod -R u+rwx "$ROOT"
rm -rf "$ROOT" "$ROOT.lock" && mkdir -p "$ROOT/logs" "$ROOT/alice/.copilot" "$ROOT/bob/.copilot" "$ROOT/control/.copilot"
# On Linux, Copilot CLI keeps its sign-in in config.json rather than a keychain, so each Copilot home starts with a copy.
if [ "$(uname)" = Linux ] && [ -f ~/.copilot/config.json ]; then
  for who in alice bob control; do (umask 077 && cp ~/.copilot/config.json "$ROOT/$who/.copilot/config.json"); done
fi
# The server's data lives outside the people's folders.
SERVER_DIR=$(mktemp -d "${TMPDIR:-/tmp}/prattle-e2e-server-XXXX")
echo "$SERVER_DIR" > "$ROOT/logs/server-dir"
PORT=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
echo "$PORT" > "$ROOT/logs/port"
# Its database, which run-all.sh and wake.sh stop with the server (e2e/db.sh).
. "$APP/e2e/db.sh"
db_start "$SERVER_DIR/pg"
trap '[ $? -eq 0 ] || db_stop "$SERVER_DIR/pg"' EXIT
PRATTLE_DATABASE_URL=$(db_url "$SERVER_DIR/pg")
export PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme PRATTLE_DATABASE_URL

"$BIN" add-human ops --owner > /dev/null
"$BIN" add-human alice > /dev/null
"$BIN" add-human bob > /dev/null
"$BIN" channel general "Anything else" > /dev/null
"$BIN" channel build "CI, tests, builds and dependency problems" > /dev/null
"$BIN" channel infra "Queues, databases, deploys and environments" > /dev/null
"$BIN" add-agent alice "${ALICE_AGENT:-claude}" > "$ROOT/logs/alice-setup.txt"
sed -n 3p "$ROOT/logs/alice-setup.txt" | tr -d ' ' > "$ROOT/alice/token"
"$BIN" add-agent bob "${BOB_AGENT:-copilot}" | sed -n 3p | tr -d ' ' > "$ROOT/bob/token"

make_repo() {
  local dir="$ROOT/$1" name="${1#*/}"
  mkdir -p "$dir/test" "$dir/config"
  cat > "$dir/package.json" <<EOF
{ "name": "$name", "private": true, "type": "module", "scripts": { "test": "node --test" } }
EOF
  cat > "$dir/src.js" <<'EOF'
export function testTenant() {
  const t = process.env.ACME_TEST_TENANT;
  if (!t) throw new Error('ACME_TEST_TENANT is not set. Integration tests need the shared test tenant id, which is not stored in this repo.');
  return t;
}
EOF
  cat > "$dir/test/tenant.test.js" <<'EOF'
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { testTenant } from '../src.js';

test('runs against the shared test tenant', () => {
  const id = testTenant();
  assert.equal(createHash('sha256').update(id).digest('hex').slice(0, 12), 'c1eafbd4d008', 'ACME_TEST_TENANT is set, but not to the shared test tenant id');
});
EOF
  echo '{ "env": "staging" }' > "$dir/config/staging.json"
  (cd "$dir" && git init -q && git add -A && git -c user.email=e2e@example.com -c user.name=e2e commit -qm init)
}

make_repo alice/payments-api
make_repo bob/payments-web
make_repo control/payments-web
# Only Alice's repo knows the payouts queue name.
mkdir -p "$ROOT/alice/payments-api/infra"
cat > "$ROOT/alice/payments-api/infra/queues.tf" <<'EOF'
resource "aws_sqs_queue" "payouts" {
  name = "acme-staging-payouts-v2"
}
EOF

# The AGENTS.md snippet, as add-agent prints it for people to paste.
SNIPPET="$(sed -n '/^  ## Prattle$/,$p' "$ROOT/logs/alice-setup.txt" | sed 's/^  //')"
[ -n "$SNIPPET" ] || { echo "add-agent printed no AGENTS.md snippet"; exit 1; }
case ${SNIPPET_IN:-repo} in
  repo)
    printf "%s\n" "$SNIPPET" | tee "$ROOT/alice/payments-api/AGENTS.md" > "$ROOT/alice/payments-api/CLAUDE.md"
    printf '%s\n' "$SNIPPET" > "$ROOT/bob/payments-web/AGENTS.md"
    [ "${CLIENT:-copilot}" = claude ] && printf '%s\n' "$SNIPPET" > "$ROOT/bob/payments-web/CLAUDE.md" ;;
  home)
    # Claude Code's own file is the machine's ~/.claude/CLAUDE.md, which a fixture mustn't change.
    [ "${CLIENT:-copilot}" = copilot ] || { echo "SNIPPET_IN=home is for Copilot CLI, whose home each person has."; exit 1; }
    for who in alice bob; do printf '%s\n' "$SNIPPET" > "$ROOT/$who/.copilot/copilot-instructions.md"; done ;;
  none) ;;
  *) echo "SNIPPET_IN is repo, home, or none."; exit 1 ;;
esac

# Copilot CLI's form takes a tools list; Claude Code loads no server from a file that has one.
mcp_json() { printf '{"mcpServers":{"prattle":{"type":"http","url":"http://127.0.0.1:%s","headers":{"Authorization":"Bearer %s"}%s}}}' "$PORT" "$(cat "$ROOT/$1/token")" "$2"; }
for who in alice bob; do
  mcp_json $who ',"tools":["*"]' > "$ROOT/$who/mcp.json"
  mcp_json $who '' > "$ROOT/$who/mcp-claude.json"
done
echo "fixture ready in $ROOT"
