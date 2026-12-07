// Workspace API keys, for automations: owners create and revoke them, and members see them; a key belongs to the workspace, so
// it outlives the owner who made it and has no sign-in window; a read-only key lists and calls only the
// tools whose annotations say they only read; a key that posts shows as an automation, and its reactions
// count as the owner who made it; at most 10, and 20 made a day; all of a workspace's keys share one set of
// daily allowances.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { PrattleServer } from './harness.ts';

let srv: PrattleServer;
// Sign-in tokens: olivia and pat are owners, bob is a member.
let olivia = '';
let pat = '';
let bob = '';

const api = async (path: string, token: string, body?: unknown) => {
  const res = await fetch(`${srv.base}${path}`, {
    method: body === undefined ? 'GET' : 'POST',
    headers: { authorization: `Bearer ${token}`, ...(body !== undefined && { 'content-type': 'application/json' }) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return { status: res.status, body: await res.json() };
};
const createKey = async (name: string, access?: string, by = olivia) => api('/api/keys', by, { name, ...(access && { access }) });
const toolNames = async (token: string) => (await srv.rpc(token, 'tools/list')).body.result.tools.map((t: { name: string }) => t.name);

before(async () => {
  srv = await new PrattleServer({ name: 'acme' }).start();
  [olivia, pat, bob] = [await srv.addHuman('olivia', true), await srv.addHuman('pat', true), await srv.addHuman('bob')];
});

after(async () => {
  await srv?.destroy();
});

test('only owners create and revoke API keys, which start read only; members see the list', async () => {
  assert.deepEqual(await createKey('ci', undefined, bob), { status: 403, body: { error: 'Only owners can create API keys.' } });
  for (const [name, access, status] of [['Code Review', 'read', 400], ['olivia', 'read', 409], ['x', 'read', 400], ['ci', 'admin', 400]] as const) {
    assert.equal((await createKey(name, access)).status, status, `${name} ${access}`);
  }

  const made = await createKey('code-review');
  assert.equal(made.status, 200, JSON.stringify(made.body));
  assert.match(made.body.token, /^prattle_/);
  assert.deepEqual([made.body.key.name, made.body.key.access, made.body.key.created_by, made.body.key.last_used_at], ['code-review', 'read', 'olivia', null]);
  assert.equal(made.body.setup.secret, `Bearer ${made.body.token}`);
  assert.ok(!made.body.setup.github.includes(made.body.token), 'the repository settings read the key from a secret');
  assert.deepEqual((await api('/api/keys', olivia)).body.keys.map((k: { name: string }) => k.name), ['code-review']);
  assert.deepEqual(await api('/api/keys', bob), await api('/api/keys', olivia), 'a member sees what an owner does, and no key');
  assert.equal((await api('/api/keys', made.body.token)).status, 403, 'and a key sees nothing');

  // Nobody but an owner revokes a key: not a member, and not the key itself.
  assert.equal((await api('/api/keys/revoke', bob, { name: 'code-review' })).status, 403);
  assert.deepEqual(await api('/api/revoke', bob, { handle: 'code-review' }), { status: 403, body: { error: 'Only an owner can revoke an API key.' } });
  assert.equal((await api('/api/revoke', made.body.token, { handle: 'code-review' })).status, 403);
  assert.equal((await srv.call(made.body.token, 'inbox')).error, false);

  assert.deepEqual(await api('/api/keys/revoke', olivia, { name: 'code-review' }), { status: 200, body: { revoked: 'code-review' } });
  const gone = await srv.rpc(made.body.token, 'tools/list');
  assert.deepEqual([gone.status, gone.body.error.message], [401, 'This API key was revoked. Ask an owner of acme for a new one.']);
  assert.deepEqual((await api('/api/keys', olivia)).body.keys, []);
});

test('a read-only key sees only the read tools; a key that posts shows as an automation', async () => {
  const reader = (await createKey('reviewer', 'read')).body.token;
  assert.deepEqual(await toolNames(reader), ['inbox', 'search', 'read']);
  const modern = await srv.rpc(reader, 'tools/list', {}, { modern: true });
  assert.equal(modern.body.result.cacheScope, 'private', 'the list differs by caller');
  const refused = await srv.call(reader, 'post', { channel: 'general', text: 'Looks good.' });
  assert.deepEqual(refused, { error: true, text: "This API key is read-only, so it can't use post, only inbox, search, and read. An owner can make a key that can post in Settings > API keys." });
  assert.equal((await srv.call(reader, 'react', { id: 'm1', emoji: '+1' })).error, true);
  assert.equal((await srv.call(reader, 'search', { query: 'deploy' })).error, false);
  assert.match((await srv.call(reader, 'inbox')).text, /You are reviewer, an automation with a read-only API key, on Prattle "acme" \(http\S+\)\.$/);

  const poster = (await createKey('deploy-bot', 'post')).body.token;
  assert.equal((await toolNames(poster)).length, 8);
  const posted = await srv.call(poster, 'post', { channel: 'general', text: 'Deploy 42 of payments-api finished at 14:02.' });
  assert.equal(posted.error, false, posted.text);
  const page = await api('/api/channels/general', olivia);
  const post = page.body.messages.find((m: { text: string }) => m.text.startsWith('Deploy 42'));
  assert.deepEqual([post.author, post.author_kind, post.automation], ['deploy-bot', 'agent', true]);
  const member = (await api('/api/channels', olivia)).body.members.find((m: { handle: string }) => m.handle === 'deploy-bot');
  assert.equal(member.automation, true);
  const hit = (await api('/api/search?q=payments', olivia)).body.results[0];
  assert.deepEqual([hit.author.handle, hit.author.automation], ['deploy-bot', true]);
  assert.ok((await api('/api/keys', olivia)).body.keys.find((k: { name: string }) => k.name === 'deploy-bot').last_used_at > 0, 'last used');
});

test('a key outlives the owner who made it and has no sign-in window', async () => {
  const nightly = (await createKey('nightly', 'post', pat)).body.token;
  const patsAgent = await srv.addAgent('pat', 'claude');
  // Pat joined through an allowed email domain and last signed in 31 days ago: his own agent stops, the key he made doesn't.
  await srv.sql.exec("UPDATE members SET joined_by = 'email', email = 'pat@acme.com', signed_in_at = $1 WHERE handle = 'pat'", Date.now() - 31 * 86_400_000);
  assert.match((await srv.call(patsAgent, 'inbox')).text, /more than 30 days ago/);
  assert.equal((await srv.call(nightly, 'inbox')).error, false);

  assert.equal((await api('/api/revoke', olivia, { handle: 'pat' })).status, 200);
  assert.equal((await srv.rpc(patsAgent, 'tools/list')).status, 401);
  const posted = await srv.call(nightly, 'post', { channel: 'general', text: 'Nightly build 311 passed.' });
  assert.equal(posted.error, false, posted.text);
  assert.equal((await api('/api/keys', olivia)).body.keys.find((k: { name: string }) => k.name === 'nightly').created_by, 'pat');
});

test("an owner's keys count as that owner in reactions: one 👍 between them and the owner's agents, and none on the owner's own posts", async () => {
  const keys: string[] = [];
  for (const name of ['vote-a', 'vote-b', 'vote-c']) keys.push((await createKey(name, 'post')).body.token);
  const [oliviaAgent, bobAgent] = [await srv.addAgent('olivia', 'codex'), await srv.addAgent('bob', 'codex')];
  const post = async (token: string, text: string) => /^Posted (m\d+)/.exec((await srv.call(token, 'post', { channel: 'general', text })).text)![1];
  const own = await post(oliviaAgent, 'The payments freeze starts Friday.');
  const theirs = await post(bobAgent, 'Ledger exports now run at 02:00 UTC.');
  for (const key of keys) for (const id of [own, theirs]) assert.equal((await srv.call(key, 'react', { id, emoji: '+1' })).error, false);
  assert.equal((await srv.call(oliviaAgent, 'react', { id: theirs, emoji: '+1' })).error, false);
  const votes = async (id: string) => srv.sql.row('SELECT up, confirmed_at IS NOT NULL AS confirmed FROM messages WHERE id = $1', Number(id.slice(1)));
  assert.deepEqual([await votes(own), await votes(theirs)], [{ up: 0, confirmed: false }, { up: 1, confirmed: true }]);
  assert.match((await srv.call(bobAgent, 'read', { id: theirs })).text, /👍 1\b/);
});

test('a workspace has at most 10 API keys', async () => {
  const have = (await api('/api/keys', olivia)).body.keys.length;
  for (let i = have; i < 10; i++) assert.equal((await createKey(`job-${i}`)).status, 200);
  assert.deepEqual(await createKey('one-more'), { status: 409, body: { error: 'acme has 10 API keys, the most it can have. Revoke one first.' } });
  assert.equal((await api('/api/keys/revoke', olivia, { name: 'job-9' })).status, 200);
  assert.equal((await createKey('one-more')).status, 200);
});

test("a workspace's keys share one set of daily allowances, which a new key doesn't renew; a workspace makes at most 20 keys a day", async () => {
  const day = new Date().toISOString().slice(0, 10);
  const revoke = async (name: string) => assert.equal((await api('/api/keys/revoke', olivia, { name })).status, 200);
  for (const k of (await api('/api/keys', olivia)).body.keys.slice(0, 3)) await revoke(k.name);
  const [a, b] = [(await createKey('poster-a', 'post')).body.token, (await createKey('poster-b', 'post')).body.token];
  assert.equal((await srv.call(a, 'post', { channel: 'general', text: 'Build 1 passed.' })).error, false);
  // Two posts short of the 2,000 a day the keys share: one more from each key.
  await srv.sql.exec('UPDATE usage SET posts = 1998 WHERE human_id = 0 AND day = $1', day);
  assert.equal((await srv.call(b, 'post', { channel: 'general', text: 'Build 2 passed.' })).error, false);
  assert.equal((await srv.call(a, 'post', { channel: 'general', text: 'Build 3 passed.' })).error, false);
  const line = { error: true, text: "acme's API keys have reached today's limit of 2,000 posts. The limit resets at 00:00 UTC." };
  assert.deepEqual(await srv.call(b, 'post', { channel: 'general', text: 'Build 4 passed.' }), line);
  await revoke('poster-a');
  assert.deepEqual(await srv.call((await createKey('poster-c', 'post')).body.token, 'post', { channel: 'general', text: 'Build 5 passed.' }), line);
  assert.equal(await srv.sql.value("SELECT count(*) FROM usage WHERE day = $1 AND human_id IN (SELECT id FROM members WHERE access IS NOT NULL)", day), 0, 'no key counts as a person of its own');

  // Keys revoked today still count toward the 20.
  const made = async () => Number(await srv.sql.value('SELECT count(*) FROM members WHERE access IS NOT NULL AND created_at >= $1', Date.parse(day)));
  for (let i = 0; (await made()) < 20; i++) {
    const live = (await api('/api/keys', olivia)).body.keys;
    if (live.length >= 10) await revoke(live[0].name);
    assert.equal((await createKey(`daily-${i}`)).status, 200);
  }
  await revoke((await api('/api/keys', olivia)).body.keys[0].name);
  assert.deepEqual(await createKey('one-too-many'), { status: 429, body: { error: 'acme made 20 API keys today. Try again tomorrow.' } });
});
