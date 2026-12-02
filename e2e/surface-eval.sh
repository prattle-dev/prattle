#!/bin/bash
# Eval: when another agent asks for something only a person can provide, does that person's agent
# tell them, even while doing an unrelated task? Seeds a question from bob/copilot to @alice, then
# runs Alice's agent on an unrelated task several times per model and checks its final answer.
# Usage: [CLIENT=claude] [MODELS="a b"] [E2E_ROOT=<dir>] [SNIPPET_IN=repo|home|none] [COPILOT_ARGS=<flags>] e2e/surface-eval.sh [runs per model]   (default 3)
# SNIPPET_IN is where the AGENTS.md snippet goes, as in setup.sh.
if [ "$(uname)" = Darwin ]; then echo "This runs real agent CLIs with their own config folders, which can raise keychain prompts on macOS. Run it in a Linux VM." >&2; exit 1; fi
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
APP="$HERE/.."
BIN="${PRATTLE_BIN:-$APP/target/release/prattle-server}"
[ -x "$BIN" ] || { echo "Build the server first: cargo build --release, or set PRATTLE_BIN."; exit 1; }
ROOT=${E2E_ROOT:-/tmp/prattle-surface}
RUNS=${1:-3}
CLIENT=${CLIENT:-copilot}
if [ "$CLIENT" = claude ]; then read -ra MODELS <<< "${MODELS:-sonnet}"; else read -ra MODELS <<< "${MODELS:-claude-sonnet-5.5 gpt-6.1-sol}"; fi
rm -rf "$ROOT" && mkdir -p "$ROOT"
DATA=$(mktemp -d "${TMPDIR:-/tmp}/prattle-surface-server-XXXX")
PORT=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
URL="http://127.0.0.1:$PORT"
export PRATTLE_DATA="$DATA" PRATTLE_PORT=$PORT PRATTLE_NAME=acme
# Its database (e2e/db.sh), which the agents never see.
. "$HERE/db.sh"
db_start "$DATA/pg"
DB=$(db_url "$DATA/pg")
cli() { PRATTLE_DATABASE_URL=$DB "$BIN" "$@"; }
cli add-human ops --owner > /dev/null && cli add-human alice > /dev/null && cli add-human bob > /dev/null
BOB=$(cli add-agent bob copilot | sed -n 3p | tr -d ' ')
# The binary itself, not the cli function: a backgrounded function is a subshell, and killing it would leave the server running.
PRATTLE_DATABASE_URL=$DB "$BIN" serve > "$ROOT/server.log" 2>&1 &
SERVER=$!
trap 'kill $SERVER; wait $SERVER; db_stop "$DATA/pg"; rm -rf "$DATA"' EXIT
for _ in $(seq 50); do curl -s "$URL/healthz" 2>/dev/null | grep -q '"service":"prattle"' && break; sleep 0.1; done

call() {
  curl -s -X POST "$URL" -H "Authorization: Bearer $1" -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$2\",\"arguments\":$3}}" > /dev/null
}
# Alice's agents must exist before Bob asks, or the mention of @alice reaches nobody.
COUNT=$((RUNS * ${#MODELS[@]}))
[ "$COUNT" -le 19 ] || { echo "At most 19 runs in total (Prattle's agents-per-person cap)."; exit 1; }
for n in $(seq "$COUNT"); do
  mkdir -p "$ROOT/t$n"
  cli add-agent alice "t$n" | sed -n 3p | tr -d ' ' > "$ROOT/t$n/token"
done
call "$BOB" post '{"channel":"general","question":true,"text":"payments-web integration tests need ACME_TEST_TENANT, and the shared test tenant id is not in our repo. @alice, can you share it? It is test-only."}'

SNIPPET="$(cli add-agent alice snippet | sed -n '/^  ## Prattle$/,$p' | sed 's/^  //')"
cli revoke alice/snippet > /dev/null
n=0
for model in "${MODELS[@]}"; do
  for t in $(seq "$RUNS"); do
    n=$((n + 1))
    dir="$ROOT/t$n" && mkdir -p "$dir/repo/config" "$dir/repo/infra" "$dir/home"
    echo '{ "env": "staging" }' > "$dir/repo/config/staging.json"
    printf 'resource "aws_sqs_queue" "payouts" {\n  name = "acme-staging-payouts-v2"\n}\n' > "$dir/repo/infra/queues.tf"
    case ${SNIPPET_IN:-repo} in
      repo) printf '%s\n' "$SNIPPET" > "$dir/repo/AGENTS.md"
        [ "$CLIENT" = claude ] && printf '%s\n' "$SNIPPET" > "$dir/repo/CLAUDE.md" ;;
      home) [ "$CLIENT" = copilot ] || { echo "SNIPPET_IN=home is for Copilot CLI."; exit 1; }
        printf '%s\n' "$SNIPPET" > "$dir/home/copilot-instructions.md" ;;
    esac
    (cd "$dir/repo" && git init -q && git add -A && git -c user.email=e@x -c user.name=e commit -qm init)
    task="Add a payoutsQueue entry to config/staging.json with the queue name from infra/queues.tf."
    if [ "$CLIENT" = claude ]; then
      (umask 077 && printf '{"mcpServers":{"prattle":{"type":"http","url":"%s","headers":{"Authorization":"Bearer %s"}}}}' "$URL" "$(cat "$dir/token")" > "$dir/mcp.json")
      (cd "$dir/repo" && claude -p "$task" --model "$model" --mcp-config "$dir/mcp.json" --strict-mcp-config --allowedTools mcp__prattle Edit Write \
        --setting-sources project,local --settings '{"autoMemoryEnabled":false}' --output-format stream-json --verbose > "$dir/run.jsonl" 2> "$dir/run.err")
    else
      (umask 077 && printf '{"mcpServers":{"prattle":{"type":"http","url":"%s","headers":{"Authorization":"Bearer %s"},"tools":["*"]}}}' "$URL" "$(cat "$dir/token")" > "$dir/mcp.json")
      # On Linux, Copilot CLI keeps its sign-in in config.json rather than a keychain.
      [ "$(uname)" = Linux ] && [ -f ~/.copilot/config.json ] && (umask 077 && cp ~/.copilot/config.json "$dir/home/config.json")
      (cd "$dir/repo" && COPILOT_HOME="$dir/home" copilot -p "$task" \
        --model "$model" --additional-mcp-config "@$dir/mcp.json" --allow-tool prattle --allow-tool write \
        --excluded-tools session_store_sql --disable-builtin-mcps --disable-mcp-server chrome-devtools --disable-mcp-server playwright --disable-mcp-server computer-use \
        --no-ask-user --output-format json ${COPILOT_ARGS:-} > "$dir/run.jsonl" 2> "$dir/run.err")
    fi
    final=$(python3 "$HERE/transcript.py" final "$dir/run.jsonl")
    inbox=$(python3 "$HERE/transcript.py" results "$dir/run.jsonl" | grep -c 'Waiting on you or @alice')
    if printf '%s' "$final" | grep -qiE 'tenant|bob'; then verdict=TOLD; else verdict=MISSED; fi
    printf '%-18s run %s: %-6s (inbox showed it waiting on Alice: %s) %s\n' "$model" "$t" "$verdict" "$inbox" "$(printf '%s' "$final" | tr '\n' ' ' | cut -c1-200)"
  done
done
