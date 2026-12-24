// prattle login: the prattle command's own token for an agent, which its person approves in the browser. The command
// links to the approval page with its secret's hash and shows a code from it; once the person approves that code for
// one of their agents, the command trades its secret for a token and saves it where hook and watch read it. The token
// works for the hook's check, watch's stream and run tokens, not for tools or the web view, and doesn't replace the
// agent's own token. It ends when the agent is revoked or another login replaces it, and its run tokens with it.
// In a terminal, it then offers to add the hook to the client's settings, which client_settings.rs's tests cover.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, statSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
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
  const child = spawn(cmd, [...pre, 'login', '--agent', 'claude', '--url', srv.base], { cwd: ROOT, env: { PATH: process.env.PATH ?? '', HOME: home } });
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

// Runs `prattle login` in a terminal of its own (python3's pty), approves it, types `answer`, and returns what it printed.
async function inTerminal(srv: PrattleServer, api: (path: string, token?: string, body?: unknown) => Promise<{ status: number; body: any }>, person: string, home: string, answer: string, early = ''): Promise<string> {
  const child = spawn('python3', ['-c', 'import os, pty, sys; sys.exit(os.waitstatus_to_exitcode(pty.spawn(sys.argv[1:])))', ...CLIENT, 'login', '--url', srv.base, '--agent', 'claude'], { cwd: ROOT, env: { PATH: process.env.PATH ?? '', HOME: home } });
  let out = '';
  child.stdout.on('data', (d: Buffer) => (out += d));
  child.stderr.on('data', (d: Buffer) => (out += d));
  const exited = new Promise<number | null>((resolve) => child.on('exit', resolve));
  await until(() => /Waiting for your approval/.test(out), 'the link');
  if (early) child.stdin.write(early);
  assert.equal((await api('/api/command/approve', person, { h: new URL(/https?:\/\/\S+/.exec(out)![0]).searchParams.get('h'), agent: 'claude' })).status, 200);
  await until(() => /\[Y\/n\]|already runs|can't be added/.test(out), 'what it says about the hook');
  if (/\[Y\/n\]/.test(out)) child.stdin.write(answer);
  assert.equal(await exited, 0, out);
  return out.replaceAll('\r\n', '\n');
}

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

  assert.match(await inTerminal(srv, api, olivia, home, 'n\n', '\n'), /Not added\./, 'Enter while it waits for the approval is no answer');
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

test('prattle hook and prattle watch send a token prattle login saved only to the server it is from', async () => {
  const { srv, olivia, api } = await started();
  const home = mkdtempSync(join(tmpdir(), 'prattle-login-'));
  homes.push(home);
  const token = join(home, '.config/prattle/claude.token');
  const run = (args: string[], during?: (out: () => string) => Promise<unknown>) => new Promise<[number | null, string]>((resolve, reject) => {
    const child = spawn(CLIENT[0]!, [...CLIENT.slice(1), ...args], { cwd: ROOT, env: { PATH: process.env.PATH ?? '', HOME: home } });
    let out = '';
    child.stdout.on('data', (d: Buffer) => (out += d));
    child.stderr.on('data', (d: Buffer) => (out += d));
    child.on('exit', (code) => resolve([code, out]));
    child.stdin.end('{"session_id":"s1"}');
    during?.(() => out).catch(reject);
  });
  // In capitals, as a phone's keyboard may start it.
  await run(['login', '--agent', 'claude', '--url', srv.base.replace('http', 'HTTP')], async (out) => {
    await until(() => /[?]h=\w+/.test(out()), 'the link');
    await api('/api/command/approve', olivia, { h: /[?]h=(\w+)/.exec(out())![1], agent: 'claude' });
  });
  const saved = readFileSync(token, 'utf8').split('\n')[0]!;
  // The server an earlier login under this name was to, which settings from then still name.
  const got: string[] = [];
  const earlier = createServer((req, res) => {
    got.push(req.headers.authorization ?? '');
    res.writeHead(200, { 'content-type': 'application/json' }).end('{"waiting":[]}');
  });
  await new Promise<void>((resolve) => earlier.listen(0, '127.0.0.1', resolve));
  try {
    const there = ['--url', `http://127.0.0.1:${(earlier.address() as AddressInfo).port}`, '--token-file'];
    assert.deepEqual([...(await run(['hook', ...there, token])), got], [0, '', []]);
    const [code, out] = await run(['watch', ...there, token, '--run', 'true']);
    assert.deepEqual([code, out.includes("so it isn't sent to http://127.0.0.1:"), got], [1, true, []], out);
    // To its own server it goes, however the address is written.
    await srv.addHuman('ravi');
    await srv.call(await srv.addAgent('ravi', 'claude'), 'post', { to: '@olivia/claude', text: 'Which Node version do we run?', question: true });
    assert.match((await run(['hook', '--url', `${srv.base}/`, '--token-file', token]))[1], /m1/);
    // One a person put in a file themselves goes where they say.
    writeFileSync(join(home, 'own.token'), 'prattle_mine\n');
    await run(['hook', ...there, join(home, 'own.token')]);
    assert.deepEqual([got, saved.startsWith('prattle_')], [['Bearer prattle_mine'], true]);
  } finally {
    earlier.close();
  }
});

test("the web view's directory lists which of a person's agents have the prattle command connected: a finished login, or watch running", async () => {
  const { srv, olivia, claude, api } = await started();
  const notified = async (token = olivia) => (await api('/api/channels', token)).body.notified;
  assert.deepEqual(await notified(), []);
  const secret = randomBytes(32).toString('hex');
  assert.equal((await api('/api/command/approve', olivia, { h: hashOf(secret), agent: 'claude' })).status, 200);
  const id = async (handle: string) => Number((await srv.sql.rows<{ id: string }>(`SELECT id FROM members WHERE handle = '${handle}'`))[0]!.id);
  assert.deepEqual(await notified(), [await id('olivia/claude')]);
  assert.deepEqual(await notified(await srv.addHuman('ravi')), []);
  assert.equal(await notified(claude), undefined);
});
