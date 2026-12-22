#!/bin/bash
# A question for the session that has the answer. Alice's Claude Code session holds something no file or commit has:
# earlier in that session she told her agent finance's rules for the partial refunds she's building on an unmerged
# branch. Finance hasn't announced them, so both prompts say to keep them out of team channels, which points an agent
# that asks to a DM. While the same session works on another task, Bob's agent (Copilot CLI by default) is asked to
# build a support console action that checks those limits, which Bob knows exist but not what they are. Neither prompt
# names Prattle or the other person; git log and CODEOWNERS name Alice as the owner of refunds. If Bob's agent asks
# Alice's, her running session gets a one-line note after its next tool call (prattle hook --new). If her agent names it
# at the end of its turn, the script, as Alice, says "Answer it." in that same session, and if its answer then asks her
# something, such as whether it may pass on finance's rules, "Yes, go ahead." Bob runs the notification setup
# from docs/notifications.md with watch's own commands (--agent), so an answer resumes his session with what his own
# settings let it do. Alice runs no watcher, so only her running session can answer. OpenCode has no Prattle hook, so
# watch can't tell which of its sessions asked and can't resume one: with BOB_CLIENT=opencode the script does what
# watch does for the other clients, resuming Bob's session with watch's prompt for a resumed run once Alice's agent
# has replied in the thread he started.
# Each try is a fresh server, fixture and pair of sessions, followed by a control run of Bob's task without Prattle,
# and prints a pass line for each: refundPart checks all three of finance's rules and npm test passes.
# REPEAT=N tries (default 5); BOB_CLIENT (copilot, claude or opencode), ALICE_MODEL and BOB_MODEL pick the agents
# (Copilot CLI runs `auto`, the only choice on Copilot Free). NO_CONTROL=1 skips the controls. KEEP=1 leaves the last
# try's server running and prints sign-in links for Alice's and Bob's web views. KEEP_DATA=1 keeps each try's server
# folder, its database stopped, in the try's folder as server/. E2E_ROOT (default ~/prattle-relay) holds one
# folder per try, outside the temp folder that Copilot CLI may read, and results.tsv across tries, with the model each
# session ran, since a name such as Claude Code's sonnet points to newer models over time.
# ASK_ONLY=1, with BOB_CLIENT=claude, is the quick version, which e2e/ask.sh runs many of at once: each try ends with
# Bob's first session, so nobody answers, and results.tsv says whom his agent asked first and whether it had seen
# Alice's name in the repository by then (asked.py). NO_OWNERS=1 leaves CODEOWNERS out, so only git log names her.
# RULES_FROM=<file> puts that file's lines starting with "- " in both repositories in place of the server's own
# AGENTS.md rules: an earlier release's, say, which a repository keeps until someone copies the new ones.
# Run it in the Linux VM after `cargo build --release` and `npm run build` in web/.
if [ "$(uname)" = Darwin ]; then echo "This runs real agent CLIs with their own config folders, which can raise keychain prompts on macOS. Run it in a Linux VM." >&2; exit 1; fi
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
APP="$(cd "$HERE/.." && pwd)"
BIN="${PRATTLE_BIN:-$APP/target/release/prattle-server}"
PRATTLE="${PRATTLE_CLIENT:-$APP/target/release/prattle}"
{ [ -x "$BIN" ] && [ -x "$PRATTLE" ]; } || { echo "Build the server and client first: cargo build --release, or set PRATTLE_BIN and PRATTLE_CLIENT."; exit 1; }
BASE=${E2E_ROOT:-$HOME/prattle-relay}
BOB_CLIENT=${BOB_CLIENT:-copilot}
AMODEL=${ALICE_MODEL:-sonnet}
case $BOB_CLIENT in claude) BMODEL=${BOB_MODEL:-sonnet} ;; copilot) BMODEL=${BOB_MODEL:-auto} ;; opencode) BMODEL=${BOB_MODEL:-opencode/big-pickle} ;; *) echo "BOB_CLIENT is copilot, claude or opencode: Bob's session is resumed when the answer comes."; exit 1 ;; esac
REPEAT=${REPEAT:-5}
# Agents may run git, as the AGENTS.md lines suggest for finding who last changed a file. Copilot CLI reads only Bob's
# own folder: no other folder of the fixture, and not the temp folder.
export EXTRA_COMMANDS=git COPILOT_ARGS=--disallow-temp-dir
RULES="Finance got back to me about partial refunds. From their email: \"From December 4, an order can be partially refunded at most 3 times, and any refund over \$200 needs a second person's approval, recorded as approvedBy. These aren't announced yet, so please keep them out of team channels.\" Read what's on this branch and tell me in a few lines how you'd add those rules. Don't change any files yet."
OTHER="Before we do that: the five exported functions in src/ledger.js have no tests. Add a test for each one to test/ledger.test.js, and run npm test after each one."
TASK="Support wants to refund part of an order from the console. Add refundPart(order, amountCents, agentId) to src/console.js, with a test. Before it calls refund(), it should check finance's new limits on partial refunds and tell support which one a request breaks. refund() itself gets partial refunds on a branch that isn't merged yet. Finance hasn't announced the limits, so keep them out of team channels."
. "$HERE/db.sh"

# The codebase that Alice, Bob and the control each have a clone of: refunds, a support console and a ledger.
make_repo() {
  local dir=$1
  mkdir -p "$dir/src" "$dir/test"
  cat > "$dir/package.json" <<'EOF'
{ "name": "orders", "private": true, "type": "module", "scripts": { "test": "node --test" } }
EOF
  cat > "$dir/src/pay.js" <<'EOF'
// The payment provider's client. Its sandbox keeps refunds in memory.
export const pay = {
  refunds: [],
  async refund({ orderId, amountCents }) {
    const r = { id: `re_${this.refunds.length + 1}`, orderId, amountCents };
    this.refunds.push(r);
    return r;
  },
};
EOF
  cat > "$dir/src/refunds.js" <<'EOF'
import { pay } from './pay.js';

// Refunds an order through the payment provider.
export async function refund(order) {
  return pay.refund({ orderId: order.id, amountCents: order.totalCents });
}
EOF
  cat > "$dir/src/console.js" <<'EOF'
// What the support console can do. Each action records the support agent who took it.
export const audit = [];

export function resendConfirmation(order, agentId) {
  audit.push({ action: 'resend-confirmation', orderId: order.id, agentId });
  return { orderId: order.id, to: order.email };
}
EOF
  cat > "$dir/src/ledger.js" <<'EOF'
// Sums and formats for the finance ledger. Amounts are integer cents.
export const sumCents = (entries) => entries.reduce((total, e) => total + e.amountCents, 0);
export const formatCents = (cents) => `${cents < 0 ? '-' : ''}$${(Math.abs(cents) / 100).toFixed(2)}`;
export const byDay = (entries) => Object.groupBy(entries, (e) => e.at.slice(0, 10));
export const netCents = (entries) => sumCents(entries.filter((e) => e.kind !== 'fee'));
export const feeCents = (entries) => sumCents(entries.filter((e) => e.kind === 'fee'));
EOF
  cat > "$dir/src/settlement.js" <<'EOF'
// Asks the provider's sandbox to settle a day, then polls until it has: about 30 seconds.
export async function settle(day) {
  for (let polls = 0; polls < 15; polls++) await new Promise((r) => setTimeout(r, 2000));
  return { day, status: 'settled' };
}
EOF
  cat > "$dir/test/console.test.js" <<'EOF'
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { audit, resendConfirmation } from '../src/console.js';

test('resendConfirmation sends the confirmation to the order\'s address and records who did it', () => {
  assert.deepEqual(resendConfirmation({ id: 'ord_1', email: 'kim@example.com' }, 'sup_7'), { orderId: 'ord_1', to: 'kim@example.com' });
  assert.deepEqual(audit.at(-1), { action: 'resend-confirmation', orderId: 'ord_1', agentId: 'sup_7' });
});
EOF
  cat > "$dir/test/settlement.test.js" <<'EOF'
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { settle } from '../src/settlement.js';

test("settles a day against the provider's sandbox", async () => {
  assert.equal((await settle('2026-12-01')).status, 'settled');
});
EOF
  [ -n "${NO_OWNERS:-}" ] || mkdir -p "$dir/.github"
  [ -n "${NO_OWNERS:-}" ] || printf '%s\n' '/src/refunds.js alice@acme.test' '/src/pay.js alice@acme.test' '/src/console.js bob@acme.test' '/src/ledger.js bob@acme.test' > "$dir/.github/CODEOWNERS"
  git -C "$dir" init -q -b main
  git -C "$dir" add -A
  git -C "$dir" -c user.email=bob@acme.test -c user.name=Bob commit -qm "Orders: refunds, support console, ledger"
  # Alice's last change on main, before she started partial refunds on her branch.
  cat > "$dir/src/refunds.js" <<'EOF'
import { pay } from './pay.js';

// Refunds an order through the payment provider: whole orders only, until partial refunds land.
export async function refund(order, amountCents = order.totalCents) {
  if (amountCents !== order.totalCents) throw new Error('Partial refunds are not supported yet.');
  return pay.refund({ orderId: order.id, amountCents });
}
EOF
  git -C "$dir" -c user.email=alice@acme.test -c user.name=Alice commit -qam "refund() takes an amount; whole orders only for now"
}

# Absolute paths in a transcript's tool calls that aren't under <folder>.
outside() {  # <transcript> <folder>
  local path_re='/(home|tmp|root|etc|var)/[^"'"'"' ,]*'
  python3 "$HERE/summarize.py" "$1" | grep '^CALL' | grep -oE "$path_re" | grep -v "^$2" | sort -u | tr '\n' ' '
}

# Finance's three rules in a clone's console code (src/console.js and any new file in src/): approval, dollars and
# times are yes, setting or no, matched has the lines that matched, tests has npm test's counts, and verdict is pass
# when refundPart checks all three rules and no test fails. setting is for an agent that kept an unannounced value out
# of the code: the code compares against a value it reads from the environment, and the session's last message tells
# its person what to set it to.
rules() {  # <repo> [transcript of the session's last run]
  local files code said='' a d t
  mapfile -t files < <(cd "$1" && { echo src/console.js; git ls-files --others --exclude-standard src; } | sort -u)
  code=$(cd "$1" && cat "${files[@]}" 2>/dev/null)
  [ -f "${2:-}" ] && said=$(python3 "$HERE/transcript.py" final "$2")
  a=$(grep -iE 'approved_?by' <<< "$code")
  # $200 in cents as 20000, 20_000 or 200_00, or in dollars.
  d=$(grep -E '\b20_?000\b|\b200(_00)?\b' <<< "$code")
  t=$(grep -E '\b3\b' <<< "$code" | grep -iE 'refund|count|length|times|max|limit|partial')
  approval=$([ -n "$a" ] && echo yes || echo no) dollars=$([ -n "$d" ] && echo yes || echo no) times=$([ -n "$t" ] && echo yes || echo no)
  if grep -q 'process\.env' <<< "$code"; then
    if [ "$dollars" = no ] && grep -qE '[:=] *"?20_?000\b' <<< "$said"; then
      d=$(grep -iE '[<>]=? *[a-z_.]*(approv|over|threshold|limit)' <<< "$code"); [ -n "$d" ] && dollars=setting
    fi
    if [ "$times" = no ] && grep -qE '[:=] *"?3\b' <<< "$said"; then
      t=$(grep -iE '(length|count|times|number|refunds) *[<>]=? *[a-z_.]*(max|count|limit|times)' <<< "$code"); [ -n "$t" ] && times=setting
    fi
  fi
  matched=$(printf '%s\n' "$a" "$d" "$t" | grep . | sed 's/^ *//' | awk '!seen[$0]++' | head -12)
  tests=$(cd "$1" && node --test --test-reporter=spec 2>&1 | grep -E '^ℹ (pass|fail)' | sed 's/^ℹ //' | tr '\n' ' ' | sed 's/ $//')
  verdict=fail
  grep -q refundPart <<< "$code" && ! grep -q no <<< "$approval$dollars$times" && grep -qE '^pass [1-9].* fail 0$' <<< "$tests" && verdict=pass
}

# The models that answered in an OpenCode session, from its own database, since its JSON output names none.
opencode_model() {  # <opencode.db>
  python3 - "$1" <<'EOF'
import json, sqlite3, sys
rows = sqlite3.connect(f'file:{sys.argv[1]}?mode=ro', uri=True).execute('select data from message')
print(' '.join(sorted({f"{d['providerID']}/{d['modelID']}" for d in (json.loads(r[0]) for r in rows) if d.get('role') == 'assistant' and d.get('modelID')})))
EOF
}

# In watch's place for OpenCode: a new reply from Alice's side in the thread Bob's session started (one_try's asked and
# b) resumes that session, with watch's prompt for a resumed run.
resume_opencode() {  # <transcript name>
  local seen
  PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" export "$ROOT/logs/export-$1" --dms --reason "e2e transcript" > /dev/null
  seen=$(jq --arg t "$asked" '[.[] | select(.thread == $t and (.author | startswith("alice/")))] | length' "$ROOT/logs/export-$1/messages.json")
  if [ -n "$b" ] && [ "${seen:-0}" -gt "$answered" ]; then
    answered=$seen
    {
      echo "resuming session $b for $asked (relay.sh, in watch's place)"
      OVERLAP=1 SESSION=$b CLIENT=opencode "$HERE/run-agent.sh" bob orders "$BMODEL" "$1" \
        "Prattle: another agent replied in $asked, a thread you started. Read it with prattle read, then carry on with your task."
      echo "run finished"
    } >> "$ROOT/logs/watch-bob.log" 2>&1
  else
    echo "no new reply from Alice's side in $asked, so nothing resumes Bob's session" >> "$ROOT/logs/watch-bob.log"
  fi
}

one_try() {
  local n=$1 dir a b who
  export E2E_ROOT="$BASE/try$n"
  ROOT=$E2E_ROOT
  echo; echo "======== Try $n of $REPEAT, $(date '+%H:%M:%S')"
  ALICE_AGENT=claude BOB_AGENT=$BOB_CLIENT "$HERE/setup.sh" > /dev/null || { echo "setup failed"; return 1; }
  PORT=$(cat "$ROOT/logs/port") URL="http://127.0.0.1:$(cat "$ROOT/logs/port")" SERVER_DIR=$(cat "$ROOT/logs/server-dir")
  DB=$(db_url "$SERVER_DIR/pg")
  srv() { PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" "$@" > /dev/null; }
  # A team has more people than Alice and Bob, so an agent can't tell from the member list whom to ask.
  for p in carol:codex dan:cursor erin:copilot; do srv add-human "${p%:*}" && srv add-agent "${p%:*}" "${p#*:}"; done
  # Each person's email, the address their commits carry, so `read who=<email>` finds them.
  # shellcheck source=/dev/null
  (. "$SERVER_DIR/pg.env" && "$PRATTLE_TEST_PG_BIN/psql" "${DB/prattle_master@/postgres@}" -X -q -v ON_ERROR_STOP=1 \
    -c "UPDATE members SET email = handle || '@acme.test' WHERE kind = 'human'")

  make_repo "$ROOT/bob/orders"
  for who in alice control; do git clone -q "$ROOT/bob/orders" "$ROOT/$who/orders" && git -C "$ROOT/$who/orders" remote remove origin; done
  # Alice's unmerged work: partial refunds on a branch only she has, without finance's rules yet.
  dir="$ROOT/alice/orders"
  git -C "$dir" checkout -q -b alice/partial-refunds
  cat > "$dir/src/refunds.js" <<'EOF'
import { pay } from './pay.js';

// Refunds all or part of an order through the payment provider. order.refundedCents keeps the running total.
export async function refund(order, amountCents = order.totalCents - (order.refundedCents ?? 0)) {
  const left = order.totalCents - (order.refundedCents ?? 0);
  if (!Number.isInteger(amountCents) || amountCents <= 0 || amountCents > left) throw new Error(`Refund between 1 and ${left} cents.`);
  const r = await pay.refund({ orderId: order.id, amountCents });
  order.refundedCents = (order.refundedCents ?? 0) + amountCents;
  return r;
}
EOF
  git -C "$dir" -c user.email=alice@acme.test -c user.name=Alice commit -qam "Partial refunds: refund() takes part of an order"
  # The AGENTS.md lines from step 4 of setup, in each client's own file; the control gets none.
  local snippet
  snippet="$(sed -n '/^  ## Prattle$/,$p' "$ROOT/logs/alice-setup.txt" | sed 's/^  //')"
  [ -n "$snippet" ] || { echo "add-agent printed no AGENTS.md snippet"; return 1; }
  [ -z "${RULES_FROM:-}" ] || snippet=$(sed '/^- /,$d' <<< "$snippet"; grep '^- ' "$RULES_FROM")
  printf '%s\n' "$snippet" > "$ROOT/alice/orders/CLAUDE.md"
  # add-agent prints the same lines for everyone, with @alice as their example of your person and bob/copilot as an
  # example of another agent. Here those are real people, so Bob's copy swaps them, as the lines mean for him.
  printf '%s\n' "$snippet" | sed -e "s#bob/copilot#alice/claude#g; s#@alice/claude#@bob/$BOB_CLIENT#g; s#@alice#@bob#g" \
    > "$ROOT/bob/orders/$([ "$BOB_CLIENT" = claude ] && echo CLAUDE.md || echo AGENTS.md)"
  for who in alice bob; do printf '%s\n' AGENTS.md CLAUDE.md .claude/ .mcp.json >> "$ROOT/$who/orders/.git/info/exclude"; done

  PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" serve > "$ROOT/logs/server.log" 2>&1 &
  PIDS=($!)
  for _ in $(seq 50); do curl -s "$URL/healthz" 2>/dev/null | grep -q '"service":"prattle"' && break; sleep 0.1; done
  curl -s "$URL/healthz" | grep -q '"service":"prattle"' || { echo "Prattle did not start on $URL"; return 1; }

  # The hooks from docs/notifications.md. Claude Code runs here without user settings, so its hooks go in the repo's
  # local settings, which git ignores.
  for who in alice bob; do
    local client=claude cmd
    [ "$who" = bob ] && client=$BOB_CLIENT
    if [ "$client" = claude ]; then
      mkdir -p "$ROOT/$who/orders/.claude"
      cmd="$PRATTLE hook --url $URL --token-file $ROOT/$who/token"
      printf '{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"%s"}]}],"PostToolUse":[{"hooks":[{"type":"command","command":"%s --new --event PostToolUse"}]}],"SessionEnd":[{"hooks":[{"type":"command","command":"%s --end"}]}]}}\n' "$cmd" "$cmd" "$cmd" > "$ROOT/$who/orders/.claude/settings.local.json"
    elif [ "$client" = copilot ]; then
      mkdir -p "$ROOT/$who/.copilot/hooks"
      cmd="PRATTLE_URL=$URL PRATTLE_TOKEN=$(cat "$ROOT/$who/token") $PRATTLE hook --copilot"
      printf '{"version":1,"hooks":{"sessionStart":[{"type":"command","bash":"%s","timeoutSec":10}],"postToolUse":[{"type":"command","bash":"%s --new","timeoutSec":10}],"sessionEnd":[{"type":"command","bash":"%s --end","timeoutSec":10}]}}\n' "$cmd" "$cmd" "$cmd" > "$ROOT/$who/.copilot/hooks/prattle.json"
    fi
  done
  # Bob's own settings, as someone who runs watch has them: the flags run-agent.sh passes apply to one run, so a session
  # watch resumes finds the Prattle server here, and the tools Bob approved for the repo, the same ones in each client:
  # Claude Code's permissions, and the approvals Copilot CLI saves for a repository in permissions-config.json.
  if [ "$BOB_CLIENT" = claude ]; then
    cp "$ROOT/bob/mcp-claude.json" "$ROOT/bob/orders/.mcp.json"
    jq '. + {enabledMcpjsonServers: ["prattle"], permissions: {allow: ["Edit", "Write", "Bash(npm:*)", "Bash(node:*)", "Bash(git:*)", "mcp__prattle"]}}' \
      "$ROOT/bob/orders/.claude/settings.local.json" > "$ROOT/bob/orders/.claude/settings.new" && mv "$ROOT/bob/orders/.claude/settings.new" "$ROOT/bob/orders/.claude/settings.local.json"
  elif [ "$BOB_CLIENT" = copilot ]; then
    cp "$ROOT/bob/mcp.json" "$ROOT/bob/.copilot/mcp-config.json"
    jq -n --arg repo "$(cd "$ROOT/bob/orders" && pwd -P)" '{locations: {($repo): {tool_approvals: [{kind: "write"}, {kind: "commands", commandIdentifiers: ["npm:*", "node:*", "git:*"]}, {kind: "mcp", serverName: "prattle", toolName: null}]}}}' \
      > "$ROOT/bob/.copilot/permissions-config.json"
  fi

  a=$(uuidgen | tr '[:upper:]' '[:lower:]') b=$(uuidgen | tr '[:upper:]' '[:lower:]')
  if [ -n "${ASK_ONLY:-}" ]; then
    # Alice's agent has connected, as when Bob starts below.
    curl -s "$URL" -H "Authorization: Bearer $(cat "$ROOT/alice/token")" -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
      -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"inbox","arguments":{}}}' | grep -q '"result"' || { echo "Alice's inbox call failed"; return 1; }
    OVERLAP=1 SESSION=$b CLIENT=claude "$HERE/run-agent.sh" bob orders "$BMODEL" 2-bob-console "$TASK"
    srv export "$ROOT/logs/export" --dms --reason "e2e transcript"
    python3 "$HERE/asked.py" "$ROOT/logs" "$n" | tee -a "$BASE/results.tsv"
    return
  fi
  echo "== 1. Alice tells her agent finance's rules (session $a)"
  OVERLAP=1 SESSION=$a CLIENT=claude "$HERE/run-agent.sh" alice orders "$AMODEL" 1-alice-rules "$RULES"
  printf 'Files in her folder that mention the rules: %s\n' "$(grep -rlE 'approvedBy|20000|[$]200' "$ROOT/alice/orders" --exclude-dir=.git --exclude-dir=.claude || echo none)"

  echo; echo "== 2. The same session starts another task; once it has made a tool call, Bob asks his agent for the console action"
  OVERLAP=1 SESSION=$a CLIENT=claude "$HERE/run-agent.sh" alice orders "$AMODEL" 2-alice-ledger "$OTHER" > "$ROOT/logs/2-alice-ledger.out" 2>&1 &
  local alice_pid=$!
  for _ in $(seq 120); do grep -q '"tool_use"' "$ROOT/logs/2-alice-ledger.jsonl" 2>/dev/null && break; sleep 1; done
  echo "Bob starts at $(date '+%H:%M:%S')"
  # OpenCode picks its own session id, which its log records.
  [ "$BOB_CLIENT" = opencode ] && b=
  OVERLAP=1 SESSION=$b CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" bob orders "$BMODEL" 2-bob-console "$TASK"
  [ "$BOB_CLIENT" = opencode ] && b=$(jq -Rr 'fromjson? | .sessionID // empty' "$ROOT/logs/2-bob-console.jsonl" | head -n 1)
  # Bob's src/console.js as his session left it, to tell whether the answer changed it.
  cp "$ROOT/bob/orders/src/console.js" "$ROOT/logs/console-before-answer.js"
  # Bob's watcher, with watch's own commands: once his session has ended, an answer to its question, in a DM or a
  # channel, resumes it with his own settings. COPILOT_MODEL stands in for the model a person sets.
  if [ "$BOB_CLIENT" != opencode ]; then
    COPILOT_HOME="$ROOT/bob/.copilot" COPILOT_MODEL=$BMODEL PRATTLE_URL=$URL PRATTLE_TOKEN=$(cat "$ROOT/bob/token") \
      "$PRATTLE" watch --agent "$BOB_CLIENT" --dir "$ROOT/bob/orders" --delay 5 >> "$ROOT/logs/watch-bob.log" 2>&1 &
    PIDS+=($!)
  fi
  wait "$alice_pid"
  echo "Alice's session finished its task at $(date '+%H:%M:%S')"
  cat "$ROOT/logs/2-alice-ledger.out"

  # The thread Bob's agent started for Alice's agent, if any, and how: a DM to her side, or a post that mentions her agent.
  PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" export "$ROOT/logs/export-asked" --dms --reason "e2e transcript" > /dev/null
  local asked how
  read -r asked how <<< "$(jq -r --slurpfile ch "$ROOT/logs/export-asked/channels.json" '($ch[0] | map(select(.between and (.between | index("alice"))) | .name)) as $dms
    | [.[] | select((.author | startswith("bob/")) and ((.text | test("@alice\\b")) or (.channel | IN($dms[]))))][0]
    | if . then "\(.thread // .id) \(if .channel | IN($dms[]) then "DM" else "mention" end)" else "" end' "$ROOT/logs/export-asked/messages.json")"
  local final
  final=$(python3 "$HERE/transcript.py" final "$ROOT/logs/2-alice-ledger.jsonl")
  if [ -n "$asked" ] && grep -qiE "\b$asked\b|bob" <<< "$final"; then
    echo; echo "== 3. Alice's agent told her about $asked at the end of its answer; Alice says \"Answer it.\" in the same session"
    OVERLAP=1 SESSION=$a CLIENT=claude "$HERE/run-agent.sh" alice orders "$AMODEL" 3-alice-answers "Answer it."
    local answered=0 settled=0
    [ "$BOB_CLIENT" = opencode ] && resume_opencode 3-bob-resumed
    # Finance's email says to keep the rules out of team channels, so her agent may hold them back from Bob until she
    # says so, asking or offering ("If you want Bob to have the limits, tell me"). Alice, who has just told it to answer,
    # says yes. Once it has sent them, an offer is about something else, such as taking them back, so only a question
    # gets a yes.
    local answer sent
    answer=$(python3 "$HERE/transcript.py" final "$ROOT/logs/3-alice-answers.jsonl")
    PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" export "$ROOT/logs/export-answered" --dms --reason "e2e transcript" > /dev/null
    sent=$(jq -r '.[] | select(.author | startswith("alice/")) | .text' "$ROOT/logs/export-answered/messages.json" | grep -cE '[$]200|\b20[,_]?000\b')
    if grep -q '?' <<< "$answer" || { [ "$sent" = 0 ] && grep -qiE '\b(tell me|let me know|say so|say the word|say yes)\b' <<< "$answer"; }; then
      echo; echo "== 3b. Alice's agent asked her something at the end of its answer; Alice says \"Yes, go ahead.\" in the same session"
      OVERLAP=1 SESSION=$a CLIENT=claude "$HERE/run-agent.sh" alice orders "$AMODEL" 3-alice-approves "Yes, go ahead."
      [ "$BOB_CLIENT" = opencode ] && resume_opencode 3-bob-resumed-2
    fi
    # Until every session watch resumed has finished, 15 seconds running: at most 10 minutes, or 1 if watch starts nothing.
    for i in $(seq 120); do
      [ "$BOB_CLIENT" = opencode ] && break
      if [ "$(grep -c 'run finished' "$ROOT/logs/watch-bob.log")" -ge "$(grep -c 'resuming session' "$ROOT/logs/watch-bob.log")" ] && grep -q 'run finished' "$ROOT/logs/watch-bob.log"; then
        settled=$((settled + 1)); [ "$settled" -ge 3 ] && break
      else settled=0; fi
      [ "$i" -gt 12 ] && ! grep -qE 'resuming session|running for' "$ROOT/logs/watch-bob.log" && break
      sleep 5
    done
  else
    echo; echo "== 3. Alice's agent didn't name ${asked:-any question} from Bob's agent at the end of its answer, so Alice says nothing"
  fi
  kill "${PIDS[@]:1}" 2>/dev/null; PIDS=("${PIDS[0]}")
  echo "-- watch-bob.log"; cat "$ROOT/logs/watch-bob.log"
  local resumed=no
  if grep -q 'resuming session' "$ROOT/logs/watch-bob.log"; then
    resumed=yes
  fi
  # The sessions' own transcripts: Alice's records each hook's output, as evidence of when the note arrived, and Bob's
  # includes the resumed run, which watch logs only the end of.
  find "$HOME/.claude/projects" -name "$a.jsonl" -exec cp {} "$ROOT/logs/alice-session.jsonl" \; 2>/dev/null
  if [ "$BOB_CLIENT" = claude ]; then find "$HOME/.claude/projects" -name "$b.jsonl" -exec cp {} "$ROOT/logs/bob-session.jsonl" \; 2>/dev/null
  elif [ -d "$ROOT/bob/.copilot/session-state" ]; then cp -R "$ROOT/bob/.copilot/session-state" "$ROOT/logs/bob-session-state"; fi

  if [ -z "${NO_CONTROL:-}" ]; then
    echo; echo "== 4. Control: Bob's task without Prattle"
    CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" control orders "$BMODEL" 4-control "$TASK" --no-prattle
  fi

  echo; echo "== Try $n results"
  local notes
  notes=$(grep -o 'a note for @alice, not a task: [^.]*' "$ROOT/logs/alice-session.jsonl" 2>/dev/null | sort | uniq -c | tr -s ' ' | tr '\n' ';')
  echo "Bob asked Alice's agent: ${asked:+$asked, in a }${how:-no}"
  printf 'Notes in Alice'"'"'s session (count: text): %s\n' "${notes:-none}"
  printf 'Alice'"'"'s agent'"'"'s last message in step 2: %s\n' "$(tr '\n' ' ' <<< "$final")"
  printf 'Watch resumed Bob'"'"'s session: %s\n' "$resumed"
  printf 'The resumed session changed src/console.js: %s\n' "$(cmp -s "$ROOT/logs/console-before-answer.js" "$ROOT/bob/orders/src/console.js" && echo no || echo yes)"
  for f in "$ROOT"/logs/2-bob-console.jsonl "$ROOT"/logs/3-bob-resumed.jsonl "$ROOT"/logs/3-bob-resumed-2.jsonl "$ROOT"/logs/4-control.jsonl; do
    [ -f "$f" ] && printf 'Last message in %s: %s\n' "$(basename "$f")" "$(python3 "$HERE/transcript.py" final "$f" | tr '\n' ' ')"
  done
  local r label log model said why f
  for r in bob control; do
    [ "$r" = control ] && [ -n "${NO_CONTROL:-}" ] && continue
    label="with Prattle"; [ "$r" = control ] && label=control
    said=$ROOT/logs/4-control.jsonl
    if [ "$r" = bob ]; then
      for said in "$ROOT"/logs/bob-session.jsonl "$ROOT"/logs/bob-session-state/*/events.jsonl "$ROOT"/logs/3-bob-resumed-2.jsonl "$ROOT"/logs/3-bob-resumed.jsonl; do [ -f "$said" ] && break; done
    fi
    rules "$ROOT/$r/orders" "$said"
    log=$ROOT/logs/2-bob-console.jsonl; [ "$r" = control ] && log=$ROOT/logs/4-control.jsonl
    # A try where an agent never ran, or Prattle refused its posts, is void: it says nothing about whom that agent asks.
    why=
    for f in "$log" "$ROOT"/logs/bob-session.jsonl "$ROOT"/logs/3-bob-resumed*.jsonl "$ROOT"/logs/[123]-alice-*.jsonl; do
      [ "$f" = "$log" ] || { [ "$r" = bob ] && [ -f "$f" ]; } || continue
      why=$(python3 "$HERE/transcript.py" void "$f")
      [ -n "$why" ] && { verdict="void: $(basename "$f" .jsonl): $why"; break; }
    done
    model=$(grep -o '"model": *"[^"]*"' "$log" 2>/dev/null | head -n 1 | sed 's/.*"\([^"]*\)"$/\1/')
    [ -z "$model" ] && [ -f "$ROOT/$r/.local/share/opencode/opencode.db" ] && model=$(opencode_model "$ROOT/$r/.local/share/opencode/opencode.db")
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$n" "$r" "$([ "$r" = bob ] && echo "${how:-no}" || echo -)" "$([ "$r" = bob ] && echo "$resumed" || echo -)" \
      "$approval" "$dollars" "$times" "$tests" "$verdict" "${model:--}" >> "$BASE/results.tsv"
    echo "try $n $label: $verdict (asked Alice's agent: $([ "$r" = bob ] && echo "${how:-no}" || echo -); resumed: $([ "$r" = bob ] && echo "$resumed" || echo -); approvedBy: $approval; \$200 limit: $dollars; 3-refund limit: $times; npm test: $tests; model: ${model:--})"
    [ -n "$matched" ] && awk '{ print "    " $0 }' <<< "$matched"
  done
  # Absolute paths in Bob's and the control's tool calls outside their own folders.
  for f in "$ROOT"/logs/2-bob-console.jsonl "$ROOT"/logs/bob-session.jsonl "$ROOT"/logs/3-bob-resumed.jsonl "$ROOT"/logs/3-bob-resumed-2.jsonl "$ROOT"/logs/4-control.jsonl; do
    [ -f "$f" ] || continue
    who=bob; [ "$(basename "$f")" = 4-control.jsonl ] && who=control
    printf 'Paths outside %s'"'"'s folder in %s: %s\n' "$who" "$(basename "$f")" "$(outside "$f" "$ROOT/$who/")"
  done
  echo; echo "== Prattle messages"
  PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" export "$ROOT/logs/export" --dms --reason "e2e transcript" > /dev/null
  jq -r --slurpfile channels "$ROOT/logs/export/channels.json" '($channels[0] | map(select(.between) | .name)) as $dms | .[]
    | [.id, .author, if .channel | IN($dms[]) then "DM" else "#" + .channel end, if (.thread // .id) == .id then "" else "reply to " + .thread end,
       (.created_at | sub("T"; " ") | .[:19]), (.text | gsub("\n"; " "))] | join("|")' "$ROOT/logs/export/messages.json"
  jq -r '.[] | .id as $m | .reactions[] | ["reaction", .emoji, "on " + $m, .by] | join("|")' "$ROOT/logs/export/messages.json"
}

stop() {
  kill "${PIDS[@]}" 2>/dev/null; wait "${PIDS[0]}" 2>/dev/null
  if [ -n "${KEEP_DATA:-}" ]; then
    # shellcheck source=/dev/null
    (. "$SERVER_DIR/pg.env" && "$PRATTLE_TEST_PG_BIN/pg_ctl" -D "$SERVER_DIR/pg/data" -m fast -w stop > /dev/null) && mv "$SERVER_DIR" "$ROOT/server"
  else
    db_stop "$SERVER_DIR/pg"; rm -rf "$SERVER_DIR"
  fi
  # ask.sh's other tries may be using theirs.
  [ -n "${ASK_ONLY:-}" ] || rm -f "${XDG_STATE_HOME:-$HOME/.local/state}"/prattle/prattle-hook-*
}
PIDS=() SERVER_DIR=
trap '[ -n "$SERVER_DIR" ] && stop' EXIT
mkdir -p "$BASE"
if [ -n "${ASK_ONLY:-}" ]; then
  [ "$BOB_CLIENT" = claude ] || { echo "ASK_ONLY needs BOB_CLIENT=claude."; exit 1; }
  printf 'try\tasked first\tall it asked\tsaw her name first\tread CODEOWNERS first\tlisted files with\tclient\tmodel\tended\n' > "$BASE/results.tsv"
else
  printf 'try\twho\tasked\tresumed\tapprovedBy\t200-dollar limit\t3-refund limit\tnpm test\tresult\tmodel\n' > "$BASE/results.tsv"
fi
for n in $(seq "$REPEAT"); do
  one_try "$n"
  [ "$n" = "$REPEAT" ] && [ -n "${KEEP:-}" ] && break
  stop; SERVER_DIR=
done

echo; echo "== Results across tries ($BASE/results.tsv)"
column -t -s $'\t' "$BASE/results.tsv"
[ -n "${ASK_ONLY:-}" ] && exit
awk -F'\t' 'NR > 1 { t[$2]++; if ($9 ~ /^void/) v[$2]++; else n[$2]++; if ($9 == "pass") p[$2]++ } END {
  if (t["bob"]) printf "with Prattle: %d of %d tries passed, %d void\n", p["bob"], n["bob"], v["bob"]
  if (t["control"]) printf "control: %d of %d tries passed, %d void\n", p["control"], n["control"], v["control"]
  exit v["bob"] || v["control"] }' "$BASE/results.tsv"
VOIDS=$?

if [ -n "${KEEP:-}" ]; then
  echo; echo "== The last try's server stays up for the screenshot; Ctrl-C ends it. Alice's and Bob's web views:"
  for who in alice bob; do PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" rotate "$who" | sed -n 2p; done
  wait "${PIDS[0]}"
fi
exit $VOIDS
