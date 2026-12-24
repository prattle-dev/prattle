// prattle login: the prattle command's own token for an agent, which its person approves in the browser. The command
// links to the approval page with its secret's hash and shows a code from it; once the person approves that code for
// one of their agents, the command trades its secret for a token and saves it where hook and watch read it. The token
// works for the hook's check, watch's stream and run tokens, not for tools or the web view, and doesn't replace the
// agent's own token. It ends when the agent is revoked or another login replaces it, and its run tokens with it.
// In a terminal, it then offers to add the hook to the client's settings, which client_settings.rs's tests cover, and to
// keep watch running, which here a stand-in for launchctl and systemctl records. prattle logout undoes all of it.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, statSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve as absolute } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CLIENT, PrattleServer, until } from './harness.ts';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
const servers: { destroy(): Promise<void> }[] = [];
const homes: string[] = [];
after(async () => {
  for (const s of servers) await s.destroy();
  for (const h of homes) rmSync(h, { recursive: true, force: true });
});

const ONLY = "This is the prattle command's token, for prattle hook and prattle watch. Use your agent's own Prattle connection for tools.";
const hashOf = (secret: string) => createHash('sha256').update(secret).digest('hex').slice(0, 32);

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
  return { srv, olivia, claude, api };
}

test('prattle login shows a link and a code; the person approves one of their agents; the command saves a token only the person can read', async () => {
  const { srv, olivia, claude, api } = await started();
  assert.deepEqual((await api('/api/command/login')).body, { url: `${srv.base}/login` });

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
  const [hash, code] = [link.searchParams.get('h')!, /shows (\w{4}-\w{4})/.exec(out)![1]];
  assert.deepEqual([link.origin + link.pathname, link.searchParams.get('agent'), code], [`${srv.base}/login`, 'claude', hash.slice(0, 4).toUpperCase() + '-' + hash.slice(4, 8).toUpperCase()]);
  assert.deepEqual((await api(`/api/command/request?h=${hash}`, olivia)).body, { code, agents: ['claude', 'codex'] });

  assert.equal((await api('/api/command/approve', claude, { h: hash, agent: 'claude' })).body.error, 'Only people can approve the prattle command. Sign in as yourself.');
  assert.equal((await api('/api/command/approve', olivia, { h: hash.slice(1), agent: 'claude' })).status, 400);
  assert.equal((await api('/api/command/approve', olivia, { h: hash, agent: 'gemini' })).body.error, 'You have no agent named gemini.');
  assert.equal((await api('/api/command/approve', olivia, { h: hash, agent: 'claude' })).body.agent.handle, 'olivia/claude');
  assert.equal((await api('/api/command/approve', olivia, { h: hash, agent: 'codex' })).status, 409, 'one link, one agent');

  assert.equal(await exited, 0, out);
  assert.match(out, /Connected as olivia\/claude\. Its token is in ~\/\.config\/prattle\/claude\.token/);
  // With no terminal to ask in, as when an agent runs it, it changes no settings and prints what to add.
  assert.match(out, /Not added\. To do it yourself, add this to ~\/\.claude\/settings\.json:/);
  assert.equal(existsSync(join(home, '.claude')), false);
  const file = join(home, '.config/prattle/claude.token');
  assert.deepEqual([statSync(file).mode & 0o777, statSync(join(home, '.config/prattle')).mode & 0o777], [0o600, 0o700]);
  const [token = '', ...server] = readFileSync(file, 'utf8').split('\n');
  assert.match(token, /^prattle_cmd\.[\w-]{43}$/);
  assert.deepEqual(server, [srv.base, '']);
  assert.equal((await api('/api/pending', token)).status, 200);
  const audit = await srv.sql.rows<{ actor: string; target: string; detail: string }>("SELECT actor, target, detail FROM audit WHERE action = 'agent.connected' AND detail = 'with prattle login'");
  assert.deepEqual(audit.map((r) => [r.target, r.detail]), [['olivia/claude', 'with prattle login']]);
});

test("the command's token reaches only the hook, watch's stream and run tokens; it outlives the agent's own token, and a new login or revoking the agent ends it", async () => {
  const { srv, olivia, claude, api } = await started();
  const login = async (agent: string) => {
    const secret = randomBytes(32).toString('hex');
    assert.equal((await api('/api/command/token', undefined, { secret })).status, 202, 'nothing before the approval');
    assert.equal((await api('/api/command/approve', olivia, { h: hashOf(secret), agent })).status, 200);
    const { status, body } = await api('/api/command/token', undefined, { secret });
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
  assert.equal((await api('/api/login', undefined, { token })).status, 401, 'no web sign-in with it');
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

// The environment for a command that may meet the service manager: a stand-in for launchctl and systemctl that keeps one
// service's name in ~/up and copies the token file when it stops it, one for Claude Code, and one that keeps desktop
// notifications in ~/told, come first on PATH. With ~/stuck it can't stop the service, and with ~/unreachable it answers
// nothing. KEY stands for a secret the shell sets.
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
    for (const [name, script] of [['launchctl', manager], ['systemctl', manager], ['osascript', told], ['notify-send', told], ['claude', ':']] as const) {
      writeFileSync(join(bin, name), `#!/bin/sh\n${script}\n`);
      chmodSync(join(bin, name), 0o755);
    }
  }
  return { PATH: `${bin}:${process.env.PATH ?? ''}`, HOME: home, KEY: 'sk-not-for-the-service' };
}

// Runs a command line as a person would paste it, or this command with `args`: its exit code and what it printed.
const run = (home: string, line: string | string[], input = '') => new Promise<[number, string]>((resolve) => {
  const [cmd, args] = typeof line === 'string' ? ['sh', ['-c', line]] : [CLIENT[0]!, [...CLIENT.slice(1), ...line]];
  execFile(cmd, args, { cwd: ROOT, env: standIns(home), timeout: 20_000 }, (e, out, err) => resolve([e ? Number(e.code) : 0, out + err])).stdin!.end(input);
});

// Runs `prattle login` in a terminal of its own (python3's pty), approves it, types `answer` about the hook and `start`
// about starting sessions, after `meanwhile`, and returns what it printed.
async function inTerminal(srv: PrattleServer, api: (path: string, token?: string, body?: unknown) => Promise<{ status: number; body: any }>, person: string, home: string, answer: string, early = '', start = '\n', meanwhile?: () => void): Promise<string> {
  const child = spawn('python3', ['-c', 'import os, pty, sys; sys.exit(os.waitstatus_to_exitcode(pty.spawn(sys.argv[1:])))', ...CLIENT, 'login', '--url', srv.base, '--agent', 'claude'], { cwd: ROOT, env: standIns(home) });
  let out = '';
  child.stdout.on('data', (d: Buffer) => (out += d));
  child.stderr.on('data', (d: Buffer) => (out += d));
  const exited = new Promise<number | null>((resolve) => child.on('exit', resolve));
  await until(() => /Waiting for your approval/.test(out), 'the link');
  if (early) child.stdin.write(early);
  assert.equal((await api('/api/command/approve', person, { h: new URL(/https?:\/\/\S+/.exec(out)![0]).searchParams.get('h'), agent: 'claude' })).status, 200);
  await until(() => /\[Y\/n\]|already runs|can't be added/.test(out), 'what it says about the hook');
  if (/\[Y\/n\]/.test(out)) child.stdin.write(answer);
  await until(() => /\[y\/N\]/.test(out), 'the question about starting sessions');
  meanwhile?.();
  child.stdin.write(start);
  assert.equal(await exited, meanwhile ? 1 : 0, out);
  return out.replaceAll('\r\n', '\n');
}

// Runs `prattle login` with no terminal, as an agent does, and approves it for claude. Its exit code and what it printed.
async function unattended(srv: PrattleServer, api: (path: string, token?: string, body?: unknown) => Promise<{ status: number }>, person: string, home: string, agent = 'claude', url = srv.base): Promise<[number | null, string]> {
  const child = spawn(CLIENT[0]!, [...CLIENT.slice(1), 'login', '--url', url, '--agent', agent], { cwd: ROOT, env: standIns(home) });
  let out = '';
  child.stdout.on('data', (d: Buffer) => (out += d));
  child.stderr.on('data', (d: Buffer) => (out += d));
  const exited = new Promise<number | null>((resolve) => child.on('exit', resolve));
  await until(() => /Waiting for your approval/.test(out), 'the link');
  assert.equal((await api('/api/command/approve', person, { h: new URL(/https?:\/\/\S+/.exec(out)![0]).searchParams.get('h'), agent: 'claude' })).status, 200);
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

  assert.match(await inTerminal(srv, api, olivia, home, 'n\n', '\n'), /Not added\.[^]*\nIf you add the hook later, an answer to a question one of your sessions asked resumes that session, in its own folder\.\n/, 'Enter while it waits for the approval is no answer');
  assert.deepEqual([readFileSync(real, 'utf8'), readdirSync(join(home, '.claude'))], [before, ['settings.json']]);

  const out = await inTerminal(srv, api, olivia, home, '\n');
  assert.match(out, /Add Prattle's hook to ~\/\.claude\/settings\.json\? Your Claude Code sessions.*\[Y\/n\]/);
  assert.match(out, /Added to ~\/\.claude\/settings\.json, at SessionStart, PostToolUse, and SessionEnd:\n  \S*prattle hook --url /);
  assert.match(out, /But Claude Code ignores that whole file, because it has a comment or a trailing comma \(line 2\)\./);
  const after = readFileSync(real, 'utf8');
  const copy = /a copy from before is at ~\/(\S+)\.\n/.exec(out)![1]!;
  assert.equal(readFileSync(join(home, copy), 'utf8'), before);
  assert.match(after, /^\{\n  \/\/ Mine\n  "model": "opus",\n  "hooks": \{\n    "SessionStart": \[/);
  const hooks = JSON.parse(after.replace('// Mine', '')).hooks;
  assert.deepEqual([hooks.SessionStart[0].hooks[0].command, hooks.SessionStart.length, Object.keys(hooks)], ['date', 2, ['SessionStart', 'PostToolUse', 'SessionEnd']]);

  assert.match(await inTerminal(srv, api, olivia, home, ''), /Claude Code already runs Prattle's hook with it \(~\/\.claude\/settings\.json\)\.\nBut Claude Code ignores that whole file/);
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

test("in a terminal, prattle login keeps watch running only after a yes, without the token or the shell's keys in its file; a new login stops it before it saves its token, and asks again; prattle logout undoes all of it", async () => {
  const { srv, olivia, claude, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const services = () => servicesIn(home);
  const saved = () => readFileSync(join(home, '.config/prattle/claude.token'), 'utf8');

  const no = await inTerminal(srv, api, olivia, home, '\n');
  assert.match(no, /Nobody watches it, [^]*\n\nEven with nothing allowed in your settings, that session can:\n  - read every file in its folder\n  - post on Prattle as olivia\/claude\n  - run the folder's own hooks and MCP servers, even if you never trusted it\nIt can also do whatever you've allowed\. Check permissions in ~\/\.claude\/settings\.json, and in \.claude\/settings\.json and \.claude\/settings\.local\.json in the folder or its Git repository\.\n\n[^]*Setting this up adds a background service that runs whenever you're logged in to this computer\. To remove it: [^]*\[y\/N\][^]*Not set up\./, 'what a yes means comes first, and Enter is a no');
  assert.match(no, /olivia\/claude a question, Claude Code can start a new session to answer it, even while you have one open\./);
  assert.match(no, /With the hook, an answer to a question one of your sessions asked resumes that session, in its own folder\.\n/);
  assert.deepEqual([services(), existsSync(join(home, 'up'))], [[], false]);

  const yes = await inTerminal(srv, api, olivia, home, '', '', 'y\n');
  assert.match(yes, /Set up\. A question now starts a session in \S+\. The service that does it runs now and each time you log in to this computer\./);
  assert.equal(yes.includes('loginctl enable-linger'), process.platform === 'linux');
  const [file] = services();
  const text = readFileSync(file!, 'utf8');
  const token = saved().split('\n')[0]!;
  assert.deepEqual([text.includes('--service'), text.includes(token), text.includes('sk-not-for-the-service')], [true, false, false]);
  assert.match((await run(home, /\nTo see what's on: (.+)\n/.exec(yes)![1]!))[1], /^claude: the hook is in Claude Code's settings, and a background service starts a session in \S.* for a question\.\n/);

  const first = saved();
  const again = await inTerminal(srv, api, olivia, home, '');
  assert.match(again, /\nA question no longer starts a session in \S.*: your yes was for the login this one replaces\.\nConnected as olivia\/claude\.[^]*\[y\/N\][^]*Not set up\./);
  assert.deepEqual([services(), existsSync(join(home, 'up'))], [[], false], 'a yes to one login is not a yes to the next');
  assert.equal(readFileSync(join(home, 'token-at-stop'), 'utf8'), first, 'it stopped before the token file changed');
  assert.notEqual(saved(), first);
  assert.equal((await api('/api/stream', first.split('\n')[0])).body.error, 'Another prattle login for this agent replaced this one, maybe on another computer, or prattle logout ended it.');

  assert.match(await inTerminal(srv, api, olivia, home, '', '', 'y\n'), /Set up\./);
  const last = saved().split('\n')[0]!;
  const runToken = (await api('/api/run-token', last, {})).body.token;
  assert.deepEqual([(await api('/api/command/logout', claude, {})).status, (await api('/api/command/logout', runToken, {})).status], [403, 403], "only the command's own token ends itself");
  assert.match((await run(home, /To remove it: (.+)\n/.exec(yes)![1]!))[1], /stopped the service[^]*Took the hook out of ~\/\.claude\/settings\.json, at SessionStart, PostToolUse, and SessionEnd\.[^]*which no longer works\./);
  assert.deepEqual([services(), existsSync(join(home, 'up')), readdirSync(join(home, '.config/prattle'))], [[], false, []]);
  assert.doesNotMatch(readFileSync(join(home, '.claude/settings.json'), 'utf8'), /prattle/);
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

  const [code, out] = await unattended(srv, api, olivia, home);
  assert.match(out, /\nA question no longer starts a session in \S.*: your yes was for the login this one replaces\.\nConnected as /);
  assert.deepEqual([code, servicesIn(home), existsSync(join(home, 'up')), out.includes('[y/N]'), out.includes('It replaces')], [0, [], false, false, false]);

  // One name keeps one login, so a login to another workspace of a service that runs many says what it ends.
  writeFileSync(file!.replace(/claude(?=\.\w+$)/, 'work'), text);
  writeFileSync(join(home, 'up'), 'work\n');
  writeFileSync(join(home, '.config/prattle/work.token'), `prattle_7_cmd.earlier\n${srv.base}\n`);
  const [, unknown] = await unattended(srv, api, olivia, home, 'work');
  assert.match(unknown, /\nA question no longer starts a session in [^]*Connected as [^]*\nIt replaces work's login to another workspace, whose questions [^]* under another name, and pick its workspace and agent on the page: \S+ login --url \S+ --agent work-2\nTo set up the hook, .* with --client claude, copilot, or codex\.\n/);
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
  const [refused, why] = await unattended(srv, api, olivia, home);
  assert.match(why, /Couldn't stop the service that starts sessions: \w+ [\w-]+: Failed to connect\. Its file is still at \S+\. Nothing else on this computer was changed, and the new token wasn't saved\. If you approved the same agent as before, its old one has stopped working too, .* not through sudo or su, so prattle can stop the service: \S+ login --url \S+ --agent claude\n/);
  assert.deepEqual([refused, /no longer starts|Connected as/.test(why)], [1, false]);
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
  assert.match((await unattended(srv, api, olivia, home))[1], /\nWhether a background service starts sessions can't be checked from here \(\w+ [\w-]+: Failed to connect\)\.\nConnected as /);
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
  const [, hidden] = await unattended(srv, api, olivia, home);
  assert.match(hidden, /\nIt replaces claude's login to another address, [^]* under another name, and pick its workspace and agent on the page\.\n/);
  writeFileSync(token, 'prattle_cmd.earlier\nhttps://chat.example.com\n');
  // In capitals, as a phone's keyboard may start it.
  const [, replaced] = await unattended(srv, api, olivia, home, 'claude', `${srv.base.replace('http', 'HTTP')}/`);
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
  const { srv, olivia, claude, api } = await started();
  const notified = async (token = olivia) => (await api('/api/channels', token)).body.notified;
  assert.deepEqual(await notified(), []);
  const secret = randomBytes(32).toString('hex');
  assert.equal((await api('/api/command/approve', olivia, { h: hashOf(secret), agent: 'claude' })).status, 200);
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
