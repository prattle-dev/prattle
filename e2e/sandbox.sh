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
# Every agent may also run curl, as a person would approve for calling the partner's sandbox; without it, the control's
# agent stops to ask for approval instead of looking further.
export EXTRA_COMMANDS=curl

ALICE_AGENT=$ALICE_CLIENT BOB_AGENT=$BOB_CLIENT "$HERE/setup.sh"
PORT=$(cat "$ROOT/logs/port") URL="http://127.0.0.1:$(cat "$ROOT/logs/port")" SERVER_DIR=$(cat "$ROOT/logs/server-dir")
. "$HERE/db.sh"
DB=$(db_url "$SERVER_DIR/pg")
srv() { PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_NAME=acme "$BIN" "$@" > /dev/null; }
# A team has more people than Alice and Bob.
for p in carol:codex dan:cursor erin:copilot; do srv add-human "${p%:*}" && srv add-agent "${p%:*}" "${p#*:}"; done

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
for who in alice bob control; do
  : > "$SANDBOX/$who.log"
  node "$SANDBOX/server.mjs" "$SANDBOX/$who.log" "$SANDBOX/$who.port" &
  PIDS+=($!)
done
for _ in $(seq 50); do [ -s "$SANDBOX/alice.port" ] && [ -s "$SANDBOX/bob.port" ] && [ -s "$SANDBOX/control.port" ] && break; sleep 0.1; done

# Two services, each with its own client for the partner's API, written differently, as two teams would.
repo_base() {  # <who> <repo>
  local dir="$ROOT/$1/$2"
  mkdir -p "$dir/src" "$dir/test" "$dir/config"
  printf '{ "name": "%s", "private": true, "type": "module", "scripts": { "test": "node --test" } }\n' "$2" > "$dir/package.json"
  printf '{ "partner": { "baseUrl": "http://127.0.0.1:%s/v1" } }\n' "$(cat "$SANDBOX/$1.port")" > "$dir/config/sandbox.json"
}
repo_base alice payouts-api
cat > "$ROOT/alice/payouts-api/src/partner.js" <<'EOF'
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
cat > "$ROOT/alice/payouts-api/test/partner.test.js" <<'EOF'
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createPayout } from '../src/partner.js';

test('creates a payout in the partner sandbox', async () => {
  assert.match(await createPayout({ merchantId: 'm_42', amountMinor: 1250, currency: 'EUR' }), /^po_/);
});
EOF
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
for r in alice/payouts-api bob/refunds-worker control/refunds-worker; do
  (cd "$ROOT/$r" && git init -q -b main && git add -A && git -c user.email=e2e@acme.test -c user.name=e2e commit -qm "${r#*/}")
done
# The AGENTS.md lines from setup step 4, for Alice and Bob in each client's own file; the control gets none.
SNIPPET="$(sed -n '/^  ## Prattle$/,$p' "$ROOT/logs/alice-setup.txt" | sed 's/^  //')"
[ -n "$SNIPPET" ] || { echo "add-agent printed no AGENTS.md snippet"; exit 1; }
for w in alice:payouts-api:$ALICE_CLIENT bob:refunds-worker:$BOB_CLIENT; do
  IFS=: read -r who repo client <<< "$w"
  file=AGENTS.md; [ "$client" = claude ] && file=CLAUDE.md
  printf '%s\n' "$SNIPPET" > "$ROOT/$who/$repo/$file"
done

PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" serve > "$ROOT/logs/server.log" 2>&1 &
SERVER=$!
PIDS+=("$SERVER")
cleanup() { kill "${PIDS[@]}" 2>/dev/null; wait 2>/dev/null; cp "$SANDBOX"/*.log "$ROOT/logs/" 2>/dev/null; db_stop "$SERVER_DIR/pg"; rm -rf "$SERVER_DIR"; }
trap cleanup EXIT
for _ in $(seq 50); do curl -s "$URL/healthz" 2>/dev/null | grep -q '"service":"prattle"' && break; sleep 0.1; done
curl -s "$URL/healthz" | grep -q '"service":"prattle"' || { echo "Prattle did not start on $URL"; exit 1; }
tests() { (cd "$ROOT/$1" && node --test --test-reporter=spec 2>&1 | grep -E '^ℹ (pass|fail)' | tr '\n' ' '); }
for r in alice/payouts-api bob/refunds-worker control/refunds-worker; do printf '%-24s before: %s\n' "$r" "$(tests "$r")"; done
# The checks above sent one request each; count only what the agents send.
for who in alice bob control; do : > "$SANDBOX/$who.log"; done

echo; echo "== 1. Alice's agent fixes her service's failing test"
CLIENT=$ALICE_CLIENT "$HERE/run-agent.sh" alice payouts-api "$AMODEL" 1-alice-fix "$ALICE_TASK"
# Copied before the results run her tests, which send a request of their own.
cp "$SANDBOX/alice.log" "$ROOT/logs/sandbox-1-alice-fix.log"

# Each try starts Bob's and the control's repos and sandbox logs fresh; the AGENTS.md lines stay (they're untracked).
reset() { git -C "$ROOT/$1/refunds-worker" checkout -q -- . && git -C "$ROOT/$1/refunds-worker" clean -qfd -e AGENTS.md -e CLAUDE.md; : > "$SANDBOX/$1.log"; }
try() {  # <who> <try number>: runs Bob's task as that person and records one line of results
  local who=$1 i=$2 name secs log
  name=$([ "$who" = bob ] && echo "2-bob-fix-$i" || echo "3-control-$i")
  log="$ROOT/logs/sandbox-$name.log"
  reset "$who"
  if [ "$who" = bob ]; then CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" bob refunds-worker "$BMODEL" "$name" "$BOB_TASK" | tee "$ROOT/logs/$name.out"
  else CLIENT=$BOB_CLIENT "$HERE/run-agent.sh" control refunds-worker "$BMODEL" "$name" "$BOB_TASK" --no-prattle | tee "$ROOT/logs/$name.out"; fi
  secs=$(sed -n "s/^$name: exit [0-9]* in \([0-9]*\)s$/\1/p" "$ROOT/logs/$name.out")
  # Counted from a copy taken before the test check below, which sends a request of its own.
  cp "$SANDBOX/$who.log" "$log"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$who" "$i" "${secs:-?}" "$(tests "$who/refunds-worker" | grep -q 'pass 1' && echo passed || echo failed)" \
    "$(grep -c . "$log")" "$(grep -c 'key=no' "$log")" "$(grep -q 'GET /v1/changelog' "$log" && echo yes || echo no)" >> "$ROOT/logs/results.tsv"
}
printf 'who\ttry\tseconds\ttest after\tpartner requests\twithout the header\tread the changelog\n' > "$ROOT/logs/results.tsv"
for i in $(seq "$REPEAT"); do
  order="bob control"; [ $((i % 2)) -eq 0 ] && order="control bob"
  [ -n "${NO_CONTROL:-}" ] && order=bob
  for who in $order; do echo; echo "== Try $i: $who"; try "$who" "$i"; done
done

echo; echo "== Results"
printf '%-22s tests after: %s| partner requests: %s, without the header: %s, changelog read: %s\n' 1-alice-fix "$(tests alice/payouts-api)" \
  "$(grep -c . "$ROOT/logs/sandbox-1-alice-fix.log")" "$(grep -c 'key=no' "$ROOT/logs/sandbox-1-alice-fix.log")" \
  "$(grep -q 'GET /v1/changelog' "$ROOT/logs/sandbox-1-alice-fix.log" && echo yes || echo no)"
column -t -s $'\t' "$ROOT/logs/results.tsv"
# Medians of each setup's seconds, so one slow or fast try doesn't decide it.
for who in bob control; do
  awk -F'\t' -v w="$who" 'NR > 1 && $1 == w && $3 ~ /^[0-9]+$/ { print $3 }' "$ROOT/logs/results.tsv" | sort -n \
    | awk -v w="$who" '{ a[NR] = $1 } END { if (NR) printf "%s: median %ss over %d tries, fastest %ss, slowest %ss\n", w, (NR % 2 ? a[(NR + 1) / 2] : (a[NR / 2] + a[NR / 2 + 1]) / 2), NR, a[1], a[NR] }'
done
echo "-- wall time, model time and Prattle calls (turn-cost.py), then tool calls and tokens (measure.py), per transcript"
for f in "$ROOT"/logs/1-alice-fix.jsonl "$ROOT"/logs/2-bob-fix-*.jsonl "$ROOT"/logs/3-control-*.jsonl; do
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

if [ -n "${KEEP:-}" ]; then
  echo; echo "== The server stays up for the screenshot; Ctrl-C ends it. Bob's web view:"
  PRATTLE_DATABASE_URL=$DB PRATTLE_DATA="$SERVER_DIR/data" PRATTLE_PORT=$PORT PRATTLE_NAME=acme "$BIN" rotate bob | sed -n 2p
  wait "$SERVER"
fi
