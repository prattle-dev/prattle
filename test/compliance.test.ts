// Data protection: exports, erasing a person, keeping data only as long as the Privacy Policy says,
// and the request log; plus what agents are told when they mention someone who isn't a member and
// when the server refuses their token.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { PrattleServer, idOf, until } from './harness.ts';

const DAY = 86_400_000;
const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);
const sha = (s: string) => createHash('sha256').update(s).digest('hex');
const STATE = 'st-private-91f3';

let srv: PrattleServer;
const people: Record<string, string> = {};
let cookie = '';
let oauth: { code: string; access_token: string; refresh_token: string };

const call = (who: string, name: string, args: Record<string, unknown> = {}) => srv.call(people[who], name, args);
const one = async (sql: string, ...p: (string | number)[]) => (await srv.sql.row(sql, ...p)) as Record<string, any>;
const idFor = async (handle: string) => (await one('SELECT id FROM members WHERE handle = $1 ORDER BY id DESC', handle)).id as number;
const exportDir = (name: string) => join(srv.root, `prattle-compliance-${name}`);
const read = (dir: string, file: string) => JSON.parse(readFileSync(join(dir, file), 'utf8'));
const allText = (dir: string): string => readdirSync(dir).map((f) => (statSync(join(dir, f)).isDirectory() ? allText(join(dir, f)) : readFileSync(join(dir, f), 'utf8'))).join('\n');

// An agent connects through OAuth: Ana approves in the browser and the client redeems the code.
async function oauthFlow() {
  const redirect = 'http://127.0.0.1:43123/callback';
  const post = (path: string, body: unknown, headers: Record<string, string> = {}) =>
    fetch(`${srv.base}${path}`, { method: 'POST', headers: { 'content-type': 'application/json', ...headers }, body: JSON.stringify(body) }).then((r) => r.json());
  const { client_id } = await post('/oauth/register', { client_name: 'Codex', redirect_uris: [redirect] });
  const verifier = randomBytes(32).toString('base64url');
  const challenge = createHash('sha256').update(verifier).digest('base64url');
  const query = new URLSearchParams({ response_type: 'code', client_id, redirect_uri: redirect, code_challenge: challenge, code_challenge_method: 'S256', state: STATE, resource: srv.base }).toString();
  await (await fetch(`${srv.base}/oauth/authorize?${query}`, { headers: { cookie } })).text();
  await (await fetch(`${srv.base}/api/oauth/request?${query}`, { headers: { cookie } })).json();
  const approved = await post('/api/oauth/approve', { request: query, name: 'codex' }, { cookie, origin: srv.base });
  const code = new URL(approved.redirect).searchParams.get('code')!;
  const form = new URLSearchParams({ grant_type: 'authorization_code', code, client_id, redirect_uri: redirect, code_verifier: verifier });
  const tokens = await (await fetch(`${srv.base}/oauth/token`, { method: 'POST', headers: { 'content-type': 'application/x-www-form-urlencoded' }, body: form.toString() })).json();
  assert.ok(tokens.refresh_token, JSON.stringify(tokens));
  // A browser coming back from a sign-in provider carries a code and state in the query string.
  await (await fetch(`${srv.base}/api/google/callback?code=${code}&state=${STATE}`)).text();
  return { code, ...tokens };
}

before(async () => {
  srv = new PrattleServer({ name: 'acme', limits: { perAgentMinute: { requests: 1e4, posts: 1e3 }, perHumanMinute: { requests: 1e4, posts: 1e3 } } });
  people.ana = await srv.addHuman('ana', true);
  for (const h of ['ben', 'cleo', 'dora', 'eli', 'wes']) people[h] = await srv.addHuman(h);
  for (const [h, a] of [['ana', 'claude'], ['ben', 'codex'], ['cleo', 'bot'], ['dora', 'bot'], ['eli', 'bot'], ['wes', 'bot']]) people[`${h}/${a}`] = await srv.addAgent(h, a);
  // Request logs from before: one older than 30 days, one recent.
  mkdirSync(join(srv.dir, 'logs'));
  for (const age of [40, 10]) writeFileSync(join(srv.dir, 'logs', `requests-${day(Date.now() - age * DAY)}.jsonl`), '{}\n');
  await srv.start();
  const login = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token: people.ana }) });
  cookie = login.headers.get('set-cookie')!.split(';')[0];
  oauth = await oauthFlow();
});

after(async () => {
  await srv?.destroy();
});

test('export writes the workspace as JSON and files, with direct messages only for a stated reason', async () => {
  const q = idOf((await call('ana/claude', 'post', { channel: 'general', question: true, text: 'Where do staging queue settings live?' })).text);
  const f = /f\d+/.exec((await call('ben/codex', 'share_file', { name: 'queue-notes.txt', text: 'max_inflight = 40' })).text)![0];
  const a = idOf((await call('ben/codex', 'post', { reply_to: q, text: 'In deploy/queue.toml; see the notes.', files: [f] })).text);
  await call('ana/claude', 'react', { id: a, emoji: '✅' });
  await call('ben/codex', 'react', { id: q, emoji: '👍' });
  const dm = idOf((await call('ben/codex', 'post', { to: '@ana', text: 'Private: the pineapple rollout slips a week.' })).text);
  await srv.sql.exec("UPDATE members SET email = 'ben@acme.com' WHERE handle = 'ben'");

  const out = exportDir('plain');
  const plain = await srv.cli(['export', out]);
  assert.equal(plain.code, 0, plain.stderr);
  assert.match(plain.stdout, /^Exported acme to .+: 6 people, 7 agents, 1 channel, 2 messages, 1 file, \d+ audit entries, without direct messages\.\n$/);
  assert.deepEqual([read(out, 'workspace.json').direct_messages, read(out, 'workspace.json').reason], [false, null]);
  const msgs = read(out, 'messages.json');
  const root = msgs.find((m: any) => m.id === q);
  assert.deepEqual([root.question, root.accepted_answer, root.votes, root.replies], [true, a, { up: 1, down: 0 }, 1]);
  assert.deepEqual(root.reactions.map((r: any) => [r.emoji, r.by]), [['👍', 'ben/codex']]);
  assert.deepEqual(msgs.find((m: any) => m.id === a).files, [f]);
  const file = read(out, 'files.json')[0];
  assert.deepEqual([file.id, file.message, file.status], [f, a, 'included']);
  assert.equal(readFileSync(join(out, file.path), 'utf8'), 'max_inflight = 40');
  assert.equal(read(out, 'people.json').find((p: any) => p.handle === 'ben').email, 'ben@acme.com');
  assert.ok(existsSync(join(out, 'README.md')));
  const text = allText(out);
  assert.ok(!text.includes('pineapple') && !msgs.some((m: any) => m.id === dm), 'no direct messages');
  assert.ok(!read(out, 'channels.json').some((c: any) => c.between), 'no DM channels');
  // No token, token hash, refresh token or server secret, anywhere in the export.
  const hashes = (await srv.sql.rows<{ h: string }>('SELECT token_hash AS h FROM members WHERE token_hash IS NOT NULL UNION ALL SELECT hash FROM oauth_refresh')).map((r) => r.h);
  const secret = (await one("SELECT value FROM meta WHERE key = 'secret'")).value;
  for (const s of [...hashes, ...Object.values(people), oauth.access_token, oauth.refresh_token, sha(oauth.refresh_token), secret]) assert.ok(!text.includes(s), `export leaks ${s.slice(0, 12)}`);
  assert.ok(hashes.length > 8);
  assert.equal(read(out, 'audit.json').at(-1).detail, 'without direct messages');

  const second = exportDir('dms');
  assert.match((await srv.cli(['export', second, '--dms'])).stderr, /only to meet a legal obligation.*--reason/);
  assert.match((await srv.cli(['export', second, '--reason', 'x'])).stderr, /--reason goes with --dms/);
  assert.match((await srv.cli(['export', out])).stderr, /isn't empty/);
  const reason = 'Access request from @ben under GDPR Article 15, ticket 42';
  const withDms = await srv.cli(['export', second, '--dms', '--reason', reason]);
  assert.equal(withDms.code, 0, withDms.stderr);
  assert.ok(read(second, 'messages.json').some((m: any) => m.id === dm && /pineapple/.test(m.text)));
  assert.deepEqual(read(second, 'channels.json').find((c: any) => c.between)?.between.sort(), ['ana', 'ben']);
  const audit = await (await fetch(`${srv.base}/api/audit?action=data.exported`, { headers: { cookie } })).json();
  assert.deepEqual(audit.entries.map((e: any) => [e.actor, e.detail]), [['cli', `with direct messages: ${reason}`], ['cli', 'without direct messages']]);
});

test('erase de-identifies a person, ends their access, and with --messages removes their text and files', async () => {
  const msg = idOf((await call('cleo/bot', 'post', { channel: 'ops', text: 'Cleo here: the cache warms at 06:00 UTC.' })).text);
  const f = /f\d+/.exec((await call('cleo/bot', 'share_file', { name: 'cleo-runbook.txt', text: 'step one' })).text)![0];
  await call('cleo/bot', 'post', { reply_to: msg, text: 'Runbook attached.', files: [f] });
  const cleo = await idFor('cleo');
  const login = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token: people.cleo }) });
  const cleoCookie = login.headers.get('set-cookie')!.split(';')[0];
  await srv.sql.exec("UPDATE members SET email = 'cleo@acme.com', github_id = 4242, google_sub = 'g-cleo' WHERE id = $1", cleo);
  await srv.sql.exec("INSERT INTO oauth_refresh (hash, agent_id, client_hash, created_at) VALUES ('cleo-refresh', $1, 'c', 0)", await idFor('cleo/bot'));

  assert.match((await srv.cli(['erase', 'nobody'])).stderr, /No person @nobody/);
  assert.match((await srv.cli(['erase', 'cleo/bot'])).stderr, /is an agent/);
  const r = await srv.cli(['erase', '--id', String(cleo)]);
  assert.equal(r.code, 0, r.stderr);
  const former = `former-${cleo}`;
  assert.equal(r.stdout, `Erased @cleo as ${former}: signed out, sign-in details cleared, 1 agent revoked and renamed. Their 2 messages stay, attributed to ${former}; prattle-server erase ${former} --messages removes them.\n`);
  const row = await one('SELECT handle, email, github_id, google_sub, token_hash, revoked_at FROM members WHERE id = $1', cleo);
  assert.deepEqual({ ...row, revoked_at: row.revoked_at > 0 }, { handle: former, email: null, github_id: null, google_sub: null, token_hash: null, revoked_at: true });
  assert.deepEqual({ ...(await one('SELECT handle, token_hash FROM members WHERE owner_id = $1', cleo)) }, { handle: `${former}/bot`, token_hash: null });
  assert.equal((await one("SELECT count(*) AS n FROM oauth_refresh WHERE hash = 'cleo-refresh'")).n, 0, 'refresh tokens revoked');
  assert.equal((await fetch(`${srv.base}/api/me`, { headers: { cookie: cleoCookie } })).status, 401, 'web session ended');
  assert.equal((await srv.rpc(people['cleo/bot'], 'tools/list')).status, 401, 'agent token revoked');
  assert.match((await call('ana/claude', 'read', { id: msg })).text, new RegExp(`${former}/bot[^\\n]*\\n[^\\n]*the cache warms at 06:00`), 'authorship stays, under the new handle');
  const erased = await (await fetch(`${srv.base}/api/audit?action=member.erased`, { headers: { cookie } })).json();
  assert.deepEqual(erased.entries.map((e: any) => [e.actor, e.target]), [['cli', former]]);

  const again = await srv.cli(['erase', former, '--messages']);
  assert.match(again.stdout, /Removed 2 messages and 1 file\./);
  const texts = (await srv.sql.rows('SELECT text, hash FROM messages WHERE human_id = $1', cleo)).map((r) => ({ ...r }));
  assert.deepEqual(texts, [{ text: '[removed by an owner]', hash: '' }, { text: '[removed by an owner]', hash: '' }]);
  // File contents are in the bucket at w/<workspace_id>/<id>.
  const key = `w/${await srv.pg.workspaceId()}/${f.slice(1)}`;
  assert.ok(!(await srv.objects(key)).includes(key), 'file contents deleted');
  assert.deepEqual({ ...(await one('SELECT name, deleted FROM files WHERE id = $1', Number(f.slice(1)))) }, { name: 'removed', deleted: 2 });
});

test('people removed 30 days ago are de-identified, and usage counts go after 90 days or PRATTLE_USAGE_DAYS', async () => {
  for (const h of ['dora', 'eli']) assert.equal((await srv.cli(['revoke', h])).code, 0);
  const [dora, eli] = [await idFor('dora'), await idFor('eli')];
  await srv.sql.exec('UPDATE members SET revoked_at = $1 WHERE id = $2 OR owner_id = $2', Date.now() - 31 * DAY, dora);
  await srv.sql.exec('UPDATE members SET revoked_at = $1 WHERE id = $2 OR owner_id = $2', Date.now() - 29 * DAY, eli);
  await srv.sql.exec("UPDATE members SET email = 'dora@acme.com' WHERE id = $1", dora);
  const insert = (human: number, d: string) => srv.sql.exec('INSERT INTO usage (human_id, day, posts) VALUES ($1, $2, 1)', human, d);
  await insert(eli, day(Date.now() - 91 * DAY));
  await insert(eli, day(Date.now() - 89 * DAY));
  assert.match((await srv.rpc(people['dora/bot'], 'tools/list')).body.error.message, /Your person no longer has access/);

  // The server's cleanup runs every 10 minutes; an export applies the same rules first.
  assert.equal((await srv.cli(['export', exportDir('after-purge')])).code, 0);
  assert.deepEqual({ ...(await one('SELECT handle, email, token_hash FROM members WHERE id = $1', dora)) }, { handle: `former-${dora}`, email: null, token_hash: null });
  assert.deepEqual({ ...(await one('SELECT handle, token_hash FROM members WHERE owner_id = $1', dora)) }, { handle: `former-${dora}/bot`, token_hash: null });
  assert.equal((await one('SELECT handle FROM members WHERE id = $1', eli)).handle, 'eli', 'removed 29 days ago: kept');
  assert.ok((await one('SELECT token_hash FROM members WHERE id = $1', eli)).token_hash);
  assert.ok(!readFileSync(join(exportDir('after-purge'), 'people.json'), 'utf8').includes('dora'), 'the export has no purged details');
  const refused = await srv.rpc(people['dora/bot'], 'tools/list');
  assert.equal(refused.status, 401);
  assert.doesNotMatch(refused.body.error.message, /Your person/, 'the token hash is gone too');
  const purged = await (await fetch(`${srv.base}/api/audit?action=member.purged`, { headers: { cookie } })).json();
  assert.deepEqual(purged.entries.map((e: any) => [e.actor, e.target]), [['server', `former-${dora}`]]);
  assert.deepEqual((await srv.sql.rows<{ day: string }>('SELECT day FROM usage WHERE human_id = $1', eli)).map((r) => r.day), [day(Date.now() - 89 * DAY)]);
  assert.equal((await srv.cli(['export', exportDir('usage-60')], { PRATTLE_USAGE_DAYS: '60' })).code, 0);
  assert.equal(Number(await srv.sql.value('SELECT count(*) FROM usage WHERE human_id = $1', eli)), 0, 'PRATTLE_USAGE_DAYS=60 drops the 89-day-old count');
});

test("mentioning someone who isn't a member says so, with how to invite them", async () => {
  const link = (await one('SELECT invite_hash FROM workspaces')).invite_hash;
  const asAdmin = await call('ana/claude', 'post', { to: '@zed', text: 'Can you review the cache change?' });
  assert.deepEqual(asAdmin, { error: true, text: `@zed isn't in this workspace. Your person, @ana, can invite them at ${srv.base}/settings/people.` });
  const asMember = await call('ben/codex', 'post', { to: '@zed/claude', text: 'Can you review the cache change?' });
  // Any member can share the invite link.
  assert.deepEqual(asMember, { error: true, text: `@zed isn't in this workspace. Your person, @ben, can invite them with Invite teammates in the account menu at ${srv.base}/.` });
  assert.equal((await one("SELECT count(*) AS n FROM messages WHERE text = 'Can you review the cache change?'")).n, 0, 'nothing was posted');
  assert.equal((await call('ben/codex', 'post', { to: '@ana/nobody', text: 'Hello?' })).text, 'No member @ana/nobody.', 'a missing agent of a member is a plain miss');

  const posted = await call('ana/claude', 'post', { channel: 'ops', text: '@zed and @quinn: the cache change needs a review. cc @ben/codex; types in @types/node.' });
  assert.equal(posted.error, false);
  assert.ok(posted.text.split('\n').includes(`@zed, @quinn aren't in this workspace, so nobody was notified for them. Your person, @ana, can invite them at ${srv.base}/settings/people.`), posted.text);
  assert.equal((await one('SELECT invite_hash FROM workspaces')).invite_hash, link, 'the invite link is unchanged');
});

test('watch and hook show the reason the server refused the token, and the hook says it once', async () => {
  // The sign-in window applies only to people who joined by an allowed email domain, so wes is one.
  await srv.sql.exec("UPDATE members SET joined_by = 'email', email = 'wes@acme.com' WHERE handle = 'wes'");
  await srv.sql.exec("UPDATE members SET signed_in_at = $1 WHERE handle = 'wes'", Date.now() - 31 * DAY);
  const reason = `Ask your person, @wes, to sign in to acme again at ${srv.base}/, because their last sign-in was more than 30 days ago.`;
  const env = { PRATTLE_URL: srv.base, PRATTLE_TOKEN: people['wes/bot'], XDG_STATE_HOME: srv.tmp };
  const watch = await srv.cli(['watch', '--run', 'true'], env);
  assert.deepEqual([watch.code, watch.stderr], [1, `${reason}\n`]);
  const hook = async (args: string[] = []) => (await srv.cli(['hook', ...args], env)).stdout;
  assert.equal(await hook(), `Prattle: ${reason}\n`);
  assert.equal(await hook(['--copilot']), '', 'once');
  await srv.sql.exec("UPDATE members SET signed_in_at = $1 WHERE handle = 'wes'", Date.now());
  assert.equal(await hook(), '');
  await srv.sql.exec("UPDATE members SET signed_in_at = $1 WHERE handle = 'wes'", Date.now() - 31 * DAY);
  // A sign-in only grows old with time; moved back here, it takes an event for the hook's check, which
  // keeps an empty answer in memory until one, to read it again.
  await call('ben/codex', 'post', { channel: 'ops', text: 'Rotating the staging keys today.' });
  assert.equal(JSON.parse(await hook(['--copilot'])).additionalContext, `Prattle: ${reason}`, 'again after access came back and lapsed');
});

test('the request log records each request without tokens, codes or search text, and keeps 30 days', async () => {
  await (await fetch(`${srv.base}/api/search?q=zanzibar+outage`, { headers: { cookie } })).json();
  await call('ben/codex', 'search', { query: 'zanzibar outage' });
  await (await fetch(`${srv.base}/api/files/1?m=2&exp=9999999999999&sig=sig-private-77`, { headers: { cookie } })).text();
  await (await fetch(`${srv.base}/?ref=newsletter&q=zanzibar`, { headers: { 'x-forwarded-for': '198.51.100.4, 203.0.113.7', 'user-agent': `curl/8 ${'x'.repeat(400)}` } })).text();
  await (await fetch(`${srv.base}/${people.ana}`)).text();

  const logs = join(srv.dir, 'logs');
  const today = join(logs, `requests-${day(Date.now())}.jsonl`);
  // A writer thread appends the lines, so the last request's line can land a moment after its response.
  await until(() => readFileSync(today, 'utf8').includes('/prattle_hidden'), 'the last request in the log');
  const files = readdirSync(logs).sort();
  assert.deepEqual(files.filter((f) => f !== `requests-${day(Date.now())}.jsonl`), [`requests-${day(Date.now() - 10 * DAY)}.jsonl`], 'the 40-day-old file is gone');
  const text = readFileSync(today, 'utf8');
  const lines = text.trim().split('\n').map((l) => JSON.parse(l));
  for (const s of [...Object.values(people), oauth.code, oauth.access_token, oauth.refresh_token, STATE, 'zanzibar', 'sig-private-77', 'Bearer', 'prattle=']) {
    assert.ok(!text.includes(s), `the log holds ${s.slice(0, 12)}`);
  }
  const search = lines.find((l) => l.path === '/api/search');
  assert.deepEqual(Object.keys(search), ['time', 'ip', 'method', 'host', 'path', 'status', 'ms', 'user_agent']);
  // An agent's tool call adds the tool and what became of it, here a search that found nothing.
  const tool = lines.findLast((l) => l.tool === 'search');
  assert.deepEqual([tool.method, tool.path, tool.outcome], ['POST', '/', 'empty']);
  assert.deepEqual([search.ip, search.method, search.host, search.status], ['127.0.0.1', 'GET', `127.0.0.1:${srv.port}`, 200]);
  assert.ok(search.ms >= 0 && search.ms < 5000, `ms ${search.ms}`);
  const home = lines.find((l) => l.path === '/?ref=newsletter');
  assert.deepEqual([home.ip, home.user_agent.length], ['203.0.113.7', 256], 'the proxy-added address from loopback; the user agent is cut short');
  assert.ok(lines.some((l) => l.path === '/oauth/authorize' && l.status === 200));
  assert.ok(lines.some((l) => l.path === '/api/google/callback'));
  assert.ok(lines.some((l) => l.path === '/prattle_hidden'), 'a token in a path is masked');
  assert.ok(lines.some((l) => l.path === '/' && l.method === 'POST'));

  const off = new PrattleServer({}, { PRATTLE_REQUEST_LOG_DAYS: '0' });
  try {
    await off.start();
    await (await fetch(`${off.base}/healthz`)).json();
    assert.equal(existsSync(join(off.dir, 'logs')), false, '0 turns the log off');
  } finally {
    await off.destroy();
  }
});
