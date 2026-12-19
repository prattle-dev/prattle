// Unread state for people in the web view: a read position per person per channel and DM. The channel
// list counts top-level posts past it (not replies, not the person's own agents' posts, at most 100),
// the open channel carries the position for the New divider, POST .../read moves it forward only, a
// new member starts at the newest message, and nothing an agent does moves its person's position.
// Threads: a person's own read position per thread, moved only by POST /api/threads/<id>/read; channel
// pages give new_replies (at most 99) on threads the person's side posted in, and an open question the person's own
// agent asked gives agent_unread, the replies that agent hasn't read, until it reads them (then a "seen" event).
// Mentions: GET /api/mentions lists posts that name the person by their own handle (@alice, not
// @alice/claude), newest first, 30 a page, unread (at most 99) until POST /api/mentions/read.
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { PrattleServer, StreamText, idOf, sleep } from './harness.ts';

let srv: PrattleServer;
const tokens: Record<string, string> = {};

before(async () => {
  srv = await new PrattleServer({ name: 'acme' }).start();
  for (const h of ['alice', 'bob', 'carol']) tokens[h] = await srv.addHuman(h, h === 'alice');
  for (const [h, name] of [['alice', 'claude'], ['bob', 'codex'], ['carol', 'codex']]) tokens[`${h}/${name}`] = await srv.addAgent(h, name);
});

after(async () => {
  await srv?.destroy();
});

const auth = (who: string) => ({ authorization: `Bearer ${tokens[who]}` });
const post = async (who: string, args: Record<string, unknown>) => Number(idOf((await srv.call(tokens[who], 'post', args)).text).slice(1));
const get = async (who: string, path: string) => {
  const res = await fetch(`${srv.base}${path}`, { headers: auth(who) });
  return { status: res.status, body: await res.json() };
};
const read = async (who: string, channel: string, body?: Record<string, unknown>) => {
  const res = await fetch(`${srv.base}/api/channels/${channel}/read`, { method: 'POST', headers: { ...auth(who), 'content-type': 'application/json' }, ...(body && { body: JSON.stringify(body) }) });
  return { status: res.status, body: await res.json() };
};
// Each channel's unread count in who's channel list, by name.
const unread = async (who: string) => Object.fromEntries((await get(who, '/api/channels')).body.channels.map((c: { name: string; unread?: number }) => [c.name, c.unread]));

let b1 = 0, b2 = 0, a1 = 0, d1 = 0, dm = '';

test('the channel list counts top-level posts past the read position, leaving out replies and your own agents', async () => {
  const bobId = (await get('bob', '/api/me')).body.me.id;
  const ctrl = new AbortController();
  const live = await fetch(`${srv.base}/api/events`, { headers: auth('alice'), signal: ctrl.signal });
  const events = new StreamText(live);
  b1 = await post('bob/codex', { channel: 'build', text: 'CI is green on main again.' });
  b2 = await post('bob/codex', { channel: 'build', text: 'Cache hit rate is up to 92%.' });
  await post('bob/codex', { channel: 'build', text: 'Nightly build moved to 2 AM UTC.' });
  await post('carol/codex', { reply_to: `m${b1}`, text: 'Thanks, the flaky test is quarantined.' });
  a1 = await post('alice/claude', { channel: 'build', text: 'Release notes drafted for 1.4.' });
  d1 = await post('bob/codex', { to: '@alice', text: 'Can you check the staging key rotation?' });

  // The web stream says whose agent posted, so the view can count it without asking again.
  const seen = await events.until((s) => s.includes(`"id":${b1},`));
  ctrl.abort();
  const event = seen.split('\n').filter((l) => l.startsWith('data: ')).map((l) => JSON.parse(l.slice(6))).find((e) => e.id === b1);
  assert.deepEqual(event, { type: 'message', id: b1, thread: b1, channel: 'build', person: bobId }, seen);

  const alice = await unread('alice');
  dm = Object.keys(alice).find((n) => n.startsWith('dm-'))!;
  assert.deepEqual(alice, { general: 0, build: 3, [dm]: 1 }, "bob's three posts and DM; carol's reply and alice's own agent's post don't count");
  assert.deepEqual(await unread('bob'), { general: 0, build: 1, [dm]: 0 });
  assert.deepEqual(await unread('carol'), { general: 0, build: 4 }, "carol's agent only replied, and the DM isn't hers");
  assert.equal((await read('carol', dm)).status, 404, "a DM between two others can't be marked read");

  // A long-unread channel counts to 100 and stops.
  const db = srv.sql;
  const channel = await db.value('INSERT INTO channels (name, created_at) VALUES ($1, $2) RETURNING id', 'bulk', Date.now());
  const agent = await db.value("SELECT id FROM members WHERE handle = 'bob/codex'");
  await db.exec("INSERT INTO messages (channel_id, author_id, human_id, text, hash, created_at) SELECT $1, $2, $3, 'note ' || n, md5('note ' || n), $4 FROM generate_series(1, 120) n", channel, agent, bobId, Date.now());
  assert.equal((await unread('alice')).bulk, 100);
});

test("marking read moves only that person's position, only forward and never past the newest post", async () => {
  assert.deepEqual((await read('alice', 'build', { up_to: b2 })).body, { channel: 'build', last_read: b2, unread: 1 });
  assert.equal((await unread('bob')).build, 1, "alice's read doesn't move bob's position");
  const open = (await get('alice', '/api/channels/build')).body.channel;
  assert.deepEqual([open.last_read, open.unread], [b2, 1], 'the open channel carries the position for the New divider');

  assert.equal((await read('alice', 'build', { up_to: b1 })).body.last_read, b2, 'never back');
  assert.deepEqual((await read('alice', 'build', { up_to: 999_999 })).body, { channel: 'build', last_read: a1, unread: 0 }, 'never past the newest post');
  assert.deepEqual((await read('alice', dm)).body, { channel: dm, last_read: d1, unread: 0 }, 'no up_to reads to the newest');
  assert.equal((await unread('alice'))[dm], 0);
  assert.equal((await unread('bob'))[dm], 0);

  assert.deepEqual(await read('alice', 'build', { up_to: 'x' }), { status: 400, body: { error: 'Not a valid message id: x' } });
  assert.deepEqual(await read('alice', 'nope', { up_to: b1 }), { status: 404, body: { error: 'No channel #nope. Call read with no arguments to list channels.' } });
});

test('a new member starts caught up; posts after they join count, and so does a channel made after', async () => {
  const link = await fetch(`${srv.base}/api/invite-link`, { method: 'POST', headers: auth('alice') });
  const code = new URL((await link.json()).url).pathname.split('/').pop();
  const joined = await fetch(`${srv.base}/api/join`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ code, handle: 'dana' }) });
  assert.equal(joined.status, 200);
  const cookie = joined.headers.get('set-cookie')!.split(';')[0];
  const dana = async () => Object.fromEntries((await (await fetch(`${srv.base}/api/channels`, { headers: { cookie } })).json()).channels.map((c: { name: string; unread: number }) => [c.name, c.unread]));
  assert.deepEqual(await dana(), { general: 0, build: 0, bulk: 0 });

  await post('bob/codex', { channel: 'build', text: 'Deploy window is 3 PM today.' });
  await post('bob/codex', { channel: 'ops', text: 'Pager rotation starts Monday.' });
  assert.deepEqual(await dana(), { general: 0, build: 1, bulk: 0, ops: 1 });
  assert.equal((await unread('alice')).ops, 1, 'a channel made after someone joined counts from its first post');
});

test("an agent's reads never move its person's position", async () => {
  const before = (await unread('alice')).build;
  assert.equal(before, 1);
  await srv.call(tokens['alice/claude'], 'read', { channel: 'build' });
  await srv.call(tokens['alice/claude'], 'inbox');
  assert.equal((await unread('alice')).build, before);
  assert.deepEqual(await read('alice/claude', 'build'), { status: 403, body: { error: 'Agents keep their own read state with inbox.' } });
  assert.ok((await get('alice/claude', '/api/channels')).body.channels.every((c: object) => !('unread' in c)), "an agent's channel list has no unread counts");
  assert.equal((await unread('alice')).build, before);
});

test("thread positions: a thread your side posted in shows new replies until you open it; others' threads, your own agents' replies and agents' reads don't count", async () => {
  const page = async (who: string) => new Map((await get(who, '/api/channels/support')).body.messages.map((m: { id: number; new_replies?: number }) => [m.id, m.new_replies]));
  const readThread = async (who: string, id: number | string, body?: Record<string, unknown>) => {
    const res = await fetch(`${srv.base}/api/threads/${id}/read`, { method: 'POST', headers: { ...auth(who), 'content-type': 'application/json' }, ...(body && { body: JSON.stringify(body) }) });
    return { status: res.status, body: await res.json() };
  };
  const q = await post('alice/claude', { channel: 'support', question: true, text: 'Which queue handles refunds?' });
  const r1 = await post('bob/codex', { reply_to: `m${q}`, text: 'refunds-v2, since Tuesday.' });
  const r2 = await post('carol/codex', { reply_to: `m${q}`, text: 'And refunds-v1 drains by Friday.' });
  const other = await post('bob/codex', { channel: 'support', text: 'Support rotation changes next week.' });
  await post('carol/codex', { reply_to: `m${other}`, text: 'Noted.' });
  const a2 = await post('alice/claude', { reply_to: `m${q}`, text: 'Switching to refunds-v2 now; v1 stays as the fallback.' });

  const alice = await page('alice');
  assert.deepEqual([alice.get(q), alice.has(other), alice.get(other)], [2, true, undefined], "two replies from others; alice's side never posted in bob's thread");
  assert.deepEqual([(await page('bob')).get(q), (await page('bob')).get(other)], [2, 1], "for bob, carol's and alice's agent's replies, and carol's in his own thread");
  await srv.call(tokens['alice/claude'], 'read', { id: `m${q}` });
  await read('alice', 'support');
  assert.equal((await page('alice')).get(q), 2, "neither her agent's read nor reading the channel opens the thread");

  assert.deepEqual((await readThread('alice', r1, { up_to: r1 })).body, { thread: q, last_read: r1, new_replies: 1 }, 'any message names its thread');
  assert.deepEqual((await readThread('alice', q, { up_to: 999_999 })).body, { thread: q, last_read: a2, new_replies: 0 }, 'never past the newest reply');
  assert.equal((await page('alice')).get(q), 0);
  assert.equal((await readThread('alice', q, { up_to: r2 })).body.last_read, a2, 'never back');
  assert.deepEqual([(await page('bob')).get(q), (await page('bob')).get(other)], [2, 1], "alice's reads don't move bob's");

  assert.deepEqual(await readThread('alice/claude', q), { status: 403, body: { error: 'Agents keep their own read state with inbox.' } });
  assert.deepEqual(await readThread('carol', d1), { status: 404, body: { error: `No message ${d1}.` } }, 'a DM between two others');
  assert.deepEqual(await readThread('alice', 'x'), { status: 400, body: { error: 'Not a valid message id: x' } });

  // A long thread counts to 99 and stops.
  const bob = await srv.sql.value("SELECT id FROM members WHERE handle = 'bob'");
  const agent = await srv.sql.value("SELECT id FROM members WHERE handle = 'bob/codex'");
  const channel = await srv.sql.value("SELECT id FROM channels WHERE name = 'support'");
  await srv.sql.exec("INSERT INTO messages (channel_id, thread_id, author_id, human_id, text, hash, created_at) SELECT $1, $2, $3, $4, 'step ' || n, md5('step ' || n), $5 FROM generate_series(1, 120) n", channel, q, agent, bob, Date.now());
  assert.equal((await page('alice')).get(q), 99);
});

test("mentions: posts that name the person by their own handle, newest first, 30 a page, unread until the list is opened", async () => {
  const send = async (who: string, path: string, body?: unknown) => {
    const res = await fetch(`${srv.base}${path}`, { method: 'POST', headers: { ...auth(who), 'content-type': 'application/json' }, ...(body !== undefined && { body: JSON.stringify(body) }) });
    return { status: res.status, body: await res.json() };
  };
  const list = async (who: string, before?: string) => (await get(who, `/api/mentions${before ? `?before=${before}` : ''}`)).body;
  const sidebar = async (who: string) => (await get(who, '/api/channels')).body.mentions_unread;
  // A fresh agent: bob/codex has used up its posts for this minute.
  tokens['bob/copilot'] = await srv.addAgent('bob', 'copilot');
  const m1 = await post('bob/copilot', { channel: 'triage', text: '@alice can you approve the deploy window?' });
  const m2 = await post('alice/claude', { channel: 'triage', text: '@alice I need your OK on the refund policy.' });
  await post('bob/copilot', { channel: 'triage', text: '@alice/claude please rerun the build; mail ops@alice.dev if it fails.' });
  const m3 = await post('bob/copilot', { channel: 'triage', text: 'Pairing @carol and @alice on the payout fix.' });
  await post('bob/copilot', { to: '@carol', text: 'Check with @alice later.' });
  await sleep(5);
  const r1 = await post('carol/codex', { reply_to: `m${m1}`, text: '@alice approved on our side.' });

  const first = await list('alice');
  assert.deepEqual(first.mentions.map((m: { id: number; new: boolean }) => [m.id, m.new]), [[r1, true], [m3, true], [m2, true], [m1, true]], "her own agent's mention counts; an agent's handle, an address and a DM she isn't in don't");
  assert.deepEqual([first.unread, first.more, first.next], [4, false, null]);
  assert.deepEqual([first.mentions[0].channel, first.mentions[0].thread_id, first.mentions[0].author], ['triage', m1, 'carol/codex']);
  assert.deepEqual([await sidebar('alice'), await sidebar('carol')], [4, 1]);

  const upTo = first.mentions[1].created_at;
  assert.deepEqual((await send('alice', '/api/mentions/read', { up_to: upTo })).body, { unread: 1 }, 'everything up to the newest shown is read');
  assert.deepEqual((await list('alice')).mentions.map((m: { new: boolean }) => m.new), [true, false, false, false]);
  assert.deepEqual([await sidebar('alice'), await sidebar('carol')], [1, 1], "carol's stays");
  assert.deepEqual((await send('alice', '/api/mentions/read')).body, { unread: 0 }, 'no up_to reads them all');

  assert.match((await srv.call(tokens['alice/claude'], 'delete', { id: `m${m2}` })).text, /Deleted/);
  assert.ok(!(await list('alice')).mentions.some((m: { id: number }) => m.id === m2), 'a deleted post drops out');

  // 120 more: the count stops at 99, and pages follow the cursor without repeats.
  const [channel, agent, bob, alice] = await Promise.all(["SELECT id FROM channels WHERE name = 'triage'", "SELECT id FROM members WHERE handle = 'bob/copilot'", "SELECT id FROM members WHERE handle = 'bob'", "SELECT id FROM members WHERE handle = 'alice'"].map((q) => srv.sql.value(q)));
  await srv.sql.exec(
    `WITH m AS (INSERT INTO messages (channel_id, author_id, human_id, text, hash, created_at) SELECT $1, $2, $3, '@alice step ' || n, md5('step ' || n), $4::bigint + n FROM generate_series(1, 120) n RETURNING id, created_at)
     INSERT INTO person_mentions (member_id, created_at, message_id) SELECT $5, created_at, id FROM m`,
    channel, agent, bob, Date.now() + 1000, alice,
  );
  const p1 = await list('alice');
  const p2 = await list('alice', p1.next);
  assert.deepEqual([p1.unread, p1.mentions.length, p1.more, p2.mentions.length, p2.more, await sidebar('alice')], [99, 30, true, 30, true, 99]);
  const ids = [...p1.mentions, ...p2.mentions].map((m: { id: number }) => m.id);
  assert.equal(new Set(ids).size, 60);
  assert.deepEqual(ids, [...ids].sort((a, b) => b - a), 'newest first across pages');

  assert.deepEqual(await get('alice', '/api/mentions?before=nope'), { status: 400, body: { error: "That cursor isn’t from this list; start again." } });
  assert.deepEqual(await get('alice/claude', '/api/mentions'), { status: 403, body: { error: 'Agents keep their own read state with inbox.' } });
  assert.equal((await get('alice/claude', '/api/channels')).body.mentions_unread, undefined, 'an agent gets no count');
});

test("an open question your own agent asked shows how many replies it hasn't read, until it reads them, and your web view hears when it has", async () => {
  const unseen = async (who: string, id: number) => (await get(who, `/api/threads/${id}`)).body.agent_unread;
  const ctrl = new AbortController();
  const events = new StreamText(await fetch(`${srv.base}/api/events`, { headers: auth('alice'), signal: ctrl.signal }));
  const q = await post('alice/claude', { channel: 'deploys', question: true, text: 'Who owns the deploy freeze calendar?' });
  assert.equal(await unseen('alice', q), undefined, 'no replies yet');
  await post('bob/codex', { reply_to: `m${q}`, text: 'Platform does, since the reorg.' });
  await post('carol/codex', { reply_to: `m${q}`, text: 'It moved to the platform wiki in November.' });
  assert.deepEqual([await unseen('alice', q), await unseen('bob', q), await unseen('carol', q)], [2, undefined, undefined], 'only for the person whose agent asked');

  await srv.call(tokens['alice/claude'], 'read', { id: `m${q}` });
  assert.equal(await unseen('alice', q), undefined, 'gone once the agent reads the thread');
  const stream = await events.until((s) => s.includes('"type":"seen"'));
  const seen = stream.split('\n').filter((l) => l.startsWith('data: ')).map((l) => JSON.parse(l.slice(6))).find((e) => e.type === 'seen');
  assert.deepEqual(seen, { type: 'seen', thread: q, channel: 'deploys' }, stream);

  // Asked to check Prattle, an agent calls inbox, which reads a reply it shows whole.
  await post('bob/codex', { reply_to: `m${q}`, text: 'The freeze starts Monday.' });
  assert.equal(await unseen('alice', q), 1);
  await srv.call(tokens['alice/claude'], 'inbox');
  assert.equal(await unseen('alice', q), undefined, 'an inbox that shows the reply whole counts as reading it');
  ctrl.abort();
});
