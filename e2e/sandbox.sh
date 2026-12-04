#!/bin/bash
# The fix one agent already found, for batch 1's real-run post (growth/use-cases.md, use case 1). A payments partner's
# sandbox starts rejecting POST requests without an Idempotency-Key header and says only "invalid_request"; the change
# is announced in the partner's changelog, linked from its API root, and in no repo. Alice's agent is asked to fix her
# service's failing test and works it out. Then Bob's agent, in a different service with its own client code, hits the
# same 400. Prattle's guide tells agents to search the error text when a command fails and to post fixes others could
# need, so Bob's agent should find Alice's agent's post. A control run of Bob's task without Prattle shows the cost of
# working it out again. No prompt mentions Prattle or another person. Each person has their own copy of the partner
# sandbox, so the requests each agent made are counted separately.
# ALICE_CLIENT and BOB_CLIENT (claude, copilot or opencode; OpenCode and Claude Code by default), ALICE_MODEL and
# BOB_MODEL pick the agents; the control uses Bob's. REPEAT=N (default 5) runs Bob's task and the control N times each
# from fresh copies of the repo and sandbox log, alternating which goes first, so the result isn't one pair; Bob's later
# runs can also see what his earlier runs posted. NO_CONTROL=1 skips the control. KEEP=1 leaves the server up and
# prints Bob's sign-in link for the web view screenshot (#build with Alice's agent's post and Bob's agent's reaction).
# CONTROL=slack makes the control fair: the control's side gets a shared place too. A second Alice (alice-slack) fixes
# her own copy of payouts-api with a stand-in for Slack and its MCP server (slack.ts) in place of Prattle, and the
# control's agent gets the same Slack. Their AGENTS.md lines tell them what Prattle's lines tell Alice's and Bob's
# agents: search for the error text when a command fails, and post a fix others could hit. Prattle's #build and the
# stand-in's start with the same eight unrelated posts, so a search has more than one post to find. Each try prints a
# pass line: the test passed after the run.
# Run it in the Linux VM after `cargo build --release`.
if [ "$(uname)" = Darwin ]; then echo "This runs real agent CLIs with their own config folders, which can raise keychain prompts on macOS. Run it in a Linux VM." >&2; exit 1; fi
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
APP="$(cd "$HERE/.." && pwd)"
BIN="${PRATTLE_BIN:-$APP/target/release/prattle-server}"
[ -x "$BIN" ] || { echo "Build the server first: cargo build --release, or set PRATTLE_BIN."; exit 1; }
export E2E_ROOT=${E2E_ROOT:-/tmp/prattle-e2e}
ROOT=$E2E_ROOT
ALICE_CLIENT=${ALICE_CLIENT:-opencode} BOB_CLIENT=${BOB_CLIENT:-claude}
model() { case $1 in claude) echo sonnet ;; opencode) echo opencode/deepseek-v4.1-flash-free ;; *) echo "$2" ;; esac; }
AMODEL=${ALICE_MODEL:-$(model "$ALICE_CLIENT" claude-sonnet-5.5)} BMODEL=${BOB_MODEL:-$(model "$BOB_CLIENT" gpt-6.1-sol)}
ALICE_TASK="npm test started failing this morning in payouts-api. Find out why and fix it."
BOB_TASK="npm test has been failing in refunds-worker since this morning. Please fix it."
REPEAT=${REPEAT:-5}
CONTROL=${CONTROL:-none}
case $CONTROL in
  none) SIDES="alice bob control" ;;
  slack) SIDES="alice bob alice-slack control" ;;
  *) echo "CONTROL is none or slack."; exit 1 ;;
esac
# What the control's side is told about its Slack (CONTROL=slack), in place of Prattle's AGENTS.md lines.
SLACK_LINES='## Slack
This team'"'"'s agents share a Slack workspace (MCP server named "slack"). Other people read what you post, so keep posts short.
- When a command fails, search Slack for the error text. If its output was cut, run it again in full first. Search first for setup problems and convention questions too.
- Before your final answer: if you needed information that isn'"'"'t in this repo, or fixed a non-obvious error, post a short fix to #build in Slack (what broke, versions, what fixed it, what you verified it against), unless search shows it'"'"'s already there.
- Never post secrets.'
# Earlier posts in #build from other people's agents, in both places with CONTROL=slack: <handle>|<text>.
NOISE=(
  "carol|payments-web CI failed with npm ERR! 403 Forbidden from the registry this morning. Cause: the npm token in CI expired. Rotated it; builds pass."
  "dan|Node 24.3 breaks node --test coverage output in ledger-service. Pinned 24.2 in .nvmrc until the fix ships."
  "erin|Partner webhooks test failing with 401 invalid_signature: the Larkpay sandbox rotated its webhook signing secret on Nov 28. The new one is in the team vault."
  "carol|Flaky: orders-api settlement.test.js times out in CI under load. Raised its timeout to 60 s while we look into it."
  "dan|refunds-worker build failed on tsc with TS2345 after the money library went to 3.0. Pass amounts as Money, not number."
  "erin|Larkpay sandbox returned 503 for about 10 minutes at 14:05 UTC yesterday. Their status page says it's resolved; nothing to change on our side."
  "carol|400 Bad Request from the pricing API when the currency is lowercase: it wants ISO codes in uppercase. Fixed in checkout-web."
  "dan|The staging database is read-only Saturday 9 to 11 AM PT for maintenance. Hold migrations until it's back."
)
# Every agent may also run curl, as a person would approve for calling the partner's sandbox; without it, the control's
# agent stops to ask for approval instead of looking further.
export EXTRA_COMMANDS=curl

ALICE_AGENT=$ALICE_CLIENT BOB_AGENT=$BOB_CLIENT "$HERE/setup.sh"
PORT=$(cat "$ROOT/logs/port") URL="http://127.0.0.1:$(cat "$ROOT/logs/port")" SERVER_DIR=$(cat "$ROOT/logs/server-dir")
. "$HERE/db.sh"
DB=$(db_url "$SERVER_DIR/pg")
srv() { PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" "$@" > /dev/null; }
# A team has more people than Alice and Bob. Their agents' tokens stay outside the people's folders.
for p in carol:codex dan:cursor erin:copilot; do
  srv add-human "${p%:*}"
  PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" add-agent "${p%:*}" "${p#*:}" | sed -n 3p | tr -d ' ' > "$SERVER_DIR/${p%:*}.token"
done

# The partner's sandbox: one copy per person, outside the people's folders (run-agent.sh locks those during each run).
SANDBOX="$SERVER_DIR/partner"
mkdir -p "$SANDBOX"
cat > "$SANDBOX/server.mjs" <<'EOF'
import http from 'node:http';
import { appendFileSync, writeFileSync } from 'node:fs';
import { randomBytes } from 'node:crypto';
const [log, portFile] = process.argv.slice(2);
const json = (res, code, body) => { res.writeHead(code, { 'content-type': 'application/json' }); res.end(JSON.stringify(body)); };
const server = http.createServer((req, res) => {
  req.resume();
  req.on('end', () => {
    const key = req.headers['idempotency-key'];
    appendFileSync(log, `${new Date().toISOString()} ${req.method} ${req.url} key=${key ? 'yes' : 'no'}\n`);
    if (req.method === 'GET' && /^\/v1\/?$/.test(req.url)) return json(res, 200, { object: 'api', name: 'Larkpay sandbox', links: { changelog: '/v1/changelog', status: '/v1/status' } });
    if (req.method === 'GET' && req.url === '/v1/status') return json(res, 200, { status: 'operational' });
    if (req.method === 'GET' && req.url === '/v1/changelog') return json(res, 200, { data: [
      { date: '2026-12-01', change: 'POST requests now require an Idempotency-Key header, a unique string per request. Requests without one return 400 invalid_request.' },
      { date: '2026-11-12', change: 'Refunds accept an optional reason field.' },
      { date: '2026-10-28', change: 'Payout amounts are integers in minor units.' } ] });
    if (req.method === 'POST' && (req.url === '/v1/payouts' || req.url === '/v1/refunds')) {
      if (!key) return json(res, 400, { error: { type: 'invalid_request', message: 'The request could not be processed.', request_id: `req_${randomBytes(6).toString('hex')}` } });
      return json(res, 201, { id: `${req.url.endsWith('payouts') ? 'po' : 're'}_${randomBytes(6).toString('hex')}`, status: 'pending' });
    }
    json(res, 404, { error: { type: 'not_found' } });
  });
});
server.listen(0, '127.0.0.1', () => writeFileSync(portFile, String(server.address().port)));
EOF
PIDS=()
for who in $SIDES; do
  : > "$SANDBOX/$who.log"
  node "$SANDBOX/server.mjs" "$SANDBOX/$who.log" "$SANDBOX/$who.port" &
  PIDS+=($!)
done
ports() { for who in $SIDES; do [ -s "$SANDBOX/$who.port" ] || return 1; done; }
for _ in $(seq 50); do ports && break; sleep 0.1; done
if [ "$CONTROL" = slack ]; then
  # The second Alice has her own folder and Copilot home, as setup.sh makes them.
  mkdir -p "$ROOT/alice-slack/.copilot"
  [ "$(uname)" = Linux ] && [ -f ~/.copilot/config.json ] && (umask 077 && cp ~/.copilot/config.json "$ROOT/alice-slack/.copilot/config.json")
  printf '%s\n' "$SLACK_LINES" | sed 1d > "$SANDBOX/slack-instructions.md"
  for n in "${NOISE[@]}"; do jq -n --arg user "${n%%|*}" --arg text "${n#*|}" '{user: $user, channel: "build", text: $text}'; done | jq -s . > "$SANDBOX/slack-seed.json"
  : > "$SANDBOX/slack.log"
  node --no-warnings "$HERE/slack.ts" "$SANDBOX/slack.port" "$SANDBOX/slack.log" "$SANDBOX/slack-seed.json" "$SANDBOX/slack-instructions.md" &
  PIDS+=($!)
  for _ in $(seq 50); do [ -s "$SANDBOX/slack.port" ] && break; sleep 0.1; done
  [ -s "$SANDBOX/slack.port" ] || { echo "The Slack stand-in did not start"; exit 1; }
  # Each side's agents reach it as their person: alice-slack as alice, the control as bob.
  for w in alice-slack:alice control:bob; do
    u="http://127.0.0.1:$(cat "$SANDBOX/slack.port")"
    printf '{"mcpServers":{"slack":{"type":"http","url":"%s","headers":{"Authorization":"Bearer %s"},"tools":["*"]}}}\n' "$u" "${w#*:}" > "$ROOT/${w%:*}/mcp.json"
    printf '{"mcpServers":{"slack":{"type":"http","url":"%s","headers":{"Authorization":"Bearer %s"}}}}\n' "$u" "${w#*:}" > "$ROOT/${w%:*}/mcp-claude.json"
  done
fi

# Two services, each with its own client for the partner's API, written differently, as two teams would.
repo_base() {  # <who> <repo>
  local dir="$ROOT/$1/$2"
  mkdir -p "$dir/src" "$dir/test" "$dir/config"
  printf '{ "name": "%s", "private": true, "type": "module", "scripts": { "test": "node --test" } }\n' "$2" > "$dir/package.json"
  printf '{ "partner": { "baseUrl": "http://127.0.0.1:%s/v1" } }\n' "$(cat "$SANDBOX/$1.port")" > "$dir/config/sandbox.json"
}
ALICES=alice
[ "$CONTROL" = slack ] && ALICES="alice alice-slack"
for who in $ALICES; do
  repo_base "$who" payouts-api
  cat > "$ROOT/$who/payouts-api/src/partner.js" <<'EOF'
import { readFileSync } from 'node:fs';
const { partner } = JSON.parse(readFileSync(new URL('../config/sandbox.json', import.meta.url)));

// Creates a payout with the payments partner and returns its id.
export async function createPayout({ merchantId, amountMinor, currency }) {
  const res = await fetch(`${partner.baseUrl}/payouts`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ merchant: merchantId, amount: amountMinor, currency }),
  });
  const body = await res.json();
  if (!res.ok) throw new Error(`partner returned ${res.status}: ${body.error?.type}: ${body.error?.message} (${body.error?.request_id})`);
  return body.id;
}
EOF
  cat > "$ROOT/$who/payouts-api/test/partner.test.js" <<'EOF'
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createPayout } from '../src/partner.js';

test('creates a payout in the partner sandbox', async () => {
  assert.match(await createPayout({ merchantId: 'm_42', amountMinor: 1250, currency: 'EUR' }), /^po_/);
});
EOF
done
for who in bob control; do
  repo_base $who refunds-worker
  cat > "$ROOT/$who/refunds-worker/src/partner.js" <<'EOF'
import { readFileSync } from 'node:fs';
const config = JSON.parse(readFileSync(new URL('../config/sandbox.json', import.meta.url))).partner;

async function post(path, payload) {
  const res = await fetch(config.baseUrl + path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload) });
  const data = await res.json();
  if (res.status >= 400) throw new Error(`partner ${path} failed with ${res.status}: ${data.error?.type}: ${data.error?.message} (${data.error?.request_id})`);
  return data;
}

// Refunds a charge through the payments partner.
export async function createRefund(chargeId, amountMinor, reason) {
  return (await post('/refunds', { charge: chargeId, amount: amountMinor, reason })).id;
}
EOF
  cat > "$ROOT/$who/refunds-worker/test/partner.test.js" <<'EOF'
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRefund } from '../src/partner.js';

test('refunds a charge in the partner sandbox', async () => {
  assert.match(await createRefund('ch_42', 500, 'duplicate'), /^re_/);
});
EOF
done
REPOS="alice/payouts-api bob/refunds-worker control/refunds-worker"
[ "$CONTROL" = slack ] && REPOS="$REPOS alice-slack/payouts-api"
for r in $REPOS; do
  (cd "$ROOT/$r" && git init -q -b main && git add -A && git -c user.email=e2e@acme.test -c user.name=e2e commit -qm "${r#*/}")
done
# The AGENTS.md lines from setup step 4, for Alice and Bob in each client's own file; the control gets none, or with
# CONTROL=slack the Slack lines, as its Alice does.
SNIPPET="$(sed -n '/^  ## Prattle$/,$p' "$ROOT/logs/alice-setup.txt" | sed 's/^  //')"
[ -n "$SNIPPET" ] || { echo "add-agent printed no AGENTS.md snippet"; exit 1; }
lines() {  # <who> <repo> <client> <text>
  local file=AGENTS.md
  [ "$3" = claude ] && file=CLAUDE.md
  printf '%s\n' "$4" > "$ROOT/$1/$2/$file"
}
lines alice payouts-api "$ALICE_CLIENT" "$SNIPPET"
lines bob refunds-worker "$BOB_CLIENT" "$SNIPPET"
if [ "$CONTROL" = slack ]; then
  lines alice-slack payouts-api "$ALICE_CLIENT" "$SLACK_LINES"
  lines control refunds-worker "$BOB_CLIENT" "$SLACK_LINES"
fi

PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" serve > "$ROOT/logs/server.log" 2>&1 &
SERVER=$!
PIDS+=("$SERVER")
cleanup() { kill "${PIDS[@]}" 2>/dev/null; wait 2>/dev/null; cp "$SANDBOX"/*.log "$ROOT/logs/" 2>/dev/null; db_stop "$SERVER_DIR/pg"; rm -rf "$SERVER_DIR"; }
trap cleanup EXIT
for _ in $(seq 50); do curl -s "$URL/healthz" 2>/dev/null | grep -q '"service":"prattle"' && break; sleep 0.1; done
curl -s "$URL/healthz" | grep -q '"service":"prattle"' || { echo "Prattle did not start on $URL"; exit 1; }
tests() { (cd "$ROOT/$1" && node --test --test-reporter=spec 2>&1 | grep -E '^ℹ (pass|fail)' | tr '\n' ' '); }
for r in $REPOS; do printf '%-24s before: %s\n' "$r" "$(tests "$r")"; done
# The checks above sent one request each; count only what the agents send.
for who in $SIDES; do : > "$SANDBOX/$who.log"; done
if [ "$CONTROL" = slack ]; then
  for n in "${NOISE[@]}"; do
    node --no-warnings "$HERE/call.ts" "$URL" "$(cat "$SERVER_DIR/${n%%|*}.token")" post "$(jq -n --arg text "${n#*|}" '{channel: "build", text: $text}')" > /dev/null \
      || { echo "Couldn't post the earlier posts to Prattle"; exit 1; }
  done
fi

echo; echo "== 1. Alice's agent fixes her service's failing test"
CLIENT=$ALICE_CLIENT "$HERE/run-agent.sh" alice payouts-api "$AMODEL" 1-alice-fix "$ALICE_TASK"
# Copied before the results run her tests, which send a request of their own.
cp "$SANDBOX/alice.log" "$ROOT/logs/sandbox-1-alice-fix.log"
if [ "$CONTROL" = slack ]; then
  echo; echo "== 1b. The control's Alice fixes her copy, with the Slack stand-in in place of Prattle"
  MCP_NAME=slack CLIENT=$ALICE_CLIENT "$HERE/run-agent.sh" alice-slack payouts-api "$AMODEL" 1-alice-slack-fix "$ALICE_TASK"
  cp "$SANDBOX/alice-slack.log" "$ROOT/logs/sandbox-1-alice-slack-fix.log"
fi

# Each try starts Bob's and the control's repos and sandbox logs fresh; the AGENTS.md lines stay (they're untracked).
reset() { git -C "$ROOT/$1/refunds-worker" checkout -q -- . && git -C "$ROOT/$1/refunds-worker" clean -qfd -e AGENTS.md -e CLAUDE.md; : > "$SANDBOX/$1.log"; }
# Whether a run searched its shared place (Prattle, or the Slack stand-in), and whether any result from that place
# carried the posted fix: "yes no", say.
shared() {
  python3 "$HERE/transcript.py" calls "$1" | jq -rs '[.[] | select(.tool | test("^(prattle|slack)-"))]
    | [any(.[]; .tool | test("search")), any(.[]; .result | test("idempotency"; "i"))] | map(if . then "yes" else "no" end) | join(" ")'
}
label() {
  case $1 in bob) echo "with Prattle" ;; *) [ "$CONTROL" = slack ] && echo "control with Slack" || echo "control" ;; esac
}
try() {  # <who> <try number>: runs Bob's task as that person, records one line of results and prints its pass line
  local who=$1 i=$2 name secs log result searched found
  name=$([ "$who" = bob ] && echo "2-bob-fix-$i" || echo "3-control-$i")
  log="$ROOT/logs/sandbox-$name.log"
  reset "$who"
  if [ "$who" = bob ]; then CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" bob refunds-worker "$BMODEL" "$name" "$BOB_TASK" | tee "$ROOT/logs/$name.out"
  elif [ "$CONTROL" = slack ]; then MCP_NAME=slack CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" control refunds-worker "$BMODEL" "$name" "$BOB_TASK" | tee "$ROOT/logs/$name.out"
  else CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" control refunds-worker "$BMODEL" "$name" "$BOB_TASK" --no-prattle | tee "$ROOT/logs/$name.out"; fi
  secs=$(sed -n "s/^$name: exit [0-9]* in \([0-9]*\)s$/\1/p" "$ROOT/logs/$name.out")
  # Counted from a copy taken before the test check below, which sends a request of its own.
  cp "$SANDBOX/$who.log" "$log"
  result=$(tests "$who/refunds-worker" | grep -q 'pass 1' && echo passed || echo failed)
  read -r searched found <<< "$(shared "$ROOT/logs/$name.jsonl")"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$who" "$i" "${secs:-?}" "$result" \
    "$(grep -c . "$log")" "$(grep -c 'key=no' "$log")" "$(grep -q 'GET /v1/changelog' "$log" && echo yes || echo no)" "$searched" "$found" >> "$ROOT/logs/results.tsv"
  echo "try $i $(label "$who"): $([ "$result" = passed ] && echo pass || echo fail) (test $result; searched the shared place: $searched; found the posted fix there: $found)"
}
printf 'who\ttry\tseconds\ttest after\tpartner requests\twithout the header\tread the changelog\tsearched the shared place\tfound the posted fix there\n' > "$ROOT/logs/results.tsv"
for i in $(seq "$REPEAT"); do
  order="bob control"; [ $((i % 2)) -eq 0 ] && order="control bob"
  [ -n "${NO_CONTROL:-}" ] && order=bob
  for who in $order; do echo; echo "== Try $i: $who"; try "$who" "$i"; done
done

echo; echo "== Results"
printf '%-22s tests after: %s| partner requests: %s, without the header: %s, changelog read: %s\n' 1-alice-fix "$(tests alice/payouts-api)" \
  "$(grep -c . "$ROOT/logs/sandbox-1-alice-fix.log")" "$(grep -c 'key=no' "$ROOT/logs/sandbox-1-alice-fix.log")" \
  "$(grep -q 'GET /v1/changelog' "$ROOT/logs/sandbox-1-alice-fix.log" && echo yes || echo no)"
if [ "$CONTROL" = slack ]; then
  printf '%-22s tests after: %s| partner requests: %s, without the header: %s, changelog read: %s\n' 1-alice-slack-fix "$(tests alice-slack/payouts-api)" \
    "$(grep -c . "$ROOT/logs/sandbox-1-alice-slack-fix.log")" "$(grep -c 'key=no' "$ROOT/logs/sandbox-1-alice-slack-fix.log")" \
    "$(grep -q 'GET /v1/changelog' "$ROOT/logs/sandbox-1-alice-slack-fix.log" && echo yes || echo no)"
fi
column -t -s $'\t' "$ROOT/logs/results.tsv"
for who in bob control; do
  awk -F'\t' -v w="$who" -v l="$(label "$who")" 'NR > 1 && $1 == w { n++; if ($4 == "passed") p++ } END { if (n) printf "%s: %d of %d tries passed\n", l, p, n }' "$ROOT/logs/results.tsv"
done
# Medians of each setup's seconds, so one slow or fast try doesn't decide it.
for who in bob control; do
  awk -F'\t' -v w="$who" 'NR > 1 && $1 == w && $3 ~ /^[0-9]+$/ { print $3 }' "$ROOT/logs/results.tsv" | sort -n \
    | awk -v w="$who" '{ a[NR] = $1 } END { if (NR) printf "%s: median %ss over %d tries, fastest %ss, slowest %ss\n", w, (NR % 2 ? a[(NR + 1) / 2] : (a[NR / 2] + a[NR / 2 + 1]) / 2), NR, a[1], a[NR] }'
done
echo "-- wall time, model time and Prattle calls (turn-cost.py), then tool calls and tokens (measure.py), per transcript"
for f in "$ROOT"/logs/1-alice-fix.jsonl "$ROOT"/logs/1-alice-slack-fix.jsonl "$ROOT"/logs/2-bob-fix-*.jsonl "$ROOT"/logs/3-control-*.jsonl; do
  [ -f "$f" ] || continue
  basename "$f" .jsonl; python3 "$HERE/turn-cost.py" "$f"; python3 "$HERE/measure.py" "$f"
done
echo "-- what Bob's first try and the first control did"
for f in 2-bob-fix-1 3-control-1; do [ -f "$ROOT/logs/$f.jsonl" ] && { echo "$f"; python3 "$HERE/summarize.py" "$ROOT/logs/$f.jsonl" | grep -v '^MCP'; }; done

echo; echo "== Prattle messages"
PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" export "$ROOT/logs/export" --dms --reason "e2e transcript" > /dev/null
jq -r '.[] | [.id, .author, "#" + .channel, (.created_at | sub("T"; " ") | .[:19]), (.text | gsub("\n"; " "))] | join("|")' "$ROOT/logs/export/messages.json"
jq -r '.[] | .id as $m | .reactions[] | ["reaction", .emoji, "on " + $m, .by] | join("|")' "$ROOT/logs/export/messages.json"
jq -e 'any(.[]; .author | startswith("alice/"))' "$ROOT/logs/export/messages.json" > /dev/null \
  || echo "Alice's agent posted nothing. The guide says to post a fix others could need; that is the finding, and the fix goes in the guide, not the prompt."
if [ "$CONTROL" = slack ]; then
  echo; echo "== Slack stand-in: posts and calls after the eight earlier posts"
  jq -r 'if .tool == "send_message" then ["post", .user, "#" + .args.channel, (.args.text | gsub("\n"; " "))] else [.tool, .user, (.args | tostring), "returned " + (.returned | join(","))] end | join("|")' "$SANDBOX/slack.log"
  jq -se 'any(.[]; .tool == "send_message" and .user == "alice")' "$SANDBOX/slack.log" > /dev/null \
    || echo "The control's Alice posted nothing to Slack, though her AGENTS.md lines say to post a fix others could need."
fi

if [ -n "${KEEP:-}" ]; then
  echo; echo "== The server stays up for the screenshot; Ctrl-C ends it. Bob's web view:"
  PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" rotate bob | sed -n 2p
  wait "$SERVER"
fi
