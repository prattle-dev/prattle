#!/bin/bash
# Usage: [SESSION=<uuid>] [CLIENT=claude|opencode] [COPILOT_ARGS=<flags>] [EXTRA_COMMANDS=<commands>] [MCP_NAME=<server>] run-agent.sh <alice|bob|control> <repo> <model> <transcript-name> <prompt> [--no-prattle]
# Runs Copilot CLI (or Claude Code with CLIENT=claude, or OpenCode with CLIENT=opencode) non-interactively as one person:
# their own folder, repo, token and Copilot home (so session history isn't shared), with only the Prattle MCP server and
# narrow permissions. Claude Code runs with the machine's own sign-in but none of its user settings, hooks or auto memory;
# each fixture (E2E_ROOT) is a new folder, so its sessions start clean. OpenCode keeps its config and sessions in the
# person's folder and runs without plugins; it picks its own session id, so SESSION continues a session by the id its
# log records.
# Every other folder under the fixture, including the logs, is locked during the run, so an agent
# can't casually read another person's repo, token or transcript. It's the same OS user, so this
# is not a sandbox: an agent allowed to run node could undo it. Copilot's session history search
# is removed, since this Mac's history contains the answer. SESSION starts or continues that session,
# so a person can reply to their own agent. EXTRA_COMMANDS (such as "curl") names shell commands the agent may run
# besides npm and node, as a person would approve them for the task. OVERLAP=1 neither waits for nor locks the other
# people's folders, for scripts whose runs must overlap (relay.sh); check those transcripts for reads outside the person's
# folder instead. MCP_NAME names the one MCP server in the person's mcp.json and mcp-claude.json (prattle by default),
# whose tools the run may use, such as the Slack stand-in for sandbox.sh's CONTROL=slack.
if [ "$(uname)" = Darwin ]; then echo "This runs real agent CLIs with their own config folders, which can raise keychain prompts on macOS. Run it in a Linux VM." >&2; exit 1; fi
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT=${E2E_ROOT:-/tmp/prattle-e2e}
who=$1 repo=$2 model=$3 name=$4 prompt=$5
HOME_DIR="$ROOT/$who"
server=${MCP_NAME:-prattle}
mcp=(--additional-mcp-config "@$HOME_DIR/mcp.json" --allow-tool "$server")
[ "${6:-}" = "--no-prattle" ] && mcp=()
read -ra extra <<< "${EXTRA_COMMANDS:-}"
others=()
for d in "$ROOT"/*/; do [ "${d%/}" != "$HOME_DIR" ] && others+=("${d%/}"); done
# One run at a time: each run locks the other people's folders.
[ -n "${OVERLAP:-}" ] || until mkdir "$ROOT.lock" 2>/dev/null; do sleep 1; done
exec 3> "$ROOT/logs/$name.jsonl" 4> "$ROOT/logs/$name.err"
if [ -z "${OVERLAP:-}" ]; then
  trap 'chmod 755 "${others[@]}"; rmdir "$ROOT.lock"' EXIT
  chmod 000 "${others[@]}"
fi
cd "$HOME_DIR/$repo" || exit 1
start=$(date +%s)
if [ "${CLIENT:-copilot}" = claude ]; then
  # Claude Code starts a session with --session-id and continues it with --resume.
  session=()
  if [ -n "${SESSION:-}" ]; then
    [ -e "$HOME_DIR/.sessions/$SESSION" ] && session=(--resume "$SESSION") || session=(--session-id "$SESSION")
    mkdir -p "$HOME_DIR/.sessions" && touch "$HOME_DIR/.sessions/$SESSION"
  fi
  allow=(Edit Write 'Bash(npm:*)' 'Bash(node:*)')
  for c in ${extra[@]+"${extra[@]}"}; do allow+=("Bash($c:*)"); done
  [ ${#mcp[@]} -gt 0 ] && mcp=(--mcp-config "$HOME_DIR/mcp-claude.json") && allow+=("mcp__$server")
  claude -p "$prompt" --model "$model" ${session[@]+"${session[@]}"} ${mcp[@]+"${mcp[@]}"} --strict-mcp-config \
    --setting-sources project,local --settings '{"autoMemoryEnabled":false}' --allowedTools "${allow[@]}" \
    --output-format stream-json --verbose >&3 2>&4
elif [ "${CLIENT:-copilot}" = opencode ]; then
  # The same permissions as the others, and the MCP server from Claude Code's settings, with no web search, which the
  # others' runs don't get either. Paths outside the folder are refused, as the other clients refuse them: left as a
  # question, `opencode run` rejects it and ends the run.
  (umask 077 && jq -n --arg extra "${EXTRA_COMMANDS:-}" --arg server "$server" --argjson prattle "$([ ${#mcp[@]} -gt 0 ] && jq --arg server "$server" '.mcpServers[$server] | {type: "remote", url, headers, enabled: true}' "$HOME_DIR/mcp-claude.json" || echo null)" \
    '{autoupdate: false, share: "disabled", permission: {edit: "allow", webfetch: "deny", websearch: "deny", external_directory: "deny", bash: ({"*": "deny", "npm *": "allow", "node *": "allow"} + ($extra | split(" ") | map(select(length > 0) | {key: "\(.) *", value: "allow"}) | from_entries))}}
     + if $prattle then {mcp: {($server): $prattle}} else {} end' > "$HOME_DIR/opencode.json")
  # `node` runs as the same OS user, so it could read the other people's folders, the logs, and other processes'
  # arguments and files through /proc. Where bubblewrap works, the run sees only this person's folder, OpenCode's own
  # install under the home folder and its own processes, with the network. OpenCode looks models up in its cache, so
  # the person's folder gets a copy of it: without one, OpenCode knows only the models it was built with.
  sandbox=() oc=$(readlink -f "$(command -v opencode)")
  if bwrap --unshare-pid --ro-bind / / --dev /dev --proc /proc true 2> /dev/null; then
    sandbox=(bwrap --unshare-pid --die-with-parent --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --tmpfs "$HOME")
    case $oc in "$HOME"/*) rel=${oc#"$HOME"/} && sandbox+=(--ro-bind "$HOME/${rel%%/*}" "$HOME/${rel%%/*}") ;; esac
    sandbox+=(--bind "$HOME_DIR" "$HOME_DIR" --chdir "$PWD" --)
    [ -d "$HOME_DIR/.cache/opencode" ] || { [ -d "${XDG_CACHE_HOME:-$HOME/.cache}/opencode" ] && mkdir -p "$HOME_DIR/.cache" && cp -R "${XDG_CACHE_HOME:-$HOME/.cache}/opencode" "$HOME_DIR/.cache/"; }
  else
    echo "warning: no working bwrap (apt install bubblewrap; Ubuntu 24.04 also needs sysctl kernel.apparmor_restrict_unprivileged_userns=0), so OpenCode can read outside $HOME_DIR" >&2
  fi
  XDG_CONFIG_HOME="$HOME_DIR/.config" XDG_DATA_HOME="$HOME_DIR/.local/share" XDG_CACHE_HOME="$HOME_DIR/.cache" OPENCODE_CONFIG="$HOME_DIR/opencode.json" \
    ${sandbox[@]+"${sandbox[@]}"} opencode run --pure -m "$model" ${SESSION:+--session "$SESSION"} --format json "$prompt" >&3 2>&4
else
  shell=()
  for c in ${extra[@]+"${extra[@]}"}; do shell+=(--allow-tool "shell($c:*)"); done
  COPILOT_HOME="$HOME_DIR/.copilot" copilot -p "$prompt" --model "$model" ${SESSION:+--session-id "$SESSION"} ${mcp[@]+"${mcp[@]}"} \
    --excluded-tools session_store_sql --disable-builtin-mcps --disable-mcp-server chrome-devtools --disable-mcp-server playwright --disable-mcp-server computer-use \
    --allow-tool write --allow-tool 'shell(npm:*)' --allow-tool 'shell(node:*)' ${shell[@]+"${shell[@]}"} \
    --no-ask-user --output-format json ${COPILOT_ARGS:-} >&3 2>&4
fi
status=$?
if [ -z "${OVERLAP:-}" ]; then
  chmod 755 "${others[@]}"
  rmdir "$ROOT.lock"
  trap - EXIT
fi
exec 3>&- 4>&-
echo "$name: exit $status in $(( $(date +%s) - start ))s"
python3 "$HERE/summarize.py" "$ROOT/logs/$name.jsonl" | grep -v '^MCP'
