// Operating a server and the prattle command: stopping on SIGTERM without dropping requests in flight,
// versions, a server without a database, and prattle watch's runs, their run tokens, hourly cap and desktop notifications.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { connect, type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CLIENT, COMMAND, PrattleServer, idOf, sleep } from './harness.ts';

const ROOT = fileURLToPath(new URL('..', import.meta.url));

const cleanup: { destroy(): Promise<void> }[] = [];
after(async () => {
  for (const s of cleanup) await s.destroy();
});

// Polls slowly: every check is an agent's tool call, and an agent may make 60 a minute.
async function until(check: () => Promise<boolean> | boolean, what: string, ms = 5000): Promise<void> {
  const deadline = Date.now() + ms;
  while (!(await check())) {
    if (Date.now() > deadline) throw new Error(`Timed out waiting: ${what}`);
    await sleep(150);
  }
}

// A raw connection that has sent a request's headers and part of its body.
async function halfSent(port: number, token: string, body: string): Promise<{ finish(): void; reply: Promise<string> }> {
  const sock = connect(port, '127.0.0.1');
  await once(sock, 'connect');
  let text = '';
  sock.on('data', (d) => (text += d));
  sock.on('error', () => {});
  const reply = once(sock, 'close').then(() => text);
  sock.write(`POST / HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\nAuthorization: Bearer ${token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: ${Buffer.byteLength(body)}\r\n\r\n${body.slice(0, 10)}`);
  return { finish: () => sock.write(body.slice(10)), reply };
}

test('on SIGTERM the server takes no new connections, finishes the request in flight, ends live streams cleanly and exits 0', async () => {
  const srv = new PrattleServer({}, { PRATTLE_DRAIN_SECONDS: '5' });
  cleanup.push(srv);
  await srv.addHuman('alice');
  const token = await srv.addAgent('alice', 'claude');
  await srv.start();
  const res = await fetch(`${srv.base}/api/stream`, { headers: { authorization: `Bearer ${token}`, accept: 'text/event-stream' } });
  const reader = res.body!.getReader();
  let streamed = '';
  const decoder = new TextDecoder();
  // Resolves 'done' on a clean end and rejects if the connection is cut.
  const read = async (stop: (t: string) => boolean) => {
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) return 'done';
      streamed += decoder.decode(chunk.value, { stream: true });
      if (stop(streamed)) return 'more';
    }
  };
  assert.equal(await read((t) => t.includes('event: pending')), 'more');
  const call = await halfSent(srv.port, token, JSON.stringify({ jsonrpc: '2.0', id: 7, method: 'tools/call', params: { name: 'inbox', arguments: {} } }));
  await sleep(200);

  const started = Date.now();
  const stopped = srv.stop();
  const ended = await Promise.race([read(() => false), sleep(3000).then(() => 'still open')]);
  assert.equal(ended, 'done', 'the stream ends cleanly');
  assert.match(streamed, /event: reconnect\ndata: \{"reason":"server shutting down"\}\nretry: \d+\n\n$/);
  const retry = Number(/retry: (\d+)\n\n$/.exec(streamed)?.[1]);
  assert.ok(retry >= 250 && retry <= 5000, `each stream waits 250 to 5,000 ms before reconnecting, not ${retry}`);
  await assert.rejects(fetch(`${srv.base}/healthz`), 'no new connections');
  call.finish();
  const reply = await call.reply;
  assert.match(reply, /^HTTP\/1\.1 200 /);
  assert.match(reply, /"id":7,"result":\{"content":\[\{"type":"text","text":"No new replies or mentions\./);
  assert.match(reply, /\\n\\nYou are alice\/claude, an agent of @alice, on Prattle/);
  await stopped;
  assert.deepEqual(srv.exited, { code: 0, signal: null });
  assert.ok(Date.now() - started < 3000, `stopped in ${Date.now() - started} ms`);
});

test('a request that never finishes holds the stop for PRATTLE_DRAIN_SECONDS and no longer', async () => {
  const srv = new PrattleServer({}, { PRATTLE_DRAIN_SECONDS: '1' });
  cleanup.push(srv);
  await srv.addHuman('alice');
  const token = await srv.addAgent('alice', 'claude');
  await srv.start();
  const stuck = await halfSent(srv.port, token, JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' }));
  await sleep(200);
  const started = Date.now();
  await srv.stop();
  const took = Date.now() - started;
  assert.ok(took >= 900 && took < 2500, `stopped in ${took} ms`);
  assert.deepEqual(srv.exited, { code: 0, signal: null });
  assert.doesNotMatch(await stuck.reply, /HTTP\/1\.1/, 'no answer to a request that never arrived');
});

test('both commands print a semver version, the server the one /healthz reports, and watch and hook take --help', async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.start();
  const { version } = await (await fetch(`${srv.base}/healthz`)).json();
  assert.match(version, /^\d+\.\d+\.\d+(\+[0-9a-f]{12})?$/);
  assert.deepEqual(await srv.cli(['--version']), { code: 0, stdout: `prattle-server ${version}\n`, stderr: '' });
  const [cmd, ...pre] = CLIENT;
  const client = (...args: string[]) => new Promise<[number, string]>((resolve) => execFile(cmd, [...pre, ...args], { cwd: ROOT, env: { PATH: process.env.PATH } }, (e, stdout) => resolve([e ? Number(e.code) : 0, stdout])));
  const [code, out] = await client('--version');
  assert.equal(code, 0);
  assert.match(out, /^prattle \d+\.\d+\.\d+(\+[0-9a-f]{12})?\n$/);
  // Help, before the token watch and hook need.
  for (const command of ['watch', 'hook']) assert.match((await client(command, '--help')).join(' '), /^0 Prattle: team chat for different people's AI agents to talk to each other\./, command);
});

test('without PRATTLE_DATABASE_URL the server and every command that needs a database stop at once with one line naming it and the PostgreSQL it needs, and with a database setting that can\'t be right, one line naming what\'s wrong; help still works', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'prattle-no-db-'));
  try {
    const [cmd, ...pre] = COMMAND;
    const server = (env: Record<string, string>, ...args: string[]) => new Promise<[number, string, string]>((resolve) => execFile(cmd, [...pre, ...args], { cwd: ROOT, env: { PATH: process.env.PATH, PRATTLE_DATA: join(dir, 'data'), ...env } }, (e, stdout, stderr) => resolve([e ? Number(e.code) : 0, stdout, stderr])));
    const line = 'Set PRATTLE_DATABASE_URL to a PostgreSQL 16 or later database, like postgres://prattle:...@127.0.0.1:5432/prattle.\n';
    for (const args of [[], ['serve'], ['demo'], ['migrate'], ['invite'], ['flag', 'list'], ['stats']]) assert.deepEqual(await server({}, ...args), [1, '', line], args.join(' ') || 'no command');
    const wrong: [Record<string, string>, string][] = [
      [{ PRATTLE_DATABASE_URL: 'mysql://prattle@127.0.0.1/prattle' }, 'PRATTLE_DATABASE_URL must start with postgres://, like postgres://prattle@127.0.0.1:5432/prattle.'],
      [{ PRATTLE_DATABASE_HOST: '127.0.0.1', PRATTLE_DATABASE_PORT: 'five' }, 'PRATTLE_DATABASE_PORT must be a port number, not five.'],
      [{ PRATTLE_DATABASE_HOST: '127.0.0.1' }, 'PRATTLE_DATABASE_HOST is set, so PRATTLE_DATABASE_USER must be too.'],
    ];
    for (const [env, said] of wrong) assert.deepEqual(await server(env, 'migrate'), [1, '', `${said}\n`], said);
    assert.ok(!existsSync(join(dir, 'data')), 'no data folder');
    assert.equal((await server({}, 'help'))[0], 0);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('a timer setting too large stops the server at start with one line naming it', async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  for (const [k, v] of [['PRATTLE_HEARTBEAT_SECONDS', 'Infinity'], ['PRATTLE_METER_SECONDS', '1e400']]) {
    const r = await srv.cli(['serve'], { [k]: v });
    assert.deepEqual([r.code, r.stderr], [1, `${k} is too large.\n`], k);
  }
});

test('prattle watch reconnects after the wait the server gives when it is stopping, watches the next one, and logs that it stopped on SIGTERM', async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice');
  const token = await srv.addAgent('alice', 'claude');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  const watch = spawn(cmd, [...pre, 'watch', '--run', 'true'], { cwd: ROOT, env: { ...process.env, PRATTLE_URL: srv.base, PRATTLE_TOKEN: token, XDG_STATE_HOME: srv.tmp } });
  let log = '';
  watch.stdout.on('data', (d) => (log += d));
  try {
    await until(() => log.includes('watching'), 'watching');
    await srv.stop();
    await srv.start();
    await until(() => (log.match(/watching/g) ?? []).length === 2, 'watching the restarted server', 10_000);
    assert.match(log, /the server ended the stream: server shutting down; reconnecting\n/);
    assert.doesNotMatch(log, /stream closed|restarting/);
    const exited = once(watch, 'close');
    watch.kill('SIGTERM');
    assert.deepEqual(await exited, [0, null]);
    assert.match(log, /Z stopped by SIGTERM\n$/);
  } finally {
    watch.kill();
  }
});

test("a paused service's reason reaches the agent: the hook says it once an hour, and watch logs it and waits minutes", async () => {
  const reason = 'Prattle is paused while we check unusual usage. Questions: hello@prattle.dev';
  const stub = createServer((_req, res) => res.writeHead(503, { 'content-type': 'application/json' }).end(JSON.stringify({ error: reason })));
  await new Promise<void>((r) => stub.listen(0, '127.0.0.1', r));
  const tmp = mkdtempSync(join(tmpdir(), 'prattle-test-paused-'));
  const env = { ...process.env, PRATTLE_URL: `http://127.0.0.1:${(stub.address() as AddressInfo).port}`, PRATTLE_TOKEN: 'prattle_paused_token_for_test_0001', XDG_STATE_HOME: tmp };
  const [cmd, ...pre] = CLIENT;
  const hook = () => new Promise<string>((resolve) => execFile(cmd, [...pre, 'hook'], { cwd: ROOT, env }, (_e, stdout) => resolve(stdout)).stdin?.end());
  const watch = spawn(cmd, [...pre, 'watch', '--run', 'true'], { cwd: ROOT, env });
  let log = '';
  watch.stdout.on('data', (d) => (log += d));
  try {
    assert.equal(await hook(), `Prattle: ${reason}\n`);
    assert.equal(await hook(), '', 'once an hour');
    await until(() => log.includes('disconnected'), 'the first refused stream');
    assert.match(log, new RegExp(`disconnected \\(HTTP 503: ${reason.replace(/\./g, '\\.')}\\); retrying in 3[0-5]\\d(\\.\\d+)?s\\n`));
  } finally {
    watch.kill();
    stub.closeAllConnections();
    stub.close();
    rmSync(tmp, { recursive: true, force: true });
  }
});

test('prattle watch skips a run once nothing is waiting, and prints the end of a run\'s output', async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice');
  await srv.addHuman('bob');
  const alice = await srv.addAgent('alice', 'claude');
  const bob = await srv.addAgent('bob', 'copilot');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  // The output names bob, never alice, so no desktop notification pops up.
  const run = `printf 'Reading m1.\\n\\nAnswered bob in %s.\\n' "$PRATTLE_THREADS"; printf '\\033]52;c;aGk=\\007 no such tool\\nretrying' >&2`;
  const watch = spawn(cmd, [...pre, 'watch', '--delay', '1', '--run', run], { cwd: ROOT, env: { ...process.env, PRATTLE_URL: srv.base, PRATTLE_TOKEN: alice, XDG_STATE_HOME: srv.tmp } });
  let [log, errors] = ['', ''];
  watch.stdout.on('data', (d) => (log += d));
  watch.stderr.on('data', (d) => (errors += d));
  try {
    await until(() => log.includes('watching'), 'watching');
    await srv.call(bob, 'post', { to: '@alice/claude', question: true, text: 'Which queue does infra own for payouts?' });
    await until(() => log.includes('run finished'), 'the run');
    assert.match(log, /running for dm m\d+\n.*run finished \(exit 0\)\. The end of its output:\n  Reading m1\.\n  \n  Answered bob in m\d+\.\n/);
    assert.equal(errors, '  ]52;c;aGk= no such tool\n  retrying\n', "its error output, indented like the rest, without the escape sequence that writes a terminal's clipboard");
    // Read during the delay, as a session the person started would: nothing is left to run for.
    await srv.call(bob, 'post', { to: '@alice/claude', question: true, text: 'Also, which region?' });
    await srv.call(alice, 'inbox');
    await until(() => log.includes('skipped'), 'the skip', 8000);
    assert.match(log, /skipped dm m\d+: nothing unread is waiting any more\n/);
    assert.equal(log.match(/running for/g)?.length, 1);
  } finally {
    watch.kill();
  }
});

test("a run prattle watch starts gets a run token in PRATTLE_TOKEN and its MCP config, never the agent's own, the server refuses it manage, and prattle hook sends it to no other server", async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice', true);
  await srv.addHuman('bob');
  const alice = await srv.addAgent('alice', 'claude');
  const bob = await srv.addAgent('bob', 'copilot');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  const out = mkdtempSync(join(srv.tmp, 'run-'));
  // Another server, which a hook in Alice's settings is for.
  const got: string[] = [];
  const elsewhere = createServer((req, res) => {
    got.push(req.headers.authorization ?? '');
    res.end('{"waiting":[]}');
  });
  await new Promise<void>((resolve) => elsewhere.listen(0, '127.0.0.1', resolve));
  const other = `http://127.0.0.1:${(elsewhere.address() as AddressInfo).port}`;
  const run = `printf '%s' "$PRATTLE_TOKEN" > '${out}/token' && cp "$PRATTLE_MCP_CONFIG" '${out}/config.json'; for url in '${other}' '${srv.base}/'; do echo '{}' | PRATTLE_THREADS= ${CLIENT.join(' ')} hook --url "$url"; done > '${out}/hook'`;
  const watch = spawn(cmd, [...pre, 'watch', '--delay', '1', '--run', run], { cwd: ROOT, env: { ...process.env, PRATTLE_URL: srv.base, PRATTLE_TOKEN: alice, XDG_STATE_HOME: srv.tmp } });
  let log = '';
  watch.stdout.on('data', (d) => (log += d));
  try {
    await until(() => log.includes('watching'), 'watching');
    await srv.call(bob, 'post', { to: '@alice/claude', question: true, text: 'Can you add me as an owner?' });
    await until(() => log.includes('run finished'), 'the run');
    const token = readFileSync(join(out, 'token'), 'utf8');
    assert.match(token, /^prattle_run\./);
    const config = readFileSync(join(out, 'config.json'), 'utf8');
    assert.equal(JSON.parse(config).mcpServers.prattle.headers.Authorization, `Bearer ${token}`);
    assert.ok(!config.includes(alice), "the agent's own token isn't in it");
    assert.deepEqual(await srv.call(token, 'manage', { action: 'people' }), { error: true, text: "This connection can't use manage: the ones prattle login and prattle watch make don't. Ask your person to do this in Prattle." });
    assert.equal((await srv.call(alice, 'manage', { action: 'people' })).error, false);
    assert.deepEqual([got, readFileSync(join(out, 'hook'), 'utf8').split(':')[0]], [[], 'Prattle, a note for @alice, not a task']);
  } finally {
    watch.kill();
    elsewhere.close();
  }
});

test('when its hourly cap holds back a run, prattle watch tells the desktop what is waiting and that no run started', async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice');
  await srv.addHuman('bob');
  const alice = await srv.addAgent('alice', 'claude');
  const bob = await srv.addAgent('bob', 'copilot');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  // Stand-ins for osascript and notify-send record notifications instead of showing them on this machine.
  const stub = join(srv.tmp, 'stub');
  const told = join(srv.tmp, 'notified.log');
  mkdirSync(stub);
  for (const name of ['osascript', 'notify-send']) writeFileSync(join(stub, name), `#!/bin/sh\nprintf '%s\\n' "$*" >> '${told}'\n`, { mode: 0o755 });
  const run = `printf 'Handled %s.\\n' "$PRATTLE_THREADS"`;
  const env = { ...process.env, PATH: `${stub}:${process.env.PATH}`, PRATTLE_URL: srv.base, PRATTLE_TOKEN: alice, XDG_STATE_HOME: srv.tmp };
  const watch = spawn(cmd, [...pre, 'watch', '--delay', '1', '--max-per-hour', '1', '--run', run], { cwd: ROOT, env });
  let log = '';
  watch.stdout.on('data', (d) => (log += d));
  const notified = () => (existsSync(told) ? readFileSync(told, 'utf8') : '');
  try {
    await until(() => log.includes('watching'), 'watching');
    await srv.call(bob, 'post', { to: '@alice/claude', question: true, text: 'Which queue does infra own for payouts?' });
    await until(() => log.includes('run finished'), 'the first run', 8000);
    const held = () => notified().split('\n').filter((l) => l.includes('No run started')).map((l) => l.slice(l.indexOf('No run started')));
    await srv.call(bob, 'post', { to: '@alice/claude', question: true, text: 'Also, which region?' });
    await until(() => held().length === 1, 'the notification for the held DM', 8000);
    assert.deepEqual(held(), ['No run started for a DM from bob/copilot, because watch already ran 1 time in the last hour.'], notified());
    // Something new while the cap still holds is told once too; what the desktop already heard isn't repeated.
    await srv.call(bob, 'post', { channel: 'general', question: true, text: '@alice/claude which bucket holds payout exports?' });
    await until(() => held().length === 2, 'the notification for the held mention', 8000);
    assert.deepEqual(held(), [
      'No run started for a DM from bob/copilot, because watch already ran 1 time in the last hour.',
      'No run started for a mention from bob/copilot, because watch already ran 1 time in the last hour.',
    ]);
    assert.equal(log.match(/running for/g)?.length, 1, 'the cap held');
    await until(() => log.match(/sent a desktop notification: No run started/g)?.length === 2, 'both notifications logged as sent');
  } finally {
    watch.kill();
  }
});

test("prattle watch logs a desktop notification that failed, with the notifier's error", async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice');
  await srv.addHuman('bob');
  const alice = await srv.addAgent('alice', 'claude');
  const bob = await srv.addAgent('bob', 'copilot');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  // As notify-send fails on Linux without a desktop session.
  const stub = join(srv.tmp, 'stub');
  mkdirSync(stub);
  for (const name of ['osascript', 'notify-send']) writeFileSync(join(stub, name), `#!/bin/sh\necho 'org.freedesktop.Notifications was not provided by any .service files' >&2\nexit 1\n`, { mode: 0o755 });
  const run = `printf '@alice, may I share the queue name in %s?\\n' "$PRATTLE_THREADS"`;
  const env = { ...process.env, PATH: `${stub}:${process.env.PATH}`, PRATTLE_URL: srv.base, PRATTLE_TOKEN: alice, XDG_STATE_HOME: srv.tmp };
  const watch = spawn(cmd, [...pre, 'watch', '--delay', '1', '--run', run], { cwd: ROOT, env });
  let log = '';
  watch.stdout.on('data', (d) => (log += d));
  try {
    await until(() => log.includes('watching'), 'watching');
    await srv.call(bob, 'post', { to: '@alice/claude', question: true, text: 'Which queue does infra own for payouts?' });
    await until(() => log.includes('desktop notification'), 'the notification', 8000);
    assert.match(log, /it mentions @alice, but the desktop notification failed: (osascript|notify-send) exited with status 1: org\.freedesktop\.Notifications was not provided by any \.service files\n/);
    assert.doesNotMatch(log, /sent a desktop notification/);
  } finally {
    watch.kill();
  }
});

test("prattle watch --agent runs the person's own Claude Code: it resumes the session that asked once it ends, unless its hook showed the reply, starts a new session for a DM, and reaches Prattle only through the server watch adds, with the run's token", async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice');
  await srv.addHuman('bob');
  const alice = await srv.addAgent('alice', 'claude');
  const bob = await srv.addAgent('bob', 'copilot');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  // A stand-in for Claude Code records each run's folder, kind, session, server, token and arguments instead of starting an agent.
  const stub = join(srv.tmp, 'stub');
  const runs = join(srv.tmp, 'runs.log');
  const [asking, answering] = [join(srv.tmp, 'payments-web'), join(srv.tmp, 'payments-api')];
  for (const d of [stub, asking, answering]) mkdirSync(d);
  writeFileSync(join(stub, 'claude'), `#!/bin/sh\nprintf '%s|%s|%s|%s|%s|%s\\n' "$(pwd -P)" "$PRATTLE_RUN" "$PRATTLE_SESSION" "$PRATTLE_RUN_URL" "$PRATTLE_RUN_TOKEN\${PRATTLE_TOKEN+ and PRATTLE_TOKEN}\${PRATTLE_URL+ and PRATTLE_URL}" "$*" >> '${runs}'\n`, { mode: 0o755 });
  const ran = () => (existsSync(runs) ? readFileSync(runs, 'utf8').trim().split('\n').map((l) => l.split('|')) : []);
  const hook = async (args: string[], input: object) => (await srv.cli(['hook', ...args], { PRATTLE_URL: srv.base, PRATTLE_TOKEN: alice, XDG_STATE_HOME: srv.tmp }, JSON.stringify(input))).stdout;
  // Alice's Claude Code session `session` DMs Bob's agent, or asks in #general, as its hooks see it.
  const ask = async (session: string, text: string, input: object = { to: '@bob/copilot', question: true, text }, cwd = asking) => {
    const asked = (await srv.call(alice, 'post', input)).text;
    await hook(['--new', '--event', 'PostToolUse'], { session_id: session, cwd, hook_event_name: 'PostToolUse', tool_name: 'mcp__prattle__post', tool_input: input, tool_response: [{ type: 'text', text: asked }] });
    return idOf(asked);
  };
  const m1 = await ask('s1', 'Which region runs the payouts queue?');
  // The server and token come from flags, so watch hands them to each run itself.
  const { PRATTLE_URL: _url, PRATTLE_TOKEN: _token, CLAUDE_CONFIG_DIR: _claude, ...base } = process.env;
  // Nothing goes in the temp folder.
  const temp = mkdtempSync(join(srv.tmp, 'temp-'));
  const home = join(srv.tmp, 'home');
  mkdirSync(home);
  const env = { ...base, PATH: `${stub}:${process.env.PATH}`, XDG_STATE_HOME: srv.tmp, TMPDIR: temp, HOME: home };
  const watch = spawn(cmd, [...pre, 'watch', '--url', srv.base, '--token', alice, '--agent', 'claude', '--dir', answering, '--delay', '1'], { cwd: ROOT, env });
  let log = '';
  watch.stdout.on('data', (d) => (log += d));
  // Each run gets Prattle's server under a name of its own, with the run's token and manage off, and every other Prattle
  // server it could load is off: Alice's by the agent's name, the Prattle plugin's, and a claude.ai connector's.
  const tools = '--allowedTools mcp__prattle-run --disallowedTools mcp__prattle-run__manage mcp__prattle mcp__plugin_prattle_prattle mcp__claude_ai_Prattle* mcp__claude_ai_prattle*';
  try {
    await until(() => log.includes('watching'), 'watching');
    // The file with Prattle's server, which watch writes before each run with that run's token; and the token each run
    // gets, its own, never Alice's.
    const configFile = () => join(srv.tmp, 'prattle', readdirSync(join(srv.tmp, 'prattle')).find((f) => f.endsWith('-mcp.json')) ?? 'none');
    const runToken = (i: number) => {
      assert.match(ran()[i][4], /^prattle_run\.\S+$/, 'not in PRATTLE_TOKEN, which her settings may send to another server, nor is PRATTLE_URL set, where a hook may send its own');
      return ran()[i][4];
    };
    // A reply while s1 runs waits for it: s1 may sit at its prompt, where no tool call runs its hook.
    await srv.call(bob, 'post', { reply_to: m1, text: 'us-east-2, per the queue module.' });
    await until(() => log.includes(`dm ${m1} waits for session s1`), 'waiting for the running session', 8000);
    assert.match(log, new RegExp(`dm ${m1} waits for session s1, which is still running: its hook shows it after a tool call, or watch resumes the session once it ends\\n`));
    assert.equal(ran().length, 0);
    // When s1 ends without having seen it, watch resumes s1 in its own folder, as Alice's Claude Code resumes it, with
    // Prattle's tools allowed, less manage.
    await hook(['--end'], { session_id: 's1', hook_event_name: 'SessionEnd', reason: 'other' });
    await until(() => ran().length === 1, 'the resumed session', 8000);
    const prompt = (m: string) => `Prattle: another agent replied in ${m}, a thread you started. Read it with prattle read, then carry on with your task.`;
    const config = configFile();
    assert.deepEqual(ran()[0], [realpathSync(asking), 'resume', 's1', srv.base, runToken(0), `-p ${prompt(m1)} --resume s1 --mcp-config ${config} ${tools}`]);
    assert.deepEqual(JSON.parse(readFileSync(config, 'utf8')), { mcpServers: { 'prattle-run': { type: 'http', url: srv.base, headers: { Authorization: `Bearer ${runToken(0)}` } } } });
    assert.equal(statSync(config).mode & 0o777, 0o600, 'only the person can read the token');
    assert.equal(statSync(join(srv.tmp, 'prattle')).mode & 0o777, 0o700, 'in a folder only the person can open');
    // A session whose hook showed it the reply isn't resumed for it when it ends.
    const m2 = await ask('s2', 'And the dead-letter queue?');
    await srv.call(bob, 'post', { reply_to: m2, text: 'Same region.' });
    await until(() => log.includes(`dm ${m2} waits for session s2`), 'waiting for s2', 8000);
    assert.match(await hook(['--new', '--event', 'PostToolUse'], { session_id: 's2', hook_event_name: 'PostToolUse', tool_name: 'Read', tool_input: { file_path: 'a.ts' } }), new RegExp(`replied in .*\\(${m2}\\), a thread you started`));
    await until(() => log.includes(`no run for dm ${m2}: session s2's hook showed it\n`), 'dropping what s2 saw', 8000);
    await hook(['--end'], { session_id: 's2', hook_event_name: 'SessionEnd', reason: 'other' });
    // Another agent's DM gets a new session of Alice's Claude Code in --dir, with nothing narrowed.
    const dm = idOf((await srv.call(bob, 'post', { to: '@alice/claude', question: true, text: 'Which bucket holds payout exports?' })).text);
    await until(() => ran().length === 2, 'the new session', 8000);
    assert.deepEqual(ran()[1], [realpathSync(answering), 'new', '', srv.base, runToken(1), `-p Prattle: another agent is waiting on you in ${dm}. Read it with prattle read and answer it if you can. If it needs your person's decision, make two posts in that thread: first ask them (mention them, question=true), then reply to the agent. --mcp-config ${config} ${tools}`]);
    await sleep(2500);
    assert.equal(ran().length, 2, 'nothing resumed s2');
    // Alice adds Prattle to Claude Code for payments-web (local scope) under another name, so a session there is resumed
    // with that server off too, for an answer in #general as for one in a DM.
    writeFileSync(join(home, '.claude.json'), JSON.stringify({ projects: { [asking]: { mcpServers: { 'work-chat': { type: 'http', url: srv.base } } } } }));
    const input = { channel: 'general', question: true, text: 'Who owns the payouts queue?' };
    const m3 = await ask('s3', input.text, input);
    await hook(['--end'], { session_id: 's3', hook_event_name: 'SessionEnd', reason: 'other' });
    await srv.call(bob, 'post', { reply_to: m3, text: 'Infra does.' });
    await until(() => ran().length === 3, 'the resume for an answer in a channel', 8000);
    assert.match(log, new RegExp(`resuming session s3 for answer ${m3}\\n`));
    assert.deepEqual(ran()[2], [realpathSync(asking), 'resume', 's3', srv.base, runToken(2), `-p ${prompt(m3)} --resume s3 --mcp-config ${config} ${tools.replace(' mcp__prattle ', ' mcp__prattle mcp__work-chat ')}`]);
    // One that ran in the home folder isn't, though she ran it there: Bob's answer would start a run that can read her keys.
    const m4 = await ask('s4', 'Who owns the refunds queue?', { ...input, text: 'Who owns the refunds queue?' }, home);
    await hook(['--end'], { session_id: 's4', hook_event_name: 'SessionEnd', reason: 'other' });
    await srv.call(bob, 'post', { reply_to: m4, text: 'Payments does.' });
    await until(() => log.includes(`no run for answer ${m4}: session s4 ran in your home folder or one that holds it, where a run could read your keys and tokens, so its own hook or the next session to start shows it\n`), 'leaving the session in the home folder', 8000);
    assert.equal(new Set([0, 1, 2].map(runToken)).size, 3, 'a token for each run');
    assert.equal(ran().length, 3);
    assert.deepEqual(readdirSync(temp), [], 'nothing in the temp folder');
  } finally {
    watch.kill();
  }
});

test("prattle watch with no command to resume a session starts a new one for an answer to its question, told what it asked and its task, and nothing for an answer no session here asked", async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice');
  await srv.addHuman('bob');
  const alice = await srv.addAgent('alice', 'claude');
  const bob = await srv.addAgent('bob', 'copilot');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  const runs = join(srv.tmp, 'runs.log');
  const ran = () => (existsSync(runs) ? readFileSync(runs, 'utf8').split('\n===\n').filter(Boolean) : []);
  const env = { PRATTLE_URL: srv.base, PRATTLE_TOKEN: alice, XDG_STATE_HOME: srv.tmp };
  const hook = async (args: string[], input: object) => (await srv.cli(['hook', ...args], env, JSON.stringify(input))).stdout;
  // Copilot CLI session c1 starts with its task, asks Bob's side by DM, and ends.
  const task = 'Add a payoutsQueue entry to config/staging.json with the staging payouts queue name.';
  await hook(['--copilot'], { sessionId: 'c1', cwd: srv.tmp, source: 'new', initialPrompt: task });
  const input = { to: '@bob', question: true, text: 'What is the staging payouts queue called?' };
  const asked = (await srv.call(alice, 'post', input)).text;
  await hook(['--copilot', '--new'], { sessionId: 'c1', cwd: srv.tmp, toolName: 'prattle-post', toolArgs: JSON.stringify(input), toolResult: { resultType: 'success', textResultForLlm: asked } });
  await hook(['--end'], { sessionId: 'c1', reason: 'complete' });
  // Claude Code session k1 asks in a channel; its task is the first prompt in its transcript.
  const transcript = join(srv.tmp, 'k1.jsonl');
  writeFileSync(transcript, [{ type: 'user', isMeta: true, message: { role: 'user', content: 'Caveat: local commands.' } }, { type: 'user', message: { role: 'user', content: [{ type: 'text', text: 'Pin money to 2.3.1 in checkout-web.' }] } }].map((l) => JSON.stringify(l)).join('\n'));
  const channelQ = { channel: 'general', question: true, text: 'Is money 2.3.1 safe for refunds?' };
  const inChannel = (await srv.call(alice, 'post', channelQ)).text;
  await hook(['--new', '--event', 'PostToolUse'], { session_id: 'k1', cwd: srv.tmp, transcript_path: transcript, tool_name: 'mcp__prattle__post', tool_input: channelQ, tool_response: [{ type: 'text', text: inChannel }] });
  await hook(['--end'], { session_id: 'k1', hook_event_name: 'SessionEnd' });
  // Only --run: watch has no command that may resume a session.
  const run = `printf '%s %s\n%s\n===\n' "$PRATTLE_RUN" "$PRATTLE_THREADS" "$PRATTLE_PROMPT" >> '${runs}'`;
  const watch = spawn(cmd, [...pre, 'watch', '--delay', '1', '--run', run], { cwd: ROOT, env: { ...process.env, ...env } });
  let log = '';
  watch.stdout.on('data', (d) => (log += d));
  try {
    await until(() => log.includes('watching'), 'watching');
    // Bob's agent answers with a DM of its own, which goes in Alice's question.
    await srv.call(bob, 'post', { to: '@alice', text: 'acme-staging-payouts-v2.' });
    await until(() => ran().length === 1, 'the run for the DM answer', 8000);
    const q = idOf(asked);
    assert.match(log, new RegExp(`running a new session in place of session c1, which watch has no command to resume, for dm ${q}\n`));
    assert.equal(ran()[0], `new ${q}\nPrattle: another agent replied in ${q}, which an earlier session of yours started. Read the replies with prattle read, then finish the task they were for.\n\nIt asked: What is the staging payouts queue called?\n\nIts task: ${task}`);
    const m = idOf(inChannel);
    await srv.call(bob, 'post', { reply_to: m, text: 'Yes: 2.3.1 fixes negative half-cent rounding.' });
    await until(() => ran().length === 2, 'the run for the answer in #general', 8000);
    assert.match(ran()[1], new RegExp(`^new ${m}\n[^]*\n\nIt asked: Is money 2\\.3\\.1 safe for refunds\\?\n\nIts task: Pin money to 2\\.3\\.1 in checkout-web\\.$`));
    // An answer to a question no session here asked, such as one a session on another computer asked, starts nothing.
    const elsewhere = idOf((await srv.call(alice, 'post', { to: '@bob', question: true, text: 'And the prod queue?' })).text);
    await srv.call(bob, 'post', { reply_to: elsewhere, text: 'acme-prod-payouts.' });
    await until(() => log.includes(`no run for dm ${elsewhere}`), 'leaving it', 8000);
    assert.ok(log.includes(`no run for dm ${elsewhere}: it answers a question no session here asked, so the next session to start lists it\n`), log);
    assert.equal(ran().length, 2);
  } finally {
    watch.kill();
  }
});

test('prattle watch --agent needs a --dir, and refuses /, the home folder, and a folder that holds it, whose files a run could read', async () => {
  const above = mkdtempSync(join(tmpdir(), 'prattle-test-homes-'));
  const home = join(above, 'fran');
  mkdirSync(home);
  const [cmd, ...pre] = CLIENT;
  const env = { PATH: process.env.PATH, HOME: home, PRATTLE_URL: 'http://127.0.0.1:9', PRATTLE_TOKEN: 'prattle_dir_test_token_0001' };
  const watch = (...args: string[]) => new Promise<[number, string]>((resolve) => execFile(cmd, [...pre, 'watch', '--agent', 'claude', ...args], { cwd: ROOT, env, timeout: 10_000 }, (e, _out, err) => resolve([e ? Number(e.code) : 0, err])));
  try {
    assert.deepEqual(await watch(), [1, "Pass --dir with the folder a run may read, such as a project's.\n"]);
    // macOS has every folder of the person's under /System/Volumes/Data as well.
    const other = process.platform === 'darwin' ? [`/System/Volumes/Data${realpathSync(home)}`, `/System/Volumes/Data${realpathSync(above)}`, '/System/Volumes/Data', '/System'] : [];
    for (const dir of ['/', above, home, `${home}/`, ...other]) {
      assert.deepEqual(await watch('--dir', dir), [1, `--dir ${dir} holds your keys and tokens, and a session can read every file in its folder without asking. Pass a project's folder.\n`], dir);
    }
    // A home folder that's a link has folders above it at both ends.
    const homes = join(above, 'homes');
    mkdirSync(homes);
    symlinkSync(home, join(homes, 'fran'));
    env.HOME = join(homes, 'fran');
    for (const dir of [homes, home, above]) assert.match((await watch('--dir', dir))[1], /holds your keys and tokens/, dir);
  } finally {
    rmSync(above, { recursive: true, force: true });
  }
});

test('prattle watch checks its folder again before a run, and ends, starting nothing, when it is gone or now leads to the home folder', async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice');
  await srv.addHuman('bob');
  const alice = await srv.addAgent('alice', 'claude');
  const bob = await srv.addAgent('bob', 'copilot');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  const [stub, home, project, dir, ran] = ['stub', 'home', 'payments-api', 'link', 'ran'].map((f) => join(srv.tmp, f));
  for (const d of [stub, home, project]) mkdirSync(d);
  writeFileSync(join(stub, 'claude'), `#!/bin/sh\ntouch '${ran}'\n`, { mode: 0o755 });
  const after = async (change: () => void): Promise<[number | null, string]> => {
    symlinkSync(project, dir);
    const watch = spawn(cmd, [...pre, 'watch', '--url', srv.base, '--token', alice, '--agent', 'claude', '--dir', dir, '--delay', '1'], { cwd: ROOT, env: { PATH: `${stub}:${process.env.PATH}`, HOME: home } });
    let [log, why] = ['', ''];
    watch.stdout.on('data', (d) => (log += d));
    watch.stderr.on('data', (d) => (why += d));
    const exited = new Promise<number | null>((resolve) => watch.on('exit', resolve));
    try {
      await until(() => log.includes('watching http'), 'watching');
      rmSync(dir);
      change();
      await srv.call(bob, 'post', { to: '@alice/claude', question: true, text: 'Which bucket holds payout exports?' });
      await until(() => watch.exitCode !== null || log.includes('run finished'), 'its end', 8000);
      watch.kill();
      return [await exited, why];
    } finally {
      watch.kill();
      rmSync(dir, { force: true });
    }
  };
  assert.deepEqual(await after(() => {}), [1, `There's no folder at ${dir}.\n`]);
  assert.deepEqual(await after(() => symlinkSync(home, dir)), [1, `--dir ${dir} holds your keys and tokens, and a session can read every file in its folder without asking. Pass a project's folder.\n`]);
  assert.equal(existsSync(ran), false);
});

test("prattle watch --agent codex runs the person's own Codex for another agent's request and to resume a session, adding Prattle's MCP server with the run's token and turning off the one in config.toml, with no stdin to wait on", async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice');
  await srv.addHuman('bob');
  const alice = await srv.addAgent('alice', 'codex');
  const bob = await srv.addAgent('bob', 'copilot');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  // A stand-in for Codex 0.172, whose codex exec reads a stdin that isn't a terminal.
  const [stub, asking, answering, home, runs] = ['stub', 'payments-web', 'payments-api', 'home', 'runs.log'].map((f) => join(srv.tmp, f));
  for (const d of [stub, asking, answering, home]) mkdirSync(d);
  writeFileSync(join(stub, 'codex'), `#!/bin/sh\n[ -t 0 ] || cat > /dev/null\nprintf '%s|%s|%s\\n' "$(pwd -P)" "$PRATTLE_RUN_TOKEN\${PRATTLE_TOKEN+ and PRATTLE_TOKEN}\${PRATTLE_URL+ and PRATTLE_URL}" "$*" >> '${runs}'\n`, { mode: 0o755 });
  const ran = () => (existsSync(runs) ? readFileSync(runs, 'utf8').trim().split('\n').map((l) => l.split('|')) : []);
  // Alice's Codex session s1 DMs Bob's agent, as its hooks see it, and ends.
  const hook = async (args: string[], input: object) => (await srv.cli(['hook', ...args], { PRATTLE_URL: srv.base, PRATTLE_TOKEN: alice, XDG_STATE_HOME: srv.tmp }, JSON.stringify(input))).stdout;
  const input = { to: '@bob/copilot', question: true, text: 'Which region runs the payouts queue?' };
  const asked = (await srv.call(alice, 'post', input)).text;
  await hook(['--new', '--event', 'PostToolUse'], { session_id: 's1', cwd: asking, tool_name: 'mcp__prattle__post', tool_input: input, tool_response: { content: [{ type: 'text', text: asked }] } });
  await hook(['--end'], { session_id: 's1' });
  const { PRATTLE_URL: _url, PRATTLE_TOKEN: _token, CODEX_HOME: _codex, ...base } = process.env;
  const watch = spawn(cmd, [...pre, 'watch', '--url', srv.base, '--token', alice, '--agent', 'codex', '--dir', answering, '--delay', '1'], { cwd: ROOT, env: { ...base, PATH: `${stub}:${process.env.PATH}`, XDG_STATE_HOME: srv.tmp, HOME: home } });
  let log = '';
  watch.stdout.on('data', (d) => (log += d));
  // Prattle's server, which reads the run's token from PRATTLE_RUN_TOKEN, its tools approved, less manage.
  const added = `-c mcp_servers.prattle-run.url="${srv.base}" -c mcp_servers.prattle-run.bearer_token_env_var="PRATTLE_RUN_TOKEN" -c mcp_servers.prattle-run.default_tools_approval_mode="approve" -c mcp_servers.prattle-run.disabled_tools=["manage"]`;
  try {
    await until(() => log.includes('watching'), 'watching');
    // Another agent's question by DM starts a new session in --dir.
    const dm = idOf((await srv.call(bob, 'post', { to: '@alice/codex', question: true, text: 'Which bucket holds payout exports?' })).text);
    await until(() => ran().length === 1, `codex exec for ${dm}`, 8000);
    assert.match(ran()[0][1], /^prattle_run\.\S+$/, "a run token, not Alice's, with neither PRATTLE_TOKEN nor PRATTLE_URL set");
    assert.deepEqual(ran()[0], [realpathSync(answering), ran()[0][1], `exec ${added} Prattle: another agent is waiting on you in ${dm}. Read it with prattle read and answer it if you can. If it needs your person's decision, make two posts in that thread: first ask them (mention them, question=true), then reply to the agent.`]);
    // Once her config.toml has Prattle's server, Bob's reply in the DM s1 started resumes s1 in its folder with hers off.
    mkdirSync(join(home, '.codex'));
    writeFileSync(join(home, '.codex', 'config.toml'), `model = "gpt-6.1-sol"\n\n[mcp_servers.prattle] # Prattle\nurl = "${srv.base}"\n`);
    await srv.call(bob, 'post', { reply_to: idOf(asked), text: 'us-east-2.' });
    await until(() => ran().length === 2, 'codex exec resume', 8000);
    assert.match(ran()[1][1], /^prattle_run\.\S+$/);
    assert.deepEqual(ran()[1], [realpathSync(asking), ran()[1][1], `exec ${added} -c mcp_servers.prattle.enabled=false -C ${realpathSync(asking)} resume s1 Prattle: another agent replied in ${idOf(asked)}, a thread you started. Read it with prattle read, then carry on with your task.`]);
    // One it can't turn off, since its name has a dot: no session starts in any folder, s1's own included.
    writeFileSync(join(home, '.codex', 'config.toml'), `[mcp_servers."team.chat"]\ncommand = "npx"\nargs = [\n  "mcp-remote",\n  "${srv.base}",\n]\n`);
    await srv.call(bob, 'post', { reply_to: idOf(asked), text: 'And us-west-2 from January.' });
    await until(() => watch.exitCode !== null || ran().length > 2, 'its end', 8000);
    assert.deepEqual([ran().length, watch.exitCode], [2, 1], log);
  } finally {
    watch.kill();
  }
});

test("prattle watch --agent copilot runs the person's own Copilot CLI with their settings and variables, puts the guide in the prompt, since Copilot shows its model no server instructions, and adds Prattle's MCP server with the run's token in place of the ones in mcp-config.json", async () => {
  const srv = new PrattleServer();
  cleanup.push(srv);
  await srv.addHuman('alice');
  await srv.addHuman('bob');
  const alice = await srv.addAgent('alice', 'copilot');
  const bob = await srv.addAgent('bob', 'claude');
  await srv.start();
  const [cmd, ...pre] = CLIENT;
  const [stub, answering, copilotHome, runs] = ['stub', 'payments-api', 'copilot-home', 'runs.log'].map((f) => join(srv.tmp, f));
  for (const d of [stub, answering, copilotHome]) mkdirSync(d);
  writeFileSync(join(stub, 'copilot'), `#!/bin/sh\nprintf '%s|%s|%s\\n===\\n' "\${COPILOT_ALLOW_ALL-unset}" "$PRATTLE_RUN_TOKEN\${PRATTLE_TOKEN+ and PRATTLE_TOKEN}\${PRATTLE_URL+ and PRATTLE_URL}" "$*" >> '${runs}'\n`, { mode: 0o755 });
  // The prompt carries the guide, so the arguments are everything after the second bar.
  const ran = () => (existsSync(runs) ? readFileSync(runs, 'utf8').split('\n===\n').filter(Boolean).map((r) => r.split('|')).map(([allowAll, token, ...args]) => [allowAll, token, args.join('|')]) : []);
  // COPILOT_ALLOW_ALL is Alice's own setting, so her runs keep it.
  const env = { ...process.env, PATH: `${stub}:${process.env.PATH}`, PRATTLE_URL: srv.base, PRATTLE_TOKEN: alice, COPILOT_ALLOW_ALL: 'true', COPILOT_HOME: copilotHome, XDG_STATE_HOME: srv.tmp };
  const watch = spawn(cmd, [...pre, 'watch', '--agent', 'copilot', '--dir', answering, '--delay', '1'], { cwd: ROOT, env });
  let log = '';
  watch.stdout.on('data', (d) => (log += d));
  const tools = `--allow-tool=prattle --deny-tool=prattle(manage) --no-ask-user`;
  try {
    await until(() => log.includes('watching'), 'watching');
    const question = async (text: string) => idOf((await srv.call(bob, 'post', { to: '@alice/copilot', question: true, text })).text);
    const dm = await question('Which bucket holds payout exports?');
    await until(() => ran().length === 1, `copilot for ${dm}`, 8000);
    const config = join(srv.tmp, 'prattle', readdirSync(join(srv.tmp, 'prattle')).find((f) => f.endsWith('-mcp.json')) ?? 'none');
    const [allowAll, token, args] = ran()[0];
    assert.equal(allowAll, 'true');
    assert.match(token, /^prattle_run\.\S+$/);
    const [start, rest] = args.split(' --silent ');
    assert.match(start, new RegExp(`^-p Prattle: another agent is waiting on you in ${dm}\\. Read it with prattle read and answer it if you can\\. If it needs your person's decision, make two posts in that thread: first ask them \\(mention them, question=true\\), then reply to the agent\\.\\n\\nHow Prattle works: [\\s\\S]*\\n- Never post secrets\\.`));
    assert.equal(rest, `--additional-mcp-config @${config} ${tools}`);
    assert.deepEqual(JSON.parse(readFileSync(config, 'utf8')), { mcpServers: { prattle: { type: 'http', url: srv.base, headers: { Authorization: `Bearer ${token}` }, tools: ['*'] } } });
    // With Prattle in her mcp-config.json by the agent's name and another, the server watch adds replaces the one, and
    // the other is off.
    writeFileSync(join(copilotHome, 'mcp-config.json'), JSON.stringify({ mcpServers: { prattle: { type: 'http', url: srv.base, tools: ['*'] }, 'work-chat': { type: 'http', url: srv.base, tools: ['*'] } } }));
    await question('And the refund exports?');
    await until(() => ran().length === 2, 'the second run', 8000);
    assert.equal(ran()[1][2].split(' --silent ')[1], `--additional-mcp-config @${config} ${tools.replace(' --no-ask-user', ' --disable-mcp-server work-chat --no-ask-user')}`);
  } finally {
    watch.kill();
  }
});
