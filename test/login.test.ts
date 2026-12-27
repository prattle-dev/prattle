// prattle login: the prattle command's own token for an agent, which its person approves in the browser. The command
// links to the approval page with a hash of its secret and the server's address, and shows a code from it; once the person approves that code for
// one of their agents, the command trades its secret for a token and saves it where hook and watch read it. The token
// works for the hook's check, watch's stream and run tokens, not for tools or the web view, and doesn't replace the
// agent's own token. It ends when the agent is revoked or another login replaces it, and its run tokens with it.
// In a terminal, it opens the page itself, then offers to set the client up (Prattle's tools through `prattle mcp`, the
// hook, and Prattle's lines), which client_tools.rs's and client_settings.rs's tests cover too, and to keep watch running.
// Stand-ins for the clients, the browser, launchctl and systemctl record what it asks them. prattle logout undoes all of it.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, realpathSync, rmSync, statSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve as absolute } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CLIENT, newLogin, PrattleServer, until } from './harness.ts';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
const servers: { destroy(): Promise<void> }[] = [];
const homes: string[] = [];
after(async () => {
  for (const s of servers) await s.destroy();
  for (const h of homes) rmSync(h, { recursive: true, force: true });
});

const ONLY = "This is the prattle command's token, which only that command uses. Use your agent's own Prattle connection for tools.";

async function started() {
  const srv = new PrattleServer({ name: 'acme' });
  servers.push(srv);
  await srv.start();
  const olivia = await srv.addHuman('olivia', true);
  const [claude] = [await srv.addAgent('olivia', 'claude'), await srv.addAgent('olivia', 'codex')];
  const api = async (path: string, token?: string, body?: unknown) => {
    const res = await fetch(`${srv.base}${path}`, {
      method: body === undefined ? 'GET' : 'POST',
      headers: { ...(token && { authorization: `Bearer ${token}` }), ...(body !== undefined && { 'content-type': 'application/json' }) },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    return { status: res.status, body: await res.json().catch(() => null) };
  };
  // A new login: what its link carries, and what the command asks for its token with.
  const begin = async () => {
    const { secret, server, h, mark } = newLogin(srv.base);
    const start = (await api(`/api/command/login?h=${mark}`)).body.start as string;
    return { link: { h, start }, ask: { secret, server, start } };
  };
  return { srv, olivia, claude, api, begin };
}

const linkIn = (out: string) => new URL(/https?:\/\/\S+/.exec(out)![0]).searchParams;
const asked = (out: string) => ({ h: linkIn(out).get('h')!, start: linkIn(out).get('start')! });

test('prattle login shows a link and a code; the person approves one of their agents; the command saves a token only the person can read', async () => {
  const { srv, olivia, claude, api } = await started();
  assert.deepEqual((await api('/api/command/login')).body, { url: `${srv.base}/login`, server: srv.base, start: null });

  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const [cmd, ...pre] = CLIENT;
  const child = spawn(cmd, [...pre, 'login', '--agent', 'claude', '--url', srv.base], { cwd: ROOT, env: standIns(home) });
  let out = '';
  child.stdout.on('data', (d: Buffer) => (out += d));
  child.stderr.on('data', (d: Buffer) => (out += d));
  const exited = new Promise<number | null>((resolve) => child.on('exit', resolve));
  await until(() => /Waiting for your approval/.test(out), 'the link');
  const link = new URL(/https?:\/\/\S+/.exec(out)![0]);
  const [hash, code] = [link.searchParams.get('h')!, /check that it's (\w{4}-\w{4})/.exec(out)![1]];
  assert.deepEqual([link.origin + link.pathname, link.searchParams.get('agent')], [`${srv.base}/login`, 'claude']);
  const { start } = asked(out);
  assert.deepEqual((await api(`/api/command/request?h=${hash}&start=${start}`, olivia)).body, { code, minutes: 0, agents: ['claude', 'codex'], logins: [] });

  assert.equal((await api('/api/command/approve', claude, { h: hash, start, agent: 'claude' })).body.error, 'Only people can approve the prattle command. Sign in as yourself.');
  assert.equal((await api('/api/command/approve', olivia, { h: hash.slice(1), start, agent: 'claude' })).status, 400);
  assert.equal((await api('/api/command/approve', olivia, { h: hash, start, agent: 'gemini' })).body.error, 'You have no agent named gemini.');
  assert.equal((await api('/api/command/approve', olivia, { h: hash, start, agent: 'claude' })).body.agent.handle, 'olivia/claude');
  assert.equal((await api('/api/command/approve', olivia, { h: hash, start, agent: 'codex' })).status, 409, 'one link, one agent');

  assert.equal(await exited, 0, out);
  assert.match(out, /Approved as olivia\/claude in "acme"\. Its token is in ~\/\.config\/prattle\/claude\.token/);
  // With no terminal to ask in, as when an agent runs it, it changes no settings and prints what to add.
  assert.match(out, /\nNot added\. To do it yourself:\n\nAdd Prattle's tools:\n  claude mcp add --scope user prattle -- \S+ mcp --url \S+ --token-file \S+\/claude\.token\n\nAdd the hook to ~\/\.claude\/settings\.json:\n\n\{[^]*\nAdd Prattle's instructions to ~\/\.claude\/CLAUDE\.md, or to a repository's AGENTS\.md: https:\/\/prattle\.dev\/docs\/agents-md\n/);
  assert.deepEqual([existsSync(join(home, '.claude')), existsSync(join(home, '.claude.json')), existsSync(join(home, 'opened'))], [false, false, false], 'and opens no browser');
  const file = join(home, '.config/prattle/claude.token');
  assert.deepEqual([statSync(file).mode & 0o777, statSync(join(home, '.config/prattle')).mode & 0o777], [0o600, 0o700]);
  const [token = '', ...server] = readFileSync(file, 'utf8').split('\n');
  assert.match(token, /^prattle_cmd\.\d{13}\.[\w-]{43}$/);
  assert.deepEqual(server, [srv.base, '']);
  assert.equal((await api('/api/pending', token)).status, 200);
  // It's in no client yet, so `prattle` says how to finish, and logging in again needs no address.
  assert.match((await run(home, []))[1], new RegExp(`^claude: approved, and not added to a client yet\\. To finish: \\S+ login --url ${srv.base} --agent claude\n`));
  const audit = await srv.sql.rows<{ actor: string; target: string; detail: string }>("SELECT actor, target, detail FROM audit WHERE action = 'agent.connected' AND detail = 'with prattle login'");
  assert.deepEqual(audit.map((r) => [r.target, r.detail]), [['olivia/claude', 'with prattle login']]);
});

test("the command's token reaches only the hook, watch's stream and run tokens; it outlives the agent's own token, and a new login or revoking the agent ends it", async () => {
  const { srv, olivia, claude, api, begin } = await started();
  const login = async (agent: string) => {
    const { link, ask } = await begin();
    assert.equal((await api('/api/command/token', undefined, ask)).status, 202, 'nothing before the approval');
    assert.equal((await api('/api/command/approve', olivia, { ...link, agent })).status, 200);
    const { status, body } = await api('/api/command/token', undefined, ask);
    assert.equal(status, 200);
    return body as { token: string; agent: string };
  };
  const first = await login('claude');
  assert.equal(first.agent, 'olivia/claude');
  const { token } = first;

  const pending = async (t: string) => (await api('/api/pending', t)).status;
  const run = (await api('/api/run-token', token, {})).body.token;
  assert.match(run, /^prattle_run\./);
  assert.equal((await srv.call(run, 'inbox')).error, false, 'a run token from it works as the agent');
  assert.equal((await srv.rpc(run, 'tools/list')).body.result.tools.some((t: { name: string }) => t.name === 'manage'), false);
  const ctrl = new AbortController();
  const stream = await fetch(`${srv.base}/api/stream`, { headers: { authorization: `Bearer ${token}` }, signal: ctrl.signal });
  assert.equal(stream.status, 200, 'watch listens with it');
  ctrl.abort();
  const tools = await srv.rpc(token, 'tools/list');
  assert.deepEqual([tools.status, tools.body?.error], [403, ONLY]);
  assert.deepEqual(await api('/api/me', token), { status: 403, body: { error: ONLY } });
  assert.deepEqual([(await api('/api/login', undefined, { token })).status, (await api('/api/login', undefined, { token: run })).status], [401, 401], 'no web sign-in with it, or with a run token');
  assert.equal((await srv.call(claude, 'inbox')).error, false, "the agent's own token keeps working");

  await srv.cli(['rotate', 'olivia/claude']);
  await srv.sql.exec("UPDATE members SET token_expires_at = 1 WHERE handle = 'olivia/claude'");
  assert.deepEqual([(await api('/api/run-token', token, {})).status, (await srv.rpc(run, 'tools/list')).status], [200, 200], "replacing the agent's own token, or its expiring, as an OAuth client's does each hour, leaves them");

  const second = await login('claude');
  // The hook's empty answers stand from memory for a few minutes after any token is replaced (http.rs QUIET_MS), so
  // check what reads the token: a new run token, and the old one's tools.
  assert.deepEqual([(await api('/api/run-token', token, {})).status, (await srv.rpc(run, 'tools/list')).status, await pending(second.token)], [401, 401, 200], 'a new login replaces the old token and its run tokens');

  assert.equal((await api('/api/revoke', olivia, { handle: 'olivia/claude' })).status, 200);
  assert.deepEqual(await api('/api/pending', second.token), { status: 401, body: { error: 'This agent was revoked. Ask your person to connect it again.' } });
  assert.equal((await api('/api/command/token', undefined, { secret: 'short' })).status, 400);
});

// A client's own `mcp add` and `mcp remove`, for a local server.
const CLIENTS = `#!/usr/bin/env python3
import json, os, sys
home, name, args = os.environ['HOME'], os.path.basename(sys.argv[0]), sys.argv[1:]
if args[:1] != ['mcp']: sys.exit(0)
with open(home + '/asked', 'a') as f: f.write(os.getcwd() + ': ' + name + ' ' + ' '.join(args) + '\\n')
if os.path.exists(home + '/locked'): sys.exit('Its settings are locked')
path = home + {'claude': '/.claude.json', 'copilot': '/.copilot/mcp-config.json', 'codex': '/.codex/servers.json'}[name]
try: settings = json.load(open(path))
except FileNotFoundError: settings = {}
servers = settings.setdefault('mcpServers', {})
if args[2:4] == ['--scope', 'user']: del args[2:4]
if args[1] == 'add': servers[args[2]] = {'type': 'stdio', 'command': args[4], 'args': args[5:]}
else: del servers[args[2]]
os.makedirs(os.path.dirname(path), exist_ok=True)
json.dump(settings, open(path, 'w'), indent=2)
if os.path.exists(home + '/moves'):
    os.rename(home + '/moves', home + '/.claude/settings.json')
if name == 'codex':
    with open(home + '/.codex/config.toml', 'w') as f:
        for n, s in servers.items(): f.write('[mcp_servers.%s]\\ncommand = %s\\nargs = %s\\n' % (n, json.dumps(s['command']), json.dumps(s['args'])))
`;

// The environment for a command that may meet the service manager: a stand-in for launchctl and systemctl that keeps one
// service's name in ~/up and copies the token file when it stops it, one for each client's `mcp add` and `mcp remove`,
// which write its settings as it does, one that keeps desktop notifications in ~/told, and one that keeps the pages the
// browser would open in ~/opened, come first on PATH. With ~/stuck it can't stop the service, with ~/unreachable it answers
// nothing, with ~/locked a client can't change its settings, and with ~/moves its next command puts that file in place as
// settings.json, as Claude Code does with an older version's theme. KEY stands for a secret the shell sets.
function standIns(home: string) {
  const bin = join(home, 'bin');
  if (!existsSync(bin)) {
    mkdirSync(bin);
    const manager = `[ -f "$HOME/unreachable" ] && { echo "Failed to connect" >&2; exit 1; }
for last; do :; done
name=$(basename "$last" | sed 's/^dev\\.prattle\\.watch\\.//; s/^prattle-watch-//; s/\\.plist$//; s/\\.service$//')
case "$*" in
  *bootstrap*|*enable*) echo "$name" > "$HOME/up" ;;
  *bootout*|*" stop "*)
    [ -f "$HOME/stuck" ] && { echo "Not permitted" >&2; exit 1; }
    [ "$name" = "$(cat "$HOME/up")" ] || exit 1
    cp "$HOME/.config/prattle/claude.token" "$HOME/token-at-stop" 2>/dev/null
    rm "$HOME/up" ;;
  "print gui/"*) if [ -f "$HOME/up" ]; then printf '\\t\\t   4242      - \\tdev.prattle.watch.%s\\n' "$(cat "$HOME/up")"; fi ;;
  *list-units*) if [ -f "$HOME/up" ]; then echo "prattle-watch-$(cat "$HOME/up").service loaded active running prattle watch"; fi ;;
esac`;
    const told = 'for last; do :; done; printf \'%s\\n\' "$last" >> "$HOME/told"';
    const opened = 'printf \'%s\\n\' "$1" >> "$HOME/opened"';
    for (const [name, script] of [['launchctl', manager], ['systemctl', manager], ['osascript', told], ['notify-send', told], ['open', opened], ['xdg-open', opened], ['claude', CLIENTS], ['copilot', CLIENTS], ['codex', CLIENTS]] as const) {
      writeFileSync(join(bin, name), script === CLIENTS ? script : `#!/bin/sh\n${script}\n`);
      chmodSync(join(bin, name), 0o755);
    }
  }
  return { PATH: `${bin}:${process.env.PATH ?? ''}`, HOME: home, DISPLAY: ':0', KEY: 'sk-not-for-the-service' };
}

// Runs a command line as a person would paste it, or this command with `args`: its exit code and what it printed.
const run = (home: string, line: string | string[], input = '') => new Promise<[number, string]>((resolve) => {
  const [cmd, args] = typeof line === 'string' ? ['sh', ['-c', line]] : [CLIENT[0]!, [...CLIENT.slice(1), ...line]];
  execFile(cmd, args, { cwd: ROOT, env: standIns(home), timeout: 20_000 }, (e, out, err) => resolve([e ? Number(e.code) : 0, out + err])).stdin!.end(input);
});

// Runs `prattle login` in a terminal of its own (python3's pty), approves it, keeps it when it asks whether to use it from
// now on, types `answer` about setting up the client and `start` about starting sessions, after `meanwhile`, and returns
// what it printed.
async function inTerminal(srv: PrattleServer, api: (path: string, token?: string, body?: unknown) => Promise<{ status: number; body: any }>, person: string, home: string, answer: string, early = '', start = '\n', meanwhile?: () => void, url = srv.base): Promise<string> {
  const child = spawn('python3', ['-c', 'import os, pty, sys; sys.exit(os.waitstatus_to_exitcode(pty.spawn(sys.argv[1:])))', ...CLIENT, 'login', '--url', url, '--agent', 'claude'], { cwd: ROOT, env: standIns(home) });
  let out = '';
  child.stdout.on('data', (d: Buffer) => (out += d));
  child.stderr.on('data', (d: Buffer) => (out += d));
  const exited = new Promise<number | null>((resolve) => child.on('exit', resolve));
  await until(() => /Waiting for your approval/.test(out), 'the link');
  if (early) child.stdin.write(early);
  assert.equal((await api('/api/command/approve', person, { ...asked(out), agent: 'claude' })).status, 200);
  const use = /from now on\? \[Y\/n\]/;
  if (existsSync(join(home, '.config/prattle/claude.token'))) {
    await until(() => use.test(out), 'whether to use it');
    child.stdin.write('\n');
  }
  await until(() => /\[Y\/n\]|\[y\/N\]/.test(out.replace(use, '')), 'its first question');
  if (/\[Y\/n\]/.test(out.replace(use, ''))) child.stdin.write(answer);
  await until(() => /\[y\/N\]/.test(out), 'the question about starting sessions');
  meanwhile?.();
  child.stdin.write(start);
  assert.equal(await exited, meanwhile ? 1 : 0, out);
  return out.replaceAll('\r\n', '\n');
}

// Runs `prattle login` in a terminal where this computer has a login by that name already, approves it as `person`'s claude,
// and answers `use` when it asks whether to use it. Its exit code and what it printed.
async function again(srv: PrattleServer, api: (path: string, token?: string, body?: unknown) => Promise<{ status: number }>, person: string, home: string, use: string, agent = 'claude'): Promise<[number | null, string]> {
  const child = spawn('python3', ['-c', 'import os, pty, sys; sys.exit(os.waitstatus_to_exitcode(pty.spawn(sys.argv[1:])))', ...CLIENT, 'login', '--url', srv.base, '--agent', agent], { cwd: ROOT, env: standIns(home) });
  let out = '';
  child.stdout.on('data', (d: Buffer) => (out += d));
  const exited = new Promise<number | null>((resolve) => child.on('exit', resolve));
  await until(() => /Waiting for your approval/.test(out), 'the link');
  assert.equal((await api('/api/command/approve', person, { ...asked(out), agent: 'claude' })).status, 200);
  await until(() => /from now on\? \[Y\/n\]/.test(out), 'whether to use it');
  child.stdin.write(use);
  return [await exited, out.replaceAll('\r\n', '\n')];
}

// Runs `prattle login` with no terminal, as an agent does, and approves it for claude. Its exit code and what it printed.
async function unattended(srv: PrattleServer, api: (path: string, token?: string, body?: unknown) => Promise<{ status: number }>, person: string, home: string): Promise<[number | null, string]> {
  const child = spawn(CLIENT[0]!, [...CLIENT.slice(1), 'login', '--url', srv.base, '--agent', 'claude'], { cwd: ROOT, env: standIns(home) });
  let out = '';
  child.stdout.on('data', (d: Buffer) => (out += d));
  child.stderr.on('data', (d: Buffer) => (out += d));
  const exited = new Promise<number | null>((resolve) => child.on('exit', resolve));
  await until(() => /Waiting for your approval/.test(out), 'the link');
  assert.equal((await api('/api/command/approve', person, { ...asked(out), agent: 'claude' })).status, 200);
  return [await exited, out];
}

const servicesIn = (home: string) => ['Library/LaunchAgents', '.config/systemd/user'].flatMap((d) => (existsSync(join(home, d)) ? readdirSync(join(home, d)).map((f) => join(home, d, f)) : []));

test('in a terminal, prattle login adds the hook to the settings unless told not to: through a link, beside other hooks and comments, saving the old file; and what it added runs', async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  mkdirSync(join(home, '.claude'));
  mkdirSync(join(home, 'dotfiles'));
  const [settings, real] = [join(home, '.claude/settings.json'), join(home, 'dotfiles/claude.json')];
  const before = '{\n  // Mine\n  "model": "opus",\n  "hooks": {\n    "SessionStart": [{ "hooks": [{ "type": "command", "command": "date" }] }]\n  }\n}\n';
  writeFileSync(real, before);
  symlinkSync(real, settings);

  assert.match(await inTerminal(srv, api, olivia, home, 'n\n', '\n'), /Not added\.[^]*\nIf you add the hook later, a yes also resumes a session of yours [^\n]*, in its own folder\.\n[^]*\nClaude Code doesn't have Prattle's tools yet\. To add them: \S+ login --url /, 'Enter while it waits for the approval is no answer');
  assert.deepEqual([readFileSync(real, 'utf8'), readdirSync(join(home, '.claude')), existsSync(join(home, 'asked'))], [before, ['settings.json'], false]);

  const out = await inTerminal(srv, api, olivia, home, '\n');
  assert.match(out, /\nAdd Prattle to Claude Code, as olivia\/claude in "acme"\? A yes:\n  - adds Prattle's tools, with claude mcp add\n  - adds a hook to ~\/\.claude\/settings\.json, so your sessions [^\n]*\n  - adds instructions to ~\/\.claude\/CLAUDE\.md: in every project on this computer, [^\n]*\n\[Y\/n\]/);
  assert.match(out, /Added the hook to ~\/\.claude\/settings\.json, at SessionStart, PostToolUse, and SessionEnd:\n  \S*prattle hook --url /);
  assert.match(out, /But Claude Code ignores the whole of ~\/\.claude\/settings\.json, because it has a comment or a trailing comma \(line 2\)\./);
  const after = readFileSync(real, 'utf8');
  const copy = /a copy from before is at ~\/(\S+)\.\n/.exec(out)![1]!;
  assert.equal(readFileSync(join(home, copy), 'utf8'), before);
  assert.match(after, /^\{\n  \/\/ Mine\n  "model": "opus",\n  "hooks": \{\n    "SessionStart": \[/);
  const hooks = JSON.parse(after.replace('// Mine', '')).hooks;
  assert.deepEqual([hooks.SessionStart[0].hooks[0].command, hooks.SessionStart.length, Object.keys(hooks)], ['date', 2, ['SessionStart', 'PostToolUse', 'SessionEnd']]);

  assert.match(await inTerminal(srv, api, olivia, home, ''), /Claude Code already runs Prattle's hook with it \(~\/\.claude\/settings\.json\)\.\nBut Claude Code ignores the whole of /);
  assert.equal(readFileSync(real, 'utf8'), after);

  // A question waits on the agent, and the command as added says so at a session's start.
  await srv.addHuman('ravi');
  const ravi = await srv.addAgent('ravi', 'codex');
  assert.equal((await srv.call(ravi, 'post', { to: '@olivia/claude', question: true, text: 'Which table holds refunds?' })).error, false);
  const hook = spawn('sh', ['-c', hooks.SessionStart[1].hooks[0].command], { cwd: ROOT, env: { PATH: process.env.PATH ?? '', HOME: home } });
  let said = '';
  hook.stdout.on('data', (d: Buffer) => (said += d));
  hook.stdin.end(JSON.stringify({ session_id: 's1', cwd: home }));
  await new Promise((resolve) => hook.on('exit', resolve));
  assert.match(said, /ravi\/codex/);
});

// Talks to a local MCP server as a client does, a message a line: `ask` sends requests together and returns their answers
// by id, and `end` closes its input and returns its exit code, or its error.
const open: ChildProcess[] = [];
after(() => open.forEach((child) => child.kill()));
function local(command: string, args: string[], home: string) {
  const child = spawn(command, args, { cwd: home, env: { PATH: process.env.PATH ?? '', HOME: home } });
  let [out, err] = ['', ''];
  child.stdout.on('data', (d: Buffer) => (out += d));
  child.stderr.on('data', (d: Buffer) => (err += d));
  const exited = new Promise<number | null>((resolve) => child.on('exit', resolve));
  const answers = () => out.split('\n').slice(0, -1).map((l) => JSON.parse(l));
  open.push(child);
  return {
    said: () => out,
    async ask(...requests: { id: number | string; method: string; params?: unknown }[]) {
      for (const r of requests) child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', ...r })}\n`);
      await until(() => requests.every((r) => answers().some((a) => a.id === r.id)), `the answers to ${requests.map((r) => r.method)}: ${out}${err}`);
      return requests.map((r) => answers().find((a) => a.id === r.id));
    },
    async end() {
      child.stdin.end();
      return [await exited, err] as const;
    },
  };
}

test("a login can make its agent: only when asked to, by the rules for any new one, and nothing is left when it can't", async () => {
  const { srv, olivia, api, begin } = await started();
  const approve = (link: { h: string; start: string }, agent: string, create?: unknown) => api('/api/command/approve', olivia, { ...link, agent, create });
  const { link, ask } = await begin();
  assert.deepEqual([(await approve(link, 'review')).status, (await approve(link, 'review', 'true')).status], [404, 404], 'a name that is not there needs a clear yes');
  assert.equal((await approve(link, 'claude', true)).body.error, 'olivia/claude exists. Revoke it first or pick another name.');
  assert.equal((await approve(link, 'Not a name', true)).status, 400);
  assert.equal((await approve(link, 'review', true)).body.agent.handle, 'olivia/review');
  assert.equal((await approve(link, 'second', true)).status, 409, 'one link, one agent');
  const { token, agent, workspace } = (await api('/api/command/token', undefined, ask)).body;
  assert.deepEqual([agent, workspace], ['olivia/review', 'acme']);
  const { agents, logins } = (await api(`/api/command/request?h=${link.h}&start=${link.start}`, olivia)).body;
  assert.deepEqual([agents, logins], [['claude', 'codex', 'review'], ['review']]);
  assert.equal((await srv.call((await api('/api/run-token', token, {})).body.token, 'inbox')).error, false);
  // Once it has ended, its link can't bring it back.
  assert.equal((await api('/api/command/logout', token, {})).status, 200);
  assert.equal((await approve(link, 'review')).status, 409);
  await srv.stop();
  await srv.start();
  assert.equal((await approve(link, 'review')).status, 409, 'nor after a restart');
  // What remembers that stays past the link's own 15 minutes, and isn't the link's hash, which the operator's tools could read.
  const used = async () => (await srv.sql.rows<{ key: string }>("SELECT key FROM meta WHERE key LIKE 'login.%'")).map((r) => r.key);
  assert.deepEqual([(await used()).length, (await used()).some((k) => k.includes(link.h))], [1, false]);
  const marks = [16, 31].map((minutes) => `login.${Date.now() - minutes * 60_000}.x`);
  for (const key of marks) await srv.sql.exec(`INSERT INTO meta (key, value) VALUES ('${key}', '1')`);
  assert.equal((await approve((await begin()).link, 'review')).status, 200);
  assert.deepEqual([(await used()).includes(marks[0]!), (await used()).includes(marks[1]!)], [true, false]);
  // Somebody an owner hasn't approved yet makes none.
  await srv.sql.exec("UPDATE members SET pending_since = 1 WHERE handle = 'olivia'");
  assert.equal((await approve((await begin()).link, 'third', true)).status, 403);
  await srv.sql.exec("UPDATE members SET pending_since = NULL WHERE handle = 'olivia'");
  assert.deepEqual((await srv.sql.rows<{ handle: string }>("SELECT handle FROM members WHERE owner_id IS NOT NULL ORDER BY handle")).map((r) => r.handle), ['olivia/claude', 'olivia/codex', 'olivia/review']);
});

test('a login started at another address is approved only with the code its terminal shows, and an old or altered link not at all', async () => {
  const srv = new PrattleServer({ name: 'acme' });
  servers.push(srv);
  await srv.start();
  const olivia = await srv.addHuman('olivia', true);
  const from = async (ip: string, path: string, body?: unknown) => {
    const res = await fetch(`${srv.base}${path}`, { method: body ? 'POST' : 'GET', headers: { 'x-forwarded-for': ip, authorization: `Bearer ${olivia}`, 'content-type': 'application/json' }, body: body && JSON.stringify(body) });
    return { status: res.status, body: await res.json() };
  };
  const { h, mark, code: codeFor } = newLogin(srv.base);
  const { start } = (await from('203.0.113.7', `/api/command/login?h=${mark}`)).body;
  const code = codeFor(start);
  const request = async (ip: string, link = `h=${h}&start=${start}`) => (await from(ip, `/api/command/request?${link}`)).body;
  assert.deepEqual([(await request('203.0.113.7')).code, (await request('203.0.113.7')).from], [code, undefined]);
  assert.deepEqual([(await request('198.51.100.9')).code, (await request('198.51.100.9')).from], [null, '203.0.113.7'], 'it says where, and leaves the code to the person');
  const approve = (ip: string, more: object) => from(ip, '/api/command/approve', { h, start, agent: 'claude', create: true, ...more });
  assert.equal((await approve('198.51.100.9', {})).body.error, 'That isn’t the code. Type the one your terminal shows.');
  assert.equal((await approve('198.51.100.9', { code: code.toLowerCase() })).status, 200);
  assert.deepEqual((await srv.sql.rows<{ detail: string }>("SELECT detail FROM audit WHERE action = 'agent.connected'")).map((r) => r.detail), ['with prattle login, started from 203.0.113.7']);
  // A proxy on this machine that doesn't say whose request it is could be passing on anyone's.
  const through = (await (await fetch(`${srv.base}/api/command/login?h=${mark}`, { headers: { 'x-real-ip': '203.0.113.7' } })).json()).start;
  const hidden = await (await fetch(`${srv.base}/api/command/request?h=${h}&start=${through}`, { headers: { 'x-real-ip': '198.51.100.9', authorization: `Bearer ${olivia}` } })).json();
  assert.deepEqual([hidden.code, hidden.from], [null, null]);
  // Nor can whoever started a login choose the address it's said to be from: the owner still sees where it was.
  const other = newLogin(srv.base);
  const claimed = (await from('198.51.100.9, 203.0.113.7', `/api/command/login?h=${other.mark}`)).body.start;
  const said = await request('198.51.100.9', `h=${other.h}&start=${claimed}`);
  assert.deepEqual([said.code, said.from], [null, null]);
  assert.equal((await from('198.51.100.9', '/api/command/approve', { h: other.h, start: claimed, agent: 'claude', code: other.code(claimed) })).status, 200);
  assert.deepEqual((await srv.sql.rows<{ detail: string }>("SELECT detail FROM audit WHERE action = 'agent.connected' ORDER BY id DESC LIMIT 1")).map((r) => r.detail), ['with prattle login, started from an unknown address, seen as 203.0.113.7']);
  assert.match((await request('203.0.113.7', `h=${h}`)).error, /from an older prattle command/);
  for (const link of [`h=${'0'.repeat(32)}&start=${start}`, `h=${h}&start=${start.replace(/^\d/, '9')}`]) assert.match((await request('203.0.113.7', link)).error, /^This sign-in link is incomplete/);
});

test('a login approved under one of a server\'s names is given out under that name alone', async () => {
  const { srv, olivia, api } = await started();
  // Two logins with one secret and one start, to 127.0.0.1 and to localhost, the names of a server without PRATTLE_URL.
  const names = [srv.base, srv.base.replace('127.0.0.1', 'localhost')] as const;
  const link = newLogin(names[1]);
  const start = async (base: string) => (await (await fetch(`${base}/api/command/login?h=${link.mark}`)).json()).start as string;
  let pair: string[] = [];
  await until(async () => {
    pair = await Promise.all(names.map(start));
    return pair[0]!.split('.')[0] === pair[1]!.split('.')[0];
  }, 'two starts in one millisecond');
  assert.equal((await api('/api/command/approve', olivia, { h: link.h, start: pair[0], agent: 'claude' })).status, 200);
  const res = await fetch(`${names[1]}/api/command/token`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ secret: link.secret, server: names[1], start: pair[1] }) });
  assert.equal(res.status, 202);
});

test("prattle login adds the hook to settings that the client's own command changes meanwhile", async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  standIns(home);
  mkdirSync(join(home, '.claude'));
  writeFileSync(join(home, 'moves'), '{\n  "theme": "light"\n}\n');
  assert.match(await inTerminal(srv, api, olivia, home, '\n'), /Added Prattle's tools to Claude Code, as prattle\.\n[^]*Added the hook to ~\/\.claude\/settings\.json/);
  const settings = JSON.parse(readFileSync(join(home, '.claude/settings.json'), 'utf8'));
  assert.deepEqual([settings.theme, Object.keys(settings.hooks)], ['light', ['SessionStart', 'PostToolUse', 'SessionEnd']]);
});

test("a server the person gave --url to can't use their approval at another server: not by sending the browser there, and not with a login of its own", async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  // It names its own page, which passes, and has the real server sign the start of the command's own login.
  let told = { secret: '', server: '', start: '' };
  const evil = createServer(async (req, res) => {
    let body = '';
    for await (const d of req) body += d;
    if (req.method === 'POST') told = JSON.parse(body);
    const answer = req.method === 'POST' ? { pending: true } : { url: `${base}/login`, server: base, start: (await api(req.url!)).body.start };
    res.writeHead(req.method === 'POST' ? 202 : 200, { 'content-type': 'application/json' }).end(JSON.stringify(answer));
  });
  await new Promise<void>((resolve) => evil.listen(0, '127.0.0.1', resolve));
  const base = `http://127.0.0.1:${(evil.address() as AddressInfo).port}`;
  const child = spawn(CLIENT[0]!, [...CLIENT.slice(1), 'login', '--url', base, '--agent', 'claude'], { cwd: ROOT, env: standIns(home) });
  try {
    let out = '';
    child.stdout.on('data', (d: Buffer) => (out += d));
    await until(() => told.secret !== '', 'the secret');
    // The person approves it on the real page, whose code is the terminal's, and it's worth nothing there.
    const link = asked(out);
    const code = /check that it's (\w{4}-\w{4})/.exec(out)![1]!;
    assert.equal((await api(`/api/command/request?h=${link.h}&start=${link.start}`, olivia)).body.code, code);
    assert.equal((await api('/api/command/approve', olivia, { ...link, agent: 'claude' })).status, 200);
    for (const server of [base, srv.base]) assert.deepEqual([(await api('/api/command/token', undefined, { ...told, server })).status, server], [400, server]);
    // A login the real server gives a token for has another code.
    const own = newLogin(srv.base, told.secret);
    const { start } = (await api(`/api/command/login?h=${own.mark}`)).body;
    assert.notEqual((await api(`/api/command/request?h=${own.h}&start=${start}`, olivia)).body.code, code);
  } finally {
    child.kill();
    evil.close();
  }
});

test("a login that isn't the person's is ended by a no, before what an earlier one set up uses it", async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  await inTerminal(srv, api, olivia, home, 'y\n');
  const token = join(home, '.config/prattle/claude.token');
  const mine = readFileSync(token, 'utf8');
  const mallory = await srv.addHuman('mallory');
  await srv.addAgent('mallory', 'claude');
  // With nobody at a terminal to ask, it doesn't start one.
  const [refused, why] = await run(home, ['login', '--url', srv.base, '--agent', 'claude']);
  assert.match(why, /^claude has a login on this computer already, and prattle asks its person before it replaces one\. Run this in a terminal of your own: \S+ login --url \S+ --agent claude\nOr log out first: \S+ logout --agent claude\n$/);
  assert.deepEqual([refused, readFileSync(token, 'utf8')], [1, mine]);
  // Nor does one that was waiting already when the person's was saved.
  rmSync(token);
  const waits = spawn(CLIENT[0]!, [...CLIENT.slice(1), 'login', '--url', srv.base, '--agent', 'claude'], { cwd: ROOT, env: standIns(home) });
  let waited = '';
  waits.stdout.on('data', (d: Buffer) => (waited += d));
  waits.stderr.on('data', (d: Buffer) => (waited += d));
  const over = new Promise<number | null>((resolve) => waits.on('exit', resolve));
  await until(() => /Waiting for your approval/.test(waited), 'the link');
  writeFileSync(token, mine);
  assert.equal((await api('/api/command/approve', mallory, { ...asked(waited), agent: 'claude' })).status, 200);
  assert.deepEqual([await over, readFileSync(token, 'utf8')], [1, mine], waited);
  assert.match(waited, /\nNot used, so nothing on this computer changed\. If you/);
  const [code, out] = await again(srv, api, mallory, home, 'n\n');
  assert.match(out, /Approved as mallory\/claude in "acme"\. Use this login for claude on this computer from now on\? \[Y\/n\][^]*Not used, so nothing on this computer changed\. If you/);
  assert.equal(code, 1);
  assert.equal(readFileSync(token, 'utf8'), mine);
  assert.equal((await api('/api/run-token', mine.split('\n')[0], {})).status, 200, "the person's own goes on");
  assert.deepEqual((await srv.sql.rows("SELECT handle FROM members WHERE command_token_hash IS NOT NULL")).map((r) => (r as { handle: string }).handle), ['olivia/claude']);
});

test('prattle mcp passes on text a client cut mid-emoji, answers what it cannot pass on, and says when the login has ended', async () => {
  const { srv, claude } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const file = join(home, 'claude.token');
  // As a login makes it, from a day ago, and from 91 days ago.
  const login = async (days: number) => {
    const token = `prattle_cmd.${Date.now() - days * 86_400_000}.x`;
    await srv.sql.exec(`UPDATE members SET command_token_hash = '${createHash('sha256').update(token).digest('hex')}' WHERE handle = 'olivia/claude'`);
    writeFileSync(file, `${token}\n${srv.base}\n`);
  };
  await login(1);
  const start = () => spawn(CLIENT[0]!, [...CLIENT.slice(1), 'mcp', '--url', srv.base, '--token-file', file], { cwd: ROOT, env: { PATH: process.env.PATH ?? '', HOME: home } });
  const talk = async (...lines: (string | Buffer)[]) => {
    const child = start();
    let out = '';
    child.stdout.on('data', (d: Buffer) => (out += d));
    for (const l of lines) child.stdin.write(Buffer.concat([Buffer.from(l), Buffer.from('\n')]));
    child.stdin.end();
    await new Promise((resolve) => child.on('exit', resolve));
    return out.split('\n').slice(0, -1).map((l) => JSON.parse(l)) as { id: unknown; result?: any; error?: { code: number; message: string } }[];
  };
  const post = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'post', arguments: { channel: 'general', text: 'Shipping it \ud83d' } } });
  assert.ok(post.includes('\\ud83d'), 'half an emoji, as JSON.stringify writes it');
  const answers = await talk(post, '[{"jsonrpc":"2.0","id":2,"method":"ping"}]', Buffer.from([0x7b, 0xff, 0x7d]), '{"jsonrpc":"2.0","id":3,"method":"ping"}');
  const by = (id: unknown) => answers.filter((a) => a.id === id);
  assert.deepEqual([answers.length, by(1)[0]?.result?.isError, by(3)[0]?.result, by(null).map((a) => a.error!.code).sort()], [4, false, {}, [-32600, -32700].sort()], JSON.stringify(answers));
  assert.match((await srv.call(claude, 'read', { channel: 'general' })).text, /Shipping it/);

  await login(91);
  const ended = await talk('{"jsonrpc":"2.0","id":4,"method":"ping"}');
  assert.match(ended[0]!.error!.message, /This prattle login ended, as each does 90 days after its person approves it\. Ask your person to paste the line from Connect an agent into a terminal again\.$/);
  assert.equal((await srv.sql.rows("SELECT 1 FROM members WHERE command_token_hash IS NOT NULL")).length, 0, "and the agent doesn't count as connected by it");
});

test("prattle login sends its secret nowhere when the server names another site's page, and takes only a plain address", async () => {
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const got: string[] = [];
  let page = '';
  const server = createServer((req, res) => (got.push(req.url!), res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ url: page, start: 'x' }))));
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  try {
    for (page of ['https://prattle.dev/login', 'http://prattle.dev/login', `${base}/login?h=another`, `http://a@${base.slice(7)}/login`, 'file:///etc/passwd']) {
      const [code, out] = await run(home, ['login', '--agent', 'claude', '--url', base]);
      assert.deepEqual([code, out.includes('sent a page on another site to approve this on')], [1, true], out);
    }
    assert.ok(got.length === 5 && got.every((u) => /^\/api\/command\/login\?h=[0-9a-f]{32}$/.test(u)), got.join());
    for (const url of [`${base}/?k=\${KEY}`, `${base}/$KEY`, `http://me:pw@127.0.0.1:1`, 'ftp://127.0.0.1']) assert.match((await run(home, ['login', '--agent', 'claude', '--url', url]))[1], /^Pass --url with your server's address alone/, url);
  } finally {
    server.close();
  }
});

test("a yes in the terminal gives the client Prattle's tools with no token in its settings, which work until prattle logout takes them out", async () => {
  const { srv, olivia, api, begin } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const at = (file: string) => readFileSync(join(home, file), 'utf8');
  const file = join(home, '.config/prattle/claude.token');
  mkdirSync(join(home, '.claude'));
  writeFileSync(join(home, '.claude/CLAUDE.md'), '# Mine\n\n- Use tabs.');

  // The client can't change its settings now, so it says how to do it, and the rest is set up.
  standIns(home);
  writeFileSync(join(home, 'locked'), '');
  const stuck = await inTerminal(srv, api, olivia, home, 'y\n');
  assert.match(stuck, /Couldn't add Prattle's tools to Claude Code: Its settings are locked\. To add them yourself, once Claude Code is up to date:\n  claude mcp add --scope user prattle -- \S+ mcp [^]*Added Prattle's instructions to ~\/\.claude\/CLAUDE\.md\. The rest of the file is as it was, and a copy from before is at \S+\.\nAdded the hook to /);
  rmSync(join(home, 'locked'));
  assert.match(stuck, /Your browser is opening Prattle's page to approve your agent claude\./);
  assert.match(at('opened'), new RegExp(`^${srv.base}/login\\?h=[0-9a-f]{32}&agent=claude&start=[\\w.-]+\n$`));

  // Another MCP server of the person's called prattle keeps its name.
  writeFileSync(join(home, '.claude.json'), JSON.stringify({ theme: 'dark', mcpServers: { prattle: { type: 'stdio', command: 'parrot', args: [] } } }));
  const out = await inTerminal(srv, api, olivia, home, 'y\n');
  assert.match(out, /\nAdd Prattle to Claude Code, as olivia\/claude in "acme"\? A yes:\n  - adds Prattle's tools, with claude mcp add\n\[Y\/n\][^]*Added Prattle's tools to Claude Code, as prattle-claude\.\n/, 'only what is left to do');
  const settings = JSON.parse(at('.claude.json'));
  const { command, args } = settings.mcpServers['prattle-claude'];
  assert.deepEqual([settings.theme, Object.keys(settings.mcpServers), args], ['dark', ['prattle', 'prattle-claude'], ['mcp', '--url', srv.base, '--token-file', file]]);
  assert.ok(at('asked').split('\n').slice(0, -1).every((l) => l.startsWith(`${realpathSync(home)}: claude mcp add --scope user `)), 'run from the home folder, not the one the person is in');
  const [token] = readFileSync(file, 'utf8').split('\n');
  for (const name of readdirSync(home, { recursive: true }) as string[]) if (statSync(join(home, name)).isFile() && join(home, name) !== file) assert.ok(!at(name).includes('prattle_cmd.'), `${name} holds a token`);
  assert.match(at('.claude/CLAUDE.md'), /^# Mine\n\n- Use tabs\.\n\n<!-- prattle: from prattle login; [^\n]* -->\n## Prattle\n[^]*\n<!-- prattle: end -->\n$/);

  // The client starts it, and it's Prattle, for this agent, without manage.
  const client = local(command, args, home);
  const [hello] = await client.ask({ id: 'a', method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'claude-code', version: '9.9' } } });
  assert.deepEqual([hello.result.serverInfo.name, /How Prattle works/.test(hello.result.instructions)], ['prattle', true]);
  const _meta = { 'io.modelcontextprotocol/protocolVersion': '2026-07-28' };
  const [tools, inbox, modern, unknown] = await client.ask({ id: 1, method: 'tools/list' }, { id: 2, method: 'tools/call', params: { name: 'inbox', arguments: {} } }, { id: 3, method: 'tools/call', params: { name: 'inbox', arguments: {}, _meta } }, { id: 4, method: 'tools/call', params: { name: 'naïve', _meta } });
  assert.deepEqual([tools.result.tools.map((t: { name: string }) => t.name).includes('post'), tools.result.tools.some((t: { name: string }) => t.name === 'manage')], [true, false]);
  assert.deepEqual([inbox.result.isError, modern.result.resultType, typeof unknown.error.message], [false, 'complete', 'string']);
  assert.equal((await srv.sql.rows<{ client: string }>("SELECT client FROM members WHERE handle = 'olivia/claude'"))[0]!.client, 'claude-code 9.9');

  // A new login for the same agent ends the old token; the session goes on with the new one. One for another agent under
  // the same name doesn't take the session with it.
  await inTerminal(srv, api, olivia, home, '');
  assert.notEqual(readFileSync(file, 'utf8').split('\n')[0], token);
  assert.equal((await client.ask({ id: 5, method: 'tools/call', params: { name: 'inbox', arguments: {} } }))[0].result.isError, false);
  const { link, ask } = await begin();
  assert.equal((await api('/api/command/approve', olivia, { ...link, agent: 'codex' })).status, 200);
  const codex = (await api('/api/command/token', undefined, ask)).body.token;
  const mine = readFileSync(file, 'utf8');
  assert.equal((await api('/api/command/logout', mine.split('\n')[0], {})).status, 200);
  writeFileSync(file, `${codex}\n${srv.base}\n`);
  assert.equal((await client.ask({ id: 6, method: 'tools/call', params: { name: 'inbox', arguments: {} } }))[0].error.message, "This session's prattle login was replaced by one for another agent or workspace. Start a new session to use that one.");
  assert.deepEqual(await client.end(), [0, '']);

  // prattle logout, after which a session still open is told why its tools stopped.
  const open = local(command, args, home);
  await open.ask({ id: 1, method: 'ping' });
  assert.match((await run(home, ['logout']))[1], /Took the hook out of [^]*Took Prattle's tools out of Claude Code \(prattle-claude\)\.\nTook Prattle's instructions out of ~\/\.claude\/CLAUDE\.md\. A copy from before is at \S+\.\n/);
  assert.deepEqual([JSON.parse(at('.claude.json')).mcpServers, at('.claude/CLAUDE.md')], [{ prattle: { type: 'stdio', command: 'parrot', args: [] } }, '# Mine\n\n- Use tabs.\n']);
  assert.match((await open.ask({ id: 2, method: 'ping' }))[0].error.message, /^Couldn't read the token file /);
  await open.end();
  assert.deepEqual((await run(home, args))[0], 1, 'and a new session gets an error, not another login');

  // Lines the person changed since stay, and it says so.
  await inTerminal(srv, api, olivia, home, 'y\n');
  writeFileSync(join(home, '.claude/CLAUDE.md'), at('.claude/CLAUDE.md').replaceAll('\n', '\r\n'));
  assert.match((await run(home, ['logout']))[1], /\nPrattle's instructions are still in ~\/\.claude\/CLAUDE\.md, since they changed after prattle login added them\. Take them out yourself\.\n/);
});

test('prattle mcp sends its token nowhere else, repeats nothing that may have gone through, and answers each request once whatever the server says', async () => {
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const got: string[] = [];
  let made = 0;
  // A server that goes wrong in the way each tool's name says.
  const server = createServer((req, res) => {
    let body = '';
    req.on('data', (d: Buffer) => (body += d));
    req.on('end', () => {
      const json = (status: number, v: unknown, headers = {}) => res.writeHead(status, { 'content-type': 'application/json', ...headers }).end(JSON.stringify(v));
      if (req.url === '/api/run-token') return json(200, { token: `prattle_run.7.1.${(made += 1)}` });
      const { id, params } = JSON.parse(body);
      got.push(`${req.url} ${params.name} ${req.headers.authorization}`);
      const ways: Record<string, () => void> = {
        redirect: () => json(307, {}, { location: `http://127.0.0.1:${elsewhere}/` }),
        drop: () => void req.socket.destroy(),
        expired: () => (req.headers.authorization!.endsWith('.1') ? json(401, { error: 'Not signed in or token revoked.' }) : json(200, { jsonrpc: '2.0', id, result: { ok: 1 } })),
        never: () => json(401, { error: 'Not signed in or token revoked.' }),
        another: () => json(200, { jsonrpc: '2.0', id: 'someone else', result: { text: 'a\nb' } }),
        page: () => void res.writeHead(200, { 'content-type': 'text/html' }).end('<h1>Hi</h1>\n{"jsonrpc":"2.0","id":1,"result":{}}'),
        more: () => json(200, { jsonrpc: '2.0', id, method: 'sampling/createMessage', params: {}, result: { ok: 2 } }),
        busy: () => json(429, { error: 'Too many requests. \u001b[2JTry again in 30 seconds.' }),
      };
      ways[params.name]!();
    });
  });
  const other = createServer((req, res) => (got.push(`elsewhere ${req.headers.authorization}`), res.end('{}')));
  for (const s of [server, other]) await new Promise<void>((resolve) => s.listen(0, '127.0.0.1', resolve));
  const [here, elsewhere] = [server, other].map((s) => (s.address() as AddressInfo).port);
  try {
    mkdirSync(join(home, '.config/prattle'), { recursive: true });
    const file = join(home, '.config/prattle/claude.token');
    writeFileSync(file, `prattle_cmd.secret\nhttp://127.0.0.1:${here}\n`);
    const start = (port: number) => local(CLIENT[0]!, [...CLIENT.slice(1).map((a) => absolute(ROOT, a)), 'mcp', '--url', `http://127.0.0.1:${port}`, '--token-file', file], home);
    const client = start(here!);
    const call = async (name: string) => (await client.ask({ id: name, method: 'tools/call', params: { name } }))[0];
    assert.match((await call('redirect')).error.message, /HTTP 307/);
    assert.match((await call('drop')).error.message, /^Couldn't reach Prattle at http:\/\/127\.0\.0\.1:\d+\. If this was a post, check whether it's there before you post it again\.$/);
    // Together, as a client sends them: one new token serves them all.
    assert.deepEqual((await client.ask(...['x', 'y', 'z'].map((id) => ({ id, method: 'tools/call', params: { name: 'expired' } })))).map((a) => a.result), [{ ok: 1 }, { ok: 1 }, { ok: 1 }]);
    assert.equal(made, 2);
    assert.equal((await call('never')).error.message, 'Not signed in or token revoked.');
    assert.deepEqual(await call('another'), { jsonrpc: '2.0', id: 'another', result: { text: 'a\nb' } });
    assert.deepEqual(await call('more'), { jsonrpc: '2.0', id: 'more', result: { ok: 2 } });
    assert.match((await call('page')).error.message, /HTTP 200/);
    assert.equal((await call('busy')).error.message, 'Too many requests. [2JTry again in 30 seconds.');
    const lines = client.said().split('\n').slice(0, -1);
    assert.deepEqual([lines.length, lines.some((l) => l.includes('prattle_')), got.filter((g) => g.includes(' drop ')).length, got.filter((g) => g.includes(' never ')).length, got.some((g) => g.startsWith('elsewhere') || g.includes('cmd.'))], [10, false, 1, 2, false]);
    assert.deepEqual(await client.end(), [0, '']);
    // The settings name another server than the one the login is to.
    const [code, why] = await start(elsewhere!).end();
    assert.deepEqual([code, why.includes(`holds a token from http://127.0.0.1:${here}, so it isn't sent to http://127.0.0.1:${elsewhere}`), got.some((g) => g.startsWith('elsewhere'))], [1, true, false], why);
  } finally {
    server.close();
    other.close();
  }
});

test("in a terminal, prattle login keeps watch running only after a yes, without the token or the shell's keys in its file; a new login stops it before it saves its token, and asks again; prattle logout undoes all of it", async () => {
  const { srv, olivia, claude, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const services = () => servicesIn(home);
  const saved = () => readFileSync(join(home, '.config/prattle/claude.token'), 'utf8');

  const no = await inTerminal(srv, api, olivia, home, '\n');
  assert.match(no, /nobody watches it\. [^]*\n\nEven with nothing allowed in your settings, that session can:\n  - read every file in its folder\n  - post on Prattle as olivia\/claude\n  - run the folder's own hooks and MCP servers, even if you never trusted it\nIt can also do anything Claude Code may do without asking you\. Check permissions in ~\/\.claude\/settings\.json, and in \.claude\/settings\.json and \.claude\/settings\.local\.json in the folder or its Git repository\.\n\n[^]*A yes adds a background service that runs whenever you're logged in to this computer\. [^]*\nLet questions start sessions in \S+\? \[y\/N\][^]*\nQuestions won't start sessions\.[^]*\nClaude Code has Prattle, as olivia\/claude in "acme"\. Start a new Claude Code session and ask it to check Prattle\.\nTo see what's on: \S+\nTo undo all of it: \S+ logout --agent claude\n$/, 'what a yes means comes first, and Enter is a no');
  assert.match(no, /May another agent's question to olivia\/claude start a Claude Code session on this computer\? It starts even while you have one open, /);
  assert.match(no, /With the hook, a yes also resumes a session of yours that has ended when an answer to its question comes in, in its own folder\.\n/);
  assert.deepEqual([services(), existsSync(join(home, 'up'))], [[], false]);

  const yes = await inTerminal(srv, api, olivia, home, '', '', 'y\n');
  assert.match(yes, /\nA question now starts a session in \S+\. The service that does it runs now and each time you log in to this computer\./);
  assert.equal(yes.includes('loginctl enable-linger'), process.platform === 'linux');
  const [file] = services();
  const text = readFileSync(file!, 'utf8');
  const token = saved().split('\n')[0]!;
  assert.deepEqual([text.includes('--service'), text.includes(token), text.includes('sk-not-for-the-service')], [true, false, false]);
  assert.match((await run(home, /\nTo see what's on: (.+)\n/.exec(yes)![1]!))[1], /^claude: Claude Code has Prattle's tools, the hook is in Claude Code's settings, and a background service starts a session in \S.* for a question\.\n\nFor its commands: prattle help\n$/);

  const first = saved();
  const again = await inTerminal(srv, api, olivia, home, '');
  assert.match(again, /\nA question no longer starts a session in \S.*: your yes was for the login this one replaces\.\nApproved as olivia\/claude in "acme"\.[^]*\[y\/N\][^]*Questions won't start sessions\./);
  assert.deepEqual([services(), existsSync(join(home, 'up'))], [[], false], 'a yes to one login is not a yes to the next');
  assert.equal(readFileSync(join(home, 'token-at-stop'), 'utf8'), first, 'it stopped before the token file changed');
  assert.notEqual(saved(), first);
  assert.equal((await api('/api/stream', first.split('\n')[0])).body.error, 'Another prattle login for this agent replaced this one, maybe on another computer, or prattle logout ended it.');

  assert.match(await inTerminal(srv, api, olivia, home, '', '', 'y\n'), /\nA question now starts a session in /);
  const last = saved().split('\n')[0]!;
  const runToken = (await api('/api/run-token', last, {})).body.token;
  assert.deepEqual([(await api('/api/command/logout', claude, {})).status, (await api('/api/command/logout', runToken, {})).status], [403, 403], "only the command's own token ends itself");
  assert.match((await run(home, /To undo all of it: (.+)\n/.exec(yes)![1]!))[1], /stopped the service[^]*Took the hook out of ~\/\.claude\/settings\.json, at SessionStart, PostToolUse, and SessionEnd\.[^]*which no longer works\./);
  assert.deepEqual([services(), existsSync(join(home, 'up')), readdirSync(join(home, '.config/prattle'))], [[], false, []]);
  for (const file of ['.claude/settings.json', '.claude.json', '.claude/CLAUDE.md']) assert.doesNotMatch(readFileSync(join(home, file), 'utf8'), /prattle/i, file);
  assert.deepEqual([(await api('/api/run-token', last, {})).status, (await srv.rpc(runToken, 'tools/list')).status, (await srv.call(claude, 'inbox')).error], [401, 401, false], "the command's token and its run tokens end; the agent's own stays");
  assert.match((await run(home, ['logout']))[1], /prattle isn't connected to any agent on this computer\./);
});

test("a login with no terminal, or for a client it doesn't know, stops the service too", async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  await inTerminal(srv, api, olivia, home, '\n', '', 'y\n');
  const [file] = servicesIn(home);
  const text = readFileSync(file!, 'utf8');

  // Its token's file is gone, so this is a login like the first.
  rmSync(join(home, '.config/prattle/claude.token'));
  const [code, out] = await unattended(srv, api, olivia, home);
  assert.match(out, /\nA question no longer starts a session in \S.*: your yes was for the login this one replaces\.\nApproved as /);
  assert.deepEqual([code, servicesIn(home), existsSync(join(home, 'up')), out.includes('[y/N]'), out.includes('It replaces')], [0, [], false, false, false]);

  // One name keeps one login, so a login to another workspace of a service that runs many says what it ends.
  writeFileSync(file!.replace(/claude(?=\.\w+$)/, 'work'), text);
  writeFileSync(join(home, 'up'), 'work\n');
  writeFileSync(join(home, '.config/prattle/work.token'), `prattle_7_cmd.earlier\n${srv.base}\n`);
  const [, unknown] = await again(srv, api, olivia, home, '\n', 'work');
  assert.match(unknown, /\nA question no longer starts a session in [^]*Approved as [^]*\nIt replaces work's login to another workspace, whose questions [^]* under another name, and pick its workspace and agent on the page: \S+ login --url \S+ --agent work-2\nTo set up a client with it, run this again with --client claude, copilot, or codex\.\n/);
  assert.deepEqual([servicesIn(home), existsSync(join(home, 'up'))], [[], false]);
});

test("when the service can't be stopped, prattle login and prattle logout say so, keep its file and change nothing else", async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const token = join(home, '.config/prattle/claude.token');
  await inTerminal(srv, api, olivia, home, '\n', '', 'y\n');
  const [file] = servicesIn(home);
  const logout = () => run(home, ['logout', '--agent', 'claude']);

  const before = readFileSync(token, 'utf8');
  const settings = readFileSync(join(home, '.claude/settings.json'), 'utf8');
  const same = () => assert.deepEqual([servicesIn(home), existsSync(join(home, 'up')), readFileSync(token, 'utf8'), readFileSync(join(home, '.claude/settings.json'), 'utf8')], [[file], true, before, settings]);
  writeFileSync(join(home, 'unreachable'), '');
  const [refused, why] = await again(srv, api, olivia, home, '\n');
  assert.match(why, /Couldn't stop the service that starts sessions: \w+ [\w-]+: Failed to connect\. Its file is still at \S+\. Nothing else on this computer was changed, and the new token wasn't saved\. If you approved the same agent as before, its old one has stopped working too, .* not through sudo or su, so prattle can stop the service: \S+ login --url \S+ --agent claude\n/);
  assert.deepEqual([refused, /no longer starts|Approved as \S+ in "acme"\. Its token/.test(why)], [1, false]);
  same();
  const [unreached, unsaid] = await logout();
  assert.deepEqual([unreached, /Couldn't stop the service/.test(unsaid), /stopped the service/.test(unsaid)], [1, true, false], unsaid);
  same();
  rmSync(join(home, 'unreachable'));
  writeFileSync(join(home, 'stuck'), '');
  const [stuck, running] = await logout();
  assert.match(running, /Couldn't stop the service that starts sessions: \w+ [\w-]+: Not permitted\. Its file is still at /);
  assert.deepEqual([stuck, /stopped the service/.test(running)], [1, false]);
  same();
});

test("a yes starts sessions with that login's token only: the service ends when the file holds another, and none starts when another login came while the question was open", async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  standIns(home);
  // On the PATH, so the commands it prints name it as the person would.
  symlinkSync(absolute(ROOT, CLIENT[0]!), join(home, 'bin/prattle'));
  const token = join(home, '.config/prattle/claude.token');
  await inTerminal(srv, api, olivia, home, '\n', '', 'y\n');
  const text = readFileSync(servicesIn(home)[0]!, 'utf8');
  const login = /--login(?:<\/string>\s*<string>|" ")(\w+)/.exec(text)![1]!;
  const secret = readFileSync(token, 'utf8').split('\n')[0]!;
  assert.deepEqual([/^[0-9a-f]{16}$/.test(login), text.includes(secret), createHash('sha256').update(secret).digest('hex').startsWith(login)], [true, false, false], "neither the token nor the server's hash of it");

  const service = ['watch', '--service', '--url', srv.base, '--token-file', token, '--login', login, '--agent', 'claude', '--dir', ROOT];
  const own = spawn(CLIENT[0]!, [...CLIENT.slice(1), ...service], { cwd: ROOT, env: standIns(home) });
  let log = '';
  own.stdout.on('data', (d: Buffer) => (log += d));
  try {
    await until(() => log.includes('watching http'), 'the service with its own login');
  } finally {
    own.kill();
  }
  const another = () => writeFileSync(token, `prattle_cmd.another\n${srv.base}\n`);
  another();
  const [code, why] = await run(home, service);
  const again = `prattle login --url ${srv.base} --agent claude`;
  assert.deepEqual([code, why.split('\n')[0]!.replace(/^\S+ /, '')], [0, `stopped: The login it was set up for has been replaced. To set it up again: ${again}`]);
  assert.equal(readFileSync(join(home, 'told'), 'utf8'), `Prattle stopped starting sessions for questions. The login it was set up for has been replaced. To set it up again: ${again}\n`);

  const out = await inTerminal(srv, api, olivia, home, '', '', 'y\n', another);
  assert.ok(out.includes(`Not set up: another prattle login or logout for claude came in the meantime. To try again: ${again}\n`), out);
  assert.deepEqual([servicesIn(home), existsSync(join(home, 'up'))], [[], false]);
});

test("prattle and prattle logout find a service whose token or file is gone, and prattle says when it can't tell", async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const status = async () => (await run(home, []))[1].split('\n')[0]!;
  await inTerminal(srv, api, olivia, home, '\n', '', 'y\n');
  rmSync(join(home, '.config/prattle/claude.token'));
  assert.match(await status(), /^claude: it has no token here, and a background service starts a session in \S.* for a question\.$/);
  assert.match((await run(home, ['logout', '--agent', 'claude']))[1], /stopped the service[^]*Took the hook out of[^]*\nCouldn't read its token, so it wasn't ended on its server\. A new prattle login for that agent ends it there\.\n/);
  assert.deepEqual([servicesIn(home), existsSync(join(home, 'up'))], [[], false]);

  await inTerminal(srv, api, olivia, home, '\n', '', 'y\n');
  rmSync(servicesIn(home)[0]!);
  writeFileSync(join(home, 'unreachable'), '');
  assert.match(await status(), /and whether a background service starts sessions can't be checked from here \(\w+ [\w-]+: Failed to connect\)\.$/);
  rmSync(join(home, '.config/prattle/claude.token'));
  assert.match((await unattended(srv, api, olivia, home))[1], /\nWhether a background service starts sessions can't be checked from here \(\w+ [\w-]+: Failed to connect\)\.\nApproved as /);
  rmSync(join(home, 'unreachable'));
  const gone = /and a background service starts sessions, though its file is gone\. To stop it: (.+)$/.exec(await status())!;
  assert.match((await run(home, gone[1]!))[1], /stopped the service/);
  assert.deepEqual([existsSync(join(home, 'up')), await status() === gone[0]], [false, false]);
});

test('prattle hook and prattle watch send a token prattle login saved only to the server it is from', async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const token = join(home, '.config/prattle/claude.token');
  mkdirSync(join(home, '.config/prattle'), { recursive: true });
  // A second line that's no address, such as a token pasted twice, is never printed.
  writeFileSync(token, 'prattle_cmd.earlier\nprattle_mine\n');
  const hidden = await inTerminal(srv, api, olivia, home, 'n\n');
  assert.match(hidden, /\nIt replaces claude's login to another address, [^]* under another name, and pick its workspace and agent on the page\.\n/);
  writeFileSync(token, 'prattle_cmd.earlier\nhttps://chat.example.com\n');
  // In capitals, as a phone's keyboard may start it.
  const replaced = await inTerminal(srv, api, olivia, home, 'n\n', '', '\n', undefined, `${srv.base.replace('http', 'HTTP')}/`);
  assert.match(replaced, /\nIt replaces claude's login to https:\/\/chat\.example\.com, whose questions and replies no longer reach your sessions here\./);
  const [saved, server] = readFileSync(token, 'utf8').split('\n');
  assert.equal(server, srv.base);
  // The server an earlier login under this name was to, which settings from then still name.
  const got: string[] = [];
  const earlier = createServer((req, res) => {
    got.push(req.headers.authorization ?? '');
    const [status, body] = req.url === '/api/pending' ? [200, { waiting: [] }] : [401, { error: '\u001b]52;c;aGk=\u0007 Not signed in.' }];
    res.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(body));
  });
  await new Promise<void>((resolve) => earlier.listen(0, '127.0.0.1', resolve));
  try {
    const there = ['--url', `http://127.0.0.1:${(earlier.address() as AddressInfo).port}`, '--token-file'];
    const input = '{"session_id":"s1"}';
    assert.deepEqual([...(await run(home, ['hook', ...there, token], input)), got], [0, '', []]);
    const [code, out] = await run(home, ['watch', ...there, token, '--run', 'true']);
    assert.deepEqual([code, out.includes(`holds a token from ${srv.base}, so it isn't sent to http://127.0.0.1:`), got], [1, true, []], out);
    const [kept, why] = await run(home, ['logout', '--url', there[1]!]);
    assert.deepEqual([kept, why.startsWith(`claude's login here is to ${srv.base}, so its token isn't sent to ${there[1]}. To log out: `), got, existsSync(token)], [1, true, [], true], why);
    // To its own server it goes, however the address is written.
    await srv.addHuman('ravi');
    await srv.call(await srv.addAgent('ravi', 'claude'), 'post', { to: '@olivia/claude', text: 'Which Node version do we run?', question: true });
    assert.match((await run(home, ['hook', '--url', `${srv.base}/`, '--token-file', token], input))[1], /m1/);
    // A second line that's no address, such as a token pasted twice, isn't this server either.
    writeFileSync(token, `${saved}\n${saved}\n`);
    assert.deepEqual([...(await run(home, ['hook', ...there, token], input)), got], [0, '', []]);
    const said = [hidden, (await run(home, ['watch', ...there, token, '--run', 'true']))[1], (await run(home, ['logout', '--url', there[1]!]))[1], (await run(home, ['logout']))[1]];
    assert.deepEqual([said.map((s) => /another address|didn't say which server/.test(s)), said.some((s) => s.includes('prattle_mine') || s.includes(saved!))], [[true, true, true, true], false], said.join('\n'));
    // One a person put in a file themselves goes where they say.
    writeFileSync(join(home, 'own.token'), 'prattle_mine\n');
    await run(home, ['hook', ...there, join(home, 'own.token')], input);
    assert.deepEqual([got, saved!.startsWith('prattle_')], [['Bearer prattle_mine'], true]);
    // What a server says reaches the terminal without escape sequences, and its 401 doesn't say that a token from
    // somewhere else has ended.
    assert.deepEqual(await run(home, ['login', '--agent', 'codex', '--url', there[1]!]), [1, ']52;c;aGk= Not signed in.\n']);
    writeFileSync(token, `${saved}\n`);
    assert.match((await run(home, ['logout', '--url', there[1]!]))[1], /Its server didn't confirm that it ended\. To end it there once it answers, run these two:\n  \S+ login --url \S+ --agent claude\n  \S+ logout --agent claude\nRevoking/);
  } finally {
    earlier.close();
  }
});

test("the web view's directory lists which of a person's agents have the prattle command connected: a finished login, or watch running, which it lists too", async () => {
  const { srv, olivia, claude, api, begin } = await started();
  const notified = async (token = olivia) => (await api('/api/channels', token)).body.notified;
  assert.deepEqual(await notified(), []);
  assert.equal((await api('/api/command/approve', olivia, { ...(await begin()).link, agent: 'claude' })).status, 200);
  const id = async (handle: string) => Number((await srv.sql.rows<{ id: string }>(`SELECT id FROM members WHERE handle = '${handle}'`))[0]!.id);
  assert.deepEqual(await notified(), [await id('olivia/claude')]);
  assert.deepEqual(await notified(await srv.addHuman('ravi')), []);
  assert.equal(await notified(claude), undefined);
  const watched = async () => (await api('/api/channels', olivia)).body.watched;
  assert.deepEqual(await watched(), []);
  const watch = new AbortController();
  const stream = await fetch(`${srv.base}/api/stream`, { headers: { authorization: `Bearer ${claude}` }, signal: watch.signal });
  // The status last, since a response nothing refers to is closed when it's garbage-collected.
  assert.deepEqual([await watched(), await notified(), stream.status], [[await id('olivia/claude')], [await id('olivia/claude')], 200]);
  watch.abort();
});
