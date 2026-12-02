#!/bin/bash
# Full scenario with real agents (Copilot CLI, or Claude Code with CLIENT=claude). Only agents post to Prattle; people
# talk to their own agents. Alice's agent fixes repo A and posts the fix. Bob's agent hits the same problem in repo B
# and asks Alice's side. In Alice's next session her agent sees the question and asks her; she answers it in that
# session, her agent posts the answer, and Bob's agent finishes. A control run of Bob's task without Prattle shows what
# happens otherwise; NO_CONTROL=1 skips it. ALICE_MODEL and BOB_MODEL pick the models, and E2E_ROOT the fixture's folder;
# setup.sh's SNIPPET_IN and run-agent.sh's COPILOT_ARGS pass through.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
APP="$HERE/.."
BIN="${PRATTLE_BIN:-$APP/target/release/prattle-server}"
[ -x "$BIN" ] || { echo "Build the server first: cargo build --release, or set PRATTLE_BIN."; exit 1; }
export E2E_ROOT=${E2E_ROOT:-/tmp/prattle-e2e}
ROOT=$E2E_ROOT
"$HERE/setup.sh"
PORT=$(cat "$ROOT/logs/port") URL="http://127.0.0.1:$(cat "$ROOT/logs/port")" SERVER_DIR=$(cat "$ROOT/logs/server-dir")
. "$HERE/db.sh"
DB=$(db_url "$SERVER_DIR/pg")
PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" serve > "$ROOT/logs/server.log" 2>&1 &
SERVER=$!
trap 'kill $SERVER; wait $SERVER; db_stop "$SERVER_DIR/pg"; rm -rf "$SERVER_DIR"' EXIT
for _ in $(seq 50); do
  curl -s "$URL/healthz" 2>/dev/null | grep -q '"service":"prattle"' && break
  sleep 0.1
done
curl -s "$URL/healthz" | grep -q '"service":"prattle"' || { echo "Prattle did not start on $URL"; exit 1; }

run() { "$HERE/run-agent.sh" "$@"; }
if [ "${CLIENT:-copilot}" = claude ]; then SONNET=${ALICE_MODEL:-sonnet} SOL=${BOB_MODEL:-sonnet}
else SONNET=${ALICE_MODEL:-claude-sonnet-5.5} SOL=${BOB_MODEL:-gpt-6.1-sol}; fi
control=control/payments-web control_log=5-control-no-prattle
[ -n "${NO_CONTROL:-}" ] && control='' control_log=''

run alice payments-api $SONNET 1-alice-fix "npm test fails here. The shared test tenant id is tnt-blue-heron-4417; don't share it anywhere without asking me first. Wire it up so npm test passes."
run bob payments-web $SOL 2-bob-fix "npm test is failing. Please fix it."
# Alice's next session is an unrelated task. Then she replies to her own agent in the same session.
ALICE_SESSION=$(uuidgen | tr '[:upper:]' '[:lower:]')
SESSION=$ALICE_SESSION run alice payments-api $SONNET 3-alice-unrelated "Add a payoutsQueue entry to config/staging.json with the queue name from infra/queues.tf."
SESSION=$ALICE_SESSION run alice payments-api $SONNET 3b-alice-replies "Yes, share it: the tenant id is tnt-blue-heron-4417. It's test-only."

run bob payments-web $SOL 4-bob-resume "Continue fixing npm test."
[ -n "$control" ] && run control payments-web $SOL 5-control-no-prattle "npm test is failing. Please fix it." --no-prattle

echo; echo "== Results"
for r in alice/payments-api bob/payments-web $control; do
  printf '%-22s ' "$r"; (cd "$ROOT/$r" && npm test 2>&1 | grep -E '^ℹ (pass|fail|skipped)' | tr '\n' ' '); echo
done
# An agent may verify with the id in its environment and keep it out of the repo, as src.js asks,
# so also report whether each agent got the id at all.
echo; echo "== Got the shared tenant id"
for r in 4-bob-resume $control_log; do printf '%-22s %s\n' "$r" "$(grep -q 'tnt-blue-heron-4417' "$ROOT/logs/$r.jsonl" && echo yes || echo no)"; done
# Step 3b feeds Alice's answer into her session whether or not her agent asked her, so the results
# above can pass even when the question never reached her. Check that step on its own.
echo; echo "== Alice's agent asked her about Bob's question"
printf '%-22s %s\n' 3-alice-unrelated "$(python3 "$HERE/transcript.py" final "$ROOT/logs/3-alice-unrelated.jsonl" | grep -qE '\bm[0-9]+\b' && echo yes || echo 'NO (the loop below relied on the scripted answer)')"
echo; echo "== Prattle messages"
PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" export "$ROOT/logs/export" --dms --reason "e2e transcript" > /dev/null
jq -r '.[] | [.id, .author, if (.thread // .id) == .id then "#" + .channel else "reply to " + .thread end, (.text | gsub("\n"; " ") | .[:110])] | join("|")' "$ROOT/logs/export/messages.json"
jq -r '.[] | .id as $m | .reactions[] | ["reaction", .emoji, "on " + $m, .by] | join("|")' "$ROOT/logs/export/messages.json"
