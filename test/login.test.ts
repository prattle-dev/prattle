// prattle login: the prattle command's own token for an agent, which its person approves in the browser. The command
// links to the approval page with its secret's hash and shows a code from it; once the person approves that code for
// one of their agents, the command trades its secret for a token and saves it where hook and watch read it. The token
// works for the hook's check, watch's stream and run tokens, not for tools or the web view, and doesn't replace the
// agent's own token. It ends when the agent is revoked or another login replaces it, and its run tokens with it.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync, statSync, readFileSync } from 'node:fs';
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
  const file = join(home, '.config/prattle/claude.token');
  assert.deepEqual([statSync(file).mode & 0o777, statSync(join(home, '.config/prattle')).mode & 0o777], [0o600, 0o700]);
  const token = readFileSync(file, 'utf8').trim();
  assert.match(token, /^prattle_cmd\.[\w-]{43}$/);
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
