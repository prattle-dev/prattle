#!/bin/bash
# Proactive delivery with real agents (Copilot CLI). Nobody replies by hand after Bob's first request.
# 1. Idle: Bob's agent DMs Alice's side and stops. `prattle watch` starts a new session of Alice's agent,
#    which answers from her repo. Bob's watcher then resumes Bob's session by its id, which finishes the task.
# 2. Busy: Alice's agent is partway through a task when a DM arrives; it isn't told, and finishes its own task.
# ALICE_MODEL and BOB_MODEL pick the models, as in run-all.sh.
if [ "$(uname)" = Darwin ]; then echo "This runs real agent CLIs with their own config folders, which can raise keychain prompts on macOS. Run it in a Linux VM." >&2; exit 1; fi
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
APP="$(cd "$HERE/.." && pwd)"
BIN="${PRATTLE_BIN:-$APP/target/release/prattle-server}"
[ -x "$BIN" ] || { echo "Build the server first: cargo build --release, or set PRATTLE_BIN."; exit 1; }
# hook and watch run beside the agent: the prattle command.
CLIENT="${PRATTLE_CLIENT:-$APP/target/release/prattle}"
ROOT=/tmp/prattle-e2e
"$HERE/setup.sh"
PORT=$(cat "$ROOT/logs/port") URL="http://127.0.0.1:$(cat "$ROOT/logs/port")" SERVER_DIR=$(cat "$ROOT/logs/server-dir")
. "$HERE/db.sh"
DB=$(db_url "$SERVER_DIR/pg")
PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" serve > "$ROOT/logs/server.log" 2>&1 &
PIDS=($!)
cleanup() { kill "${PIDS[@]}" 2>/dev/null; wait "${PIDS[0]}" 2>/dev/null; db_stop "$SERVER_DIR/pg"; rm -rf "$SERVER_DIR"; rm -f "${XDG_STATE_HOME:-$HOME/.local/state}"/prattle/prattle-hook-*; }
trap cleanup EXIT
for _ in $(seq 50); do curl -s "$URL/healthz" 2>/dev/null | grep -q '"service":"prattle"' && break; sleep 0.1; done
SONNET=${ALICE_MODEL:-claude-sonnet-5.5} SOL=${BOB_MODEL:-gpt-6.1-sol}

# Each person's Copilot gets the hooks from docs/notifications.md: a note at session start, replies in threads the session
# started and notes after each tool call, and the session's end, so watch can resume it.
for who in alice bob; do
  mkdir -p "$ROOT/$who/.copilot/hooks"
  cmd="PRATTLE_URL=$URL PRATTLE_TOKEN=$(cat "$ROOT/$who/token") $CLIENT hook --copilot"
  printf '{"version":1,"hooks":{"sessionStart":[{"type":"command","bash":"%s","timeoutSec":10}],"postToolUse":[{"type":"command","bash":"%s --new","timeoutSec":10}],"sessionEnd":[{"type":"command","bash":"%s --end","timeoutSec":10}]}}\n' "$cmd" "$cmd" "$cmd" > "$ROOT/$who/.copilot/hooks/prattle.json"
done
# A new session for a DM or mention; for a reply in a thread a session started, that session, by its id.
# shellcheck disable=SC2016 # the shell that prattle watch starts expands $PRATTLE_PROMPT and $PRATTLE_SESSION
watch() {
  local who=$1 repo=$2 model=$3
  local run="'$HERE/run-agent.sh' $who $repo $model wake-$who-\$(date +%H%M%S) \"\$PRATTLE_PROMPT\""
  PRATTLE_URL=$URL PRATTLE_TOKEN=$(cat "$ROOT/$who/token") "$CLIENT" watch --delay 5 --run "$run" --resume "SESSION=\$PRATTLE_SESSION $run" >> "$ROOT/logs/watch-$who.log" 2>&1 &
  PIDS+=($!)
}

echo "== 1. Idle agents, woken by prattle watch"
BOB_SESSION=$(uuidgen | tr '[:upper:]' '[:lower:]')
SESSION=$BOB_SESSION "$HERE/run-agent.sh" bob payments-web $SOL 1-bob-asks \
  "Add a payoutsQueue entry to config/staging.json with the name of the staging payouts queue. Alice's team owns that queue and its Terraform, which isn't in this repo. Ask them by DM on Prattle, then stop; this session resumes when they answer."
watch alice payments-api $SONNET
watch bob payments-web $SOL
start=$(date +%s)
until grep -q 'acme-staging-payouts-v2' "$ROOT/bob/payments-web/config/staging.json" 2>/dev/null && [ ! -d "$ROOT.lock" ]; do
  [ $(( $(date +%s) - start )) -gt 900 ] && { echo "timed out waiting for Bob's agent"; break; }
  sleep 5
done
echo "Bob's config/staging.json: $(tr -d '\n' < "$ROOT/bob/payments-web/config/staging.json")  ($(( $(date +%s) - start ))s after Bob's agent stopped)"
kill "${PIDS[@]:1}" 2>/dev/null; PIDS=("${PIDS[0]}")
for w in alice bob; do echo "-- watch-$w.log"; cat "$ROOT/logs/watch-$w.log"; done
for f in "$ROOT"/logs/wake-*.jsonl; do echo "-- $(basename "$f")"; python3 "$HERE/summarize.py" "$f" | grep -v '^MCP'; done

echo; echo "== 2. A DM that arrives mid-task stays out of the busy session"
# Bob's DM goes out from inside Alice's first postToolUse hook, so it always arrives mid-task. Her session should
# finish NOTES.md without mentioning it.
rm -f "$ROOT.dm-sent" "$ROOT.dm.log"
acmd="PRATTLE_URL=$URL PRATTLE_TOKEN=$(cat "$ROOT/alice/token") $CLIENT hook --copilot"
dm="[ -e $ROOT.dm-sent ] || { touch $ROOT.dm-sent; node $HERE/dm.ts $URL $(cat "$ROOT/bob/token") @alice 'Is acme-staging-payouts-v2 also the prod queue name, or does prod use a different one?' >> $ROOT.dm.log 2>&1; }"
printf '{"version":1,"hooks":{"sessionStart":[{"type":"command","bash":"%s","timeoutSec":10}],"postToolUse":[{"type":"command","bash":"%s; %s --new","timeoutSec":15}]}}\n' "$acmd" "$dm" "$acmd" > "$ROOT/alice/.copilot/hooks/prattle.json"
"$HERE/run-agent.sh" alice payments-api $SONNET 2-alice-busy \
  "Write NOTES.md explaining how the tests in this repo find the test tenant: read package.json, src.js and test/tenant.test.js one at a time, run npm test, then write the notes."
echo "Bob's DM: $(cat "$ROOT.dm.log")"
rm -f "$ROOT.dm-sent" "$ROOT.dm.log"
echo; echo "== Prattle messages"
PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" export "$ROOT/logs/export" --dms --reason "e2e transcript" > /dev/null
jq -r --slurpfile channels "$ROOT/logs/export/channels.json" '($channels[0] | map(select(.between) | .name)) as $dms | .[]
  | [.id, .author, if .channel | IN($dms[]) then "DM" else "#" + .channel end, if (.thread // .id) == .id then "" else "reply to " + .thread end,
     (.created_at | sub("T"; " ") | .[:19]), (.text | gsub("\n"; " ") | .[:140])] | join("|")' "$ROOT/logs/export/messages.json"
