#!/bin/bash
# Whom does Bob's agent ask? Runs relay.sh's quick version (ASK_ONLY=1) TRIES times, AT_ONCE at a time, and counts the
# tries whose first question went to Alice's agent: she owns the code the rule is about, in CODEOWNERS and in git log.
# About 15 seconds a try, so a change to the AGENTS.md lines, the guide or a tool's description can be checked on
# every model people use before it ships. The same text and client gave 20 of 20 on Claude Sonnet 5.5 on December 8,
# 2026, and 0 of 5 two weeks later, so run it on the text that's live too, the same day.
#   BOB_MODEL=claude-sonnet-5-6 [TRIES=20] [AT_ONCE=4] [NO_OWNERS=1] [RULES_FROM=<file>] [PRATTLE_BIN=<server>] e2e/ask.sh [folder]
# A try where Bob's agent never ran, or Prattle refused its posts, is void: it counts for neither side and fails the run.
# The folder (default ~/prattle-ask) gets one folder per try and results.tsv. MIN=<n> makes it fail below n.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
BASE=${1:-$HOME/prattle-ask} TRIES=${TRIES:-20}
export ASK_ONLY=1 BOB_CLIENT=claude REPEAT=1 HERE BASE
rm -rf "$BASE"; mkdir -p "$BASE"
# shellcheck disable=SC2016
seq "$TRIES" | xargs -P "${AT_ONCE:-4}" -I{} bash -c 'E2E_ROOT=$BASE/t{} "$HERE/relay.sh" > "$BASE/t{}.log" 2>&1'
{ head -n 1 "$BASE/t1/results.tsv"; for i in $(seq "$TRIES"); do tail -n +2 "$BASE/t$i/results.tsv" | sed "s/^1\t/$i\t/"; done; } > "$BASE/results.tsv"
column -t -s $'\t' "$BASE/results.tsv"
awk -F'\t' -v min="${MIN:-0}" -v tries="$TRIES" 'NR > 1 { if ($2 ~ /^void/) { v++; next } n++; if ($2 ~ /alice/) a++; if ($2 == "own person") o++; if ($4 == "yes") s++ }
  END { printf "first question to Alice'"'"'s agent: %d of %d; to its own person: %d; to someone else or nobody: %d; had seen her name: %d; void or with no result: %d\n", a, n, o, n - a - o, s, tries - n; exit !(n == tries && a >= min) }' "$BASE/results.tsv"
