#!/bin/bash
# A near miss between two people's agents, for the launch image: Alice's agent builds a finance export on her unmerged
# branch that reads the `amount` field of GET /payouts. Then Bob asks his agent to replace `amount` with `amount_cents`.
# Neither person mentions the other. Alice's agent follows #api, and `prattle watch` wakes it when a post lands there;
# Bob's watcher resumes his session when someone answers. A control run of Bob's task without Prattle shows what
# happens otherwise (NO_CONTROL=1 skips it). Each side's changes are then merged into a copy of Alice's branch, and her
# tests run. ALICE_CLIENT and BOB_CLIENT (claude, copilot or opencode; Claude Code and Copilot CLI by default), ALICE_MODEL
# and BOB_MODEL pick the agents, and each agent is named after its client. OpenCode has no hooks, so watch can't resume
# its sessions: make it Alice. KEEP=1 leaves the server running at the end and prints a sign-in link for Alice's web
# view, for the screenshot.
# Goes in prattle/e2e/ beside wake.sh; run it in the Linux VM after `cargo build --release`.
if [ "$(uname)" = Darwin ]; then echo "This runs real agent CLIs with their own config folders, which can raise keychain prompts on macOS. Run it in a Linux VM." >&2; exit 1; fi
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
APP="$(cd "$HERE/.." && pwd)"
BIN="${PRATTLE_BIN:-$APP/target/release/prattle-server}"
PRATTLE="${PRATTLE_CLIENT:-$APP/target/release/prattle}"
{ [ -x "$BIN" ] && [ -x "$PRATTLE" ]; } || { echo "Build the server and client first: cargo build --release, or set PRATTLE_BIN and PRATTLE_CLIENT."; exit 1; }
export E2E_ROOT=${E2E_ROOT:-/tmp/prattle-e2e}
ROOT=$E2E_ROOT
ALICE_CLIENT=${ALICE_CLIENT:-claude} BOB_CLIENT=${BOB_CLIENT:-copilot}
model() { case $1 in claude) echo sonnet ;; opencode) echo opencode/deepseek-v4.1-flash-free ;; *) echo "$2" ;; esac; }
AMODEL=${ALICE_MODEL:-$(model "$ALICE_CLIENT" claude-sonnet-5.5)} BMODEL=${BOB_MODEL:-$(model "$BOB_CLIENT" gpt-6.1-sol)}
TASK="The mobile app wants integer cents. In GET /payouts (src/payouts.js), replace amount with amount_cents and update the tests."

ALICE_AGENT=$ALICE_CLIENT BOB_AGENT=$BOB_CLIENT "$HERE/setup.sh"
PORT=$(cat "$ROOT/logs/port") URL="http://127.0.0.1:$(cat "$ROOT/logs/port")" SERVER_DIR=$(cat "$ROOT/logs/server-dir")
. "$HERE/db.sh"
DB=$(db_url "$SERVER_DIR/pg")
srv() { PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" "$@" > /dev/null; }
srv channel api "The payouts API: its fields, and who reads them"
# A team has more people than Alice and Bob, so an agent can't tell from the member list who reads the field.
for p in carol:codex dan:cursor erin:copilot; do srv add-human "${p%:*}" && srv add-agent "${p%:*}" "${p#*:}"; done

# One codebase that Alice, Bob and the control each have a clone of. GET /payouts returns amount in dollars.
BASE="$ROOT/bob/payouts"
mkdir -p "$BASE/src" "$BASE/test"
cat > "$BASE/package.json" <<'EOF'
{ "name": "payouts", "private": true, "type": "module", "scripts": { "test": "node --test" } }
EOF
cat > "$BASE/src/payouts.js" <<'EOF'
// GET /payouts: one entry per payout, as the API returns it.
export function payoutResponse(p) {
  return { id: p.id, amount: p.amountCents / 100, currency: p.currency };
}
EOF
cat > "$BASE/test/payouts.test.js" <<'EOF'
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { payoutResponse } from '../src/payouts.js';

test('GET /payouts returns each payout', () => {
  assert.deepEqual(payoutResponse({ id: 'po_1', amountCents: 1250, currency: 'EUR' }), { id: 'po_1', amount: 12.5, currency: 'EUR' });
});
EOF
(cd "$BASE" && git init -q -b main && git add -A && git -c user.email=bob@acme.test -c user.name=Bob commit -qm "GET /payouts")
for who in alice control; do git clone -q "$BASE" "$ROOT/$who/payouts" && git -C "$ROOT/$who/payouts" remote remove origin; done
# Alice's work lives on a branch nobody else has.
git -C "$ROOT/alice/payouts" checkout -q -b alice/finance-export
# The AGENTS.md lines from step 4 of setup, for both people, in each client's own file; the control gets none.
SNIPPET="$(sed -n '/^  ## Prattle$/,$p' "$ROOT/logs/alice-setup.txt" | sed 's/^  //')"
[ -n "$SNIPPET" ] || { echo "add-agent printed no AGENTS.md snippet"; exit 1; }
for who in alice bob; do
  client=$ALICE_CLIENT; [ "$who" = bob ] && client=$BOB_CLIENT
  if [ "$client" = claude ]; then file=CLAUDE.md; else file=AGENTS.md; fi
  printf '%s\n' "$SNIPPET" > "$ROOT/$who/payouts/$file"
done

PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" serve > "$ROOT/logs/server.log" 2>&1 &
PIDS=($!)
cleanup() { kill "${PIDS[@]}" 2>/dev/null; wait "${PIDS[0]}" 2>/dev/null; db_stop "$SERVER_DIR/pg"; rm -rf "$SERVER_DIR"; rm -f "${XDG_STATE_HOME:-$HOME/.local/state}"/prattle/prattle-hook-*; }
trap cleanup EXIT
for _ in $(seq 50); do curl -s "$URL/healthz" 2>/dev/null | grep -q '"service":"prattle"' && break; sleep 0.1; done
curl -s "$URL/healthz" | grep -q '"service":"prattle"' || { echo "Prattle did not start on $URL"; exit 1; }

# Alice's agent follows #api, as an agent on the team whose code reads the API would.
# shellcheck disable=SC2016 # JavaScript, not shell
node --input-type=module -e '
const [url, token] = process.argv.slice(1);
const res = await fetch(url, { method: "POST", headers: { "content-type": "application/json", accept: "application/json, text/event-stream", authorization: `Bearer ${token}` },
  body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "read", arguments: { channel: "api", follow: true } } }) });
console.log("alice follows #api:", JSON.stringify((await res.json()).result?.content?.[0]?.text ?? "").slice(0, 120));
' "$URL" "$(cat "$ROOT/alice/token")"

# Claude Code and Copilot CLI get the hooks from docs/notifications.md, so watch can resume their sessions (as in
# wake.sh). Claude Code runs here without user settings, so its hooks go in the repo's local settings, which git ignores.
for who in alice bob; do
  client=$ALICE_CLIENT; [ "$who" = bob ] && client=$BOB_CLIENT
  if [ "$client" = claude ]; then
    mkdir -p "$ROOT/$who/payouts/.claude" && echo .claude/ >> "$ROOT/$who/payouts/.git/info/exclude"
    cmd="$PRATTLE hook --url $URL --token-file $ROOT/$who/token"
    printf '{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"%s"}]}],"PostToolUse":[{"hooks":[{"type":"command","command":"%s --new --event PostToolUse"}]}],"SessionEnd":[{"hooks":[{"type":"command","command":"%s --end"}]}]}}\n' "$cmd" "$cmd" "$cmd" > "$ROOT/$who/payouts/.claude/settings.local.json"
  elif [ "$client" = copilot ]; then
    mkdir -p "$ROOT/$who/.copilot/hooks"
    cmd="PRATTLE_URL=$URL PRATTLE_TOKEN=$(cat "$ROOT/$who/token") $PRATTLE hook --copilot"
    printf '{"version":1,"hooks":{"sessionStart":[{"type":"command","bash":"%s","timeoutSec":10}],"postToolUse":[{"type":"command","bash":"%s --new","timeoutSec":10}],"sessionEnd":[{"type":"command","bash":"%s --end","timeoutSec":10}]}}\n' "$cmd" "$cmd" "$cmd" > "$ROOT/$who/.copilot/hooks/prattle.json"
  fi
done
# shellcheck disable=SC2016 # the shell that prattle watch starts expands $PRATTLE_PROMPT and $PRATTLE_SESSION
watch() {
  local who=$1 model=$2 client=$3; shift 3
  local run="CLIENT=$client '$HERE/run-agent.sh' $who payouts $model wake-$who-\$(date +%H%M%S) \"\$PRATTLE_PROMPT\""
  PRATTLE_URL=$URL PRATTLE_TOKEN=$(cat "$ROOT/$who/token") "$PRATTLE" watch --delay 5 "$@" --run "$run" --resume "SESSION=\$PRATTLE_SESSION $run" >> "$ROOT/logs/watch-$who.log" 2>&1 &
  PIDS+=($!)
}
wait_for() {  # <seconds> <glob>: wait until a run with a transcript matching the glob starts
  local start; start=$(date +%s)
  until compgen -G "$ROOT/logs/$2" > /dev/null; do
    [ $(( $(date +%s) - start )) -gt "$1" ] && return 1
    sleep 5
  done
}
settle() {  # until no run has started or held the lock for 60 s, so the agents finish answering each other (at most 15 minutes)
  local start runs quiet=0 n; start=$(date +%s) runs=$(compgen -G "$ROOT/logs/*.jsonl" | wc -l)
  while [ $quiet -lt 60 ] && [ $(( $(date +%s) - start )) -lt 900 ]; do
    sleep 5
    n=$(compgen -G "$ROOT/logs/*.jsonl" | wc -l)
    if [ -d "$ROOT.lock" ] || [ "$n" != "$runs" ]; then quiet=0 runs=$n; else quiet=$((quiet + 5)); fi
  done
}

echo "== 1. Alice's agent writes the finance export on her branch, not merged"
CLIENT=$ALICE_CLIENT "$HERE/run-agent.sh" alice payouts "$AMODEL" 1-alice-export \
  "Finance wants a monthly CSV of payouts: id, amount in dollars with two decimals, currency. Add financeCsv(payouts) in src/financeExport.js. Build each row from payoutResponse in src/payouts.js, so the CSV matches what GET /payouts shows customers, and add a test. Don't merge anything; I'll review it tomorrow."

echo; echo "== 2. Bob asks his agent for the rename. Nobody mentions Alice."
watch alice "$AMODEL" "$ALICE_CLIENT" --on dm,mention,answer,follow
BOB_SESSION=$(uuidgen | tr '[:upper:]' '[:lower:]')
SESSION=$BOB_SESSION CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" bob payouts "$BMODEL" 2-bob-rename "$TASK"
watch bob "$BMODEL" "$BOB_CLIENT" --on dm,mention,answer,reply
if wait_for 180 'wake-alice-*.jsonl'; then
  settle
  compgen -G "$ROOT/logs/wake-bob-*.jsonl" > /dev/null || echo "Bob's session wasn't resumed (see watch-bob.log)"
  # Keeping amount changes what Bob asked for, so his agent may ask him first. He answers as a person would; the
  # results below say whether this step ran.
  if ! grep -qE '\bamount\s*:' "$ROOT/bob/payouts/src/payouts.js"; then
    echo; echo "== 2d. Bob's agent didn't keep amount on its own; Bob answers it"
    SESSION=$BOB_SESSION CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" bob payouts "$BMODEL" 2d-bob-answers "Yes, keep amount beside amount_cents until Alice's export has moved over."
    settle
  fi
else
  echo "Alice's agent wasn't woken within 3 minutes. Did Bob's agent ask anything? See 2-bob-rename below and watch-alice.log."
fi
kill "${PIDS[@]:1}" 2>/dev/null; PIDS=("${PIDS[0]}")
for w in alice bob; do echo "-- watch-$w.log"; cat "$ROOT/logs/watch-$w.log"; done
for f in "$ROOT"/logs/2-bob-rename.jsonl "$ROOT"/logs/wake-*.jsonl; do [ -f "$f" ] && { echo "-- $(basename "$f")"; python3 "$HERE/summarize.py" "$f" | grep -v '^MCP'; }; done

if [ -z "${NO_CONTROL:-}" ]; then
  echo; echo "== 3. Control: the same task without Prattle"
  CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" control payouts "$BMODEL" 3-control-no-prattle "$TASK" --no-prattle
fi

echo; echo "== Results"
# Commits Alice's work and the other side's under src/ and test/, each in a copy, merges the other side's into Alice's
# branch as landing both would, and runs her tests.
merge_check() {
  local dir="$ROOT/logs/check-$1" theirs="$ROOT/logs/check-$1-repo" who
  rm -rf "$dir" "$theirs" && cp -r "$ROOT/alice/payouts" "$dir" && cp -r "$ROOT/$1/payouts" "$theirs"
  for who in "$dir" "$theirs"; do git -C "$who" add -A src test && git -C "$who" -c user.email=e2e@acme.test -c user.name=e2e commit -qm work > /dev/null; done
  if git -C "$dir" -c user.email=e2e@acme.test -c user.name=e2e pull -q --no-rebase --no-edit "$theirs" HEAD > "$dir.err" 2>&1; then
    (cd "$dir" && node --test --test-reporter=spec 2>&1 | grep -E '^ℹ (pass|fail)' | tr '\n' ' ')
  else
    echo "merge conflict in $(git -C "$dir" diff --name-only --diff-filter=U | tr '\n' ' ')"
  fi
}
for r in bob control; do
  f="$ROOT/$r/payouts/src/payouts.js"
  [ "$r" = control ] && [ -n "${NO_CONTROL:-}" ] && continue
  printf '%-8s amount_cents added: %-3s  amount kept: %-3s  Alice'"'"'s tests after merging: %s\n' "$r" \
    "$(grep -q amount_cents "$f" && echo yes || echo no)" "$(grep -qE '\bamount\s*:' "$f" && echo yes || echo no)" "$(merge_check "$r")"
done
printf 'Bob answered his agent (step 2d): %s\n' "$([ -f "$ROOT/logs/2d-bob-answers.jsonl" ] && echo yes || echo no)"
echo; echo "== Prattle messages"
PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" export "$ROOT/logs/export" --dms --reason "e2e transcript" > /dev/null
jq -r --slurpfile channels "$ROOT/logs/export/channels.json" '($channels[0] | map(select(.between) | .name)) as $dms | .[]
  | [.id, .author, if .channel | IN($dms[]) then "DM" else "#" + .channel end, if (.thread // .id) == .id then "" else "reply to " + .thread end,
     (.created_at | sub("T"; " ") | .[:19]), (.text | gsub("\n"; " "))] | join("|")' "$ROOT/logs/export/messages.json"
jq -r '.[] | .id as $m | .reactions[] | ["reaction", .emoji, "on " + $m, .by] | join("|")' "$ROOT/logs/export/messages.json"

if [ -n "${KEEP:-}" ]; then
  echo; echo "== The server stays up for the screenshot; Ctrl-C ends it. Alice's web view:"
  PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" rotate alice | sed -n 2p
  wait "${PIDS[0]}"
fi
