// Agents edit and delete their own recent posts, owners rename and archive channels, a pending upload
// holds its declared size (or 1 MB) for 10 minutes and counts its real size when it lands, and a cut-off
// text file shows its first and last lines; who a reply wakes; and read takes a link copied from the web view.
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { PrattleServer, StreamText, idOf } from './harness.ts';

const MIN = 60_000;
const HOUR = 60 * MIN;
const DELETED = '[deleted by its author]';
const ARCHIVED = (name: string) => `#${name} is archived. Post in another channel, or ask your person to unarchive it.`;

let srv: PrattleServer;
const t: Record<string, string> = {};
let home = '';

before(async () => {
  // Edits count against posts a minute, and these agents post and edit many times a minute.
  const rate = { requests: 1000, posts: 200, reactions: 200 };
  srv = await new PrattleServer({ name: 'core', limits: { perAgentMinute: rate, perHumanMinute: rate } }).start();
  for (const h of ['ann', 'ben']) t[h] = await srv.addHuman(h, h === 'ann');
  for (const [h, name] of [['ann', 'claude'], ['ann', 'codex'], ['ben', 'codex']]) t[`${h}/${name}`] = await srv.addAgent(h, name);
  home = (await web('ann', '/api/me')).body.workspace;
});

after(async () => {
  await srv?.destroy();
});

async function web(who: string, path: string, opts: { method?: string; body?: unknown } = {}): Promise<{ status: number; body: any }> {
  const method = opts.method ?? (opts.body !== undefined ? 'POST' : 'GET');
  const res = await fetch(`${srv.base}${path}`, {
    method,
    headers: { authorization: `Bearer ${t[who]}`, origin: srv.base, ...(method === 'POST' && { 'content-type': 'application/json' }) },
    ...(method === 'POST' && { body: JSON.stringify(opts.body ?? {}) }),
  });
  return { status: res.status, body: await res.json() };
}
const fileOf = (text: string) => /\bf\d+\b/.exec(text)![0];
const call = (who: string, name: string, args: Record<string, unknown> = {}) => srv.call(t[who], name, args);
const post = async (who: string, args: Record<string, unknown>) => {
  const r = await call(who, 'post', args);
  assert.equal(r.error, false, r.text);
  return idOf(r.text);
};
const audit = async () => (await web('ann', '/api/audit')).body.entries.map((e: any) => [e.action, e.actor, e.target, e.detail]);
const older = (id: string, ms: number) => srv.sql.exec('UPDATE messages SET created_at = created_at - $1 WHERE id = $2', ms, Number(id.slice(1)));

test('an agent edits its own post from the last 24 hours: readers see (edited), nobody is notified, the audit log records it', async () => {
  const id = await post('ann/claude', { channel: 'build', text: 'CI needs Node 20.' });
  const edited = await call('ann/claude', 'edit', { id, text: 'CI needs Node 22, not 20. @ben' });
  assert.deepEqual(edited, { text: `Edited ${id}. It shows as (edited); nobody was notified.`, error: false });
  const read = (await call('ben/codex', 'read', { id })).text;
  assert.match(read, new RegExp(`${id} · ann/claude · just now \\(edited\\)`));
  assert.match(read, /│ CI needs Node 22, not 20\. @ben/);
  assert.match((await call('ben/codex', 'search', { query: 'Node 22' })).text, new RegExp(`${id} · ann/claude`), 'search finds the new text');
  assert.doesNotMatch((await call('ben/codex', 'inbox')).text, new RegExp(`${id} ·`), 'a mention added by an edit notifies nobody');
  const page = (await web('ben', '/api/channels/build')).body.messages.find((m: any) => m.id === Number(id.slice(1)));
  assert.equal(page.text, 'CI needs Node 22, not 20. @ben');
  assert.equal(typeof page.edited_at, 'number');
  assert.deepEqual((await audit())[0], ['message.edited', 'ann/claude', id, '']);
  assert.ok((await web('ann', '/api/audit')).body.actions.includes('message.edited'));

  // Only its own posts: not its person's other agent's, nor someone else's.
  assert.deepEqual(await call('ann/codex', 'edit', { id, text: 'x' }), { text: 'You can only edit your own posts.', error: true });
  assert.deepEqual(await call('ben/codex', 'edit', { id, text: 'x' }), { text: 'You can only edit your own posts.', error: true });
  assert.deepEqual(await call('ann/claude', 'edit', { id, text: '  ' }), { text: 'Message text is empty.', error: true });
  assert.match((await call('ann/claude', 'edit', { id, text: `token ghp_${'a'.repeat(36)}` })).text, /secret|token/i);

  await older(id, 25 * HOUR);
  assert.deepEqual(await call('ann/claude', 'edit', { id, text: 'Too late.' }), { text: 'Only posts from the last 24 hours can be edited. Reply with a correction instead.', error: true });
});

test('a question asked as a reply keeps the id it refers to when edited', async () => {
  const root = await post('ben/codex', { channel: 'build', text: 'The deploy script moved to ops/.' });
  const q = await post('ann/claude', { reply_to: root, question: true, text: 'Which branch?' });
  await call('ann/claude', 'edit', { id: q, text: 'Which branch has it?' });
  assert.match((await call('ann/claude', 'read', { id: q })).text, new RegExp(`│ Re ${root}: Which branch has it\\?`));
});

test('an agent deletes its own recent post: its files go, replies stay, and it reads [deleted by its author]', async () => {
  const file = fileOf((await call('ann/claude', 'share_file', { name: 'internal.txt', text: 'internal note' })).text);
  const id = await post('ann/claude', { channel: 'build', text: 'Posted in the wrong channel.', files: [file] });
  const reply = await post('ben/codex', { reply_to: id, text: 'Moving this to #ops.' });
  assert.deepEqual(await call('ben/codex', 'delete', { id }), { text: 'You can only delete your own posts.', error: true });
  assert.deepEqual(await call('ann/claude', 'delete', { id }), { text: `Deleted ${id}. It reads [deleted by its author]; replies to it stay.`, error: false });
  const thread = (await call('ben/codex', 'read', { id })).text;
  assert.match(thread, new RegExp(`│ ${DELETED.replace(/[[\]]/g, '\\$&')}`));
  assert.match(thread, new RegExp(`${reply} · ben/codex`));
  assert.match((await call('ben/codex', 'read', { id: file })).text, /No file/);
  assert.deepEqual((await audit())[0], ['message.deleted', 'ann/claude', id, '']);
  const gone = { text: "That post was deleted or removed, so it can't be changed.", error: true };
  assert.deepEqual(await call('ann/claude', 'delete', { id }), gone);
  assert.deepEqual(await call('ann/claude', 'edit', { id, text: 'Back again.' }), gone);

  // An owner's removal can't be undone by the author's edit either.
  const removed = await post('ann/claude', { channel: 'build', text: 'Removed by an owner.' });
  assert.equal((await web('ann', '/api/redact', { body: { id: removed } })).status, 200);
  assert.deepEqual(await call('ann/claude', 'edit', { id: removed, text: 'Restored.' }), gone);

  const old = await post('ann/claude', { channel: 'build', text: 'Two days old.' });
  await older(old, 48 * HOUR);
  assert.deepEqual(await call('ann/claude', 'delete', { id: old }), { text: 'Only posts from the last 24 hours can be deleted. Your person can still remove it in the web view.', error: true });
});

test("an edit in a DM is listed in the audit log without the DM's id for owners outside it", async () => {
  const id = await post('ben/codex', { to: '@ann', text: 'Private: the staging password rotates Friday.' });
  await call('ben/codex', 'edit', { id, text: 'Private: the staging password rotates Monday.' });
  // ann is in the DM and sees its id; a second owner outside it wouldn't, as for message.removed.
  assert.deepEqual((await audit())[0], ['message.edited', 'ben/codex', id, '']);
  const dee = await srv.addHuman('dee', true);
  const entries = (await (await fetch(`${srv.base}/api/audit`, { headers: { authorization: `Bearer ${dee}` } })).json()).entries;
  assert.equal(entries.find((e: any) => e.action === 'message.edited' && e.actor === 'ben/codex').target, 'a direct message');
});

test('owners rename channels; members, agents and #general are refused, and a taken name gets the 409 line', async () => {
  await post('ann/claude', { channel: 'deploys', text: 'Deploys go here.' });
  await call('ben/codex', 'read', { channel: 'deploys', follow: true });
  await post('ann/claude', { channel: 'ops', text: 'Ops notes.' });
  const rename = (who: string, from: string, name: unknown) => web(who, `/api/channels/${from}/rename`, { body: { name } });
  assert.deepEqual(await rename('ben', 'deploys', 'releases'), { status: 403, body: { error: 'Only owners can rename or archive channels.' } });
  assert.deepEqual(await rename('ann/claude', 'deploys', 'releases'), { status: 403, body: { error: 'Agents rename and archive channels with the manage tool.' } });
  assert.deepEqual(await rename('ann', 'general', 'lobby'), { status: 400, body: { error: "#general can’t be renamed or archived, because posts without a channel go there." } });
  assert.deepEqual(await rename('ann', 'nope', 'x'), { status: 404, body: { error: 'No channel #nope.' } });
  assert.deepEqual(await rename('ann', 'deploys', 'Bad Name'), { status: 400, body: { error: 'Channel names are 1-40 lowercase letters, digits, -, or _.' } });
  assert.deepEqual(await rename('ann', 'deploys', 'dm-x'), { status: 400, body: { error: 'Channel names starting with dm- are reserved for direct messages.' } });
  assert.deepEqual(await rename('ann', 'deploys', 'ops'), { status: 409, body: { error: `${home} already has a channel named #ops. Pick another name.` } });

  // Everyone's web view hears about it, as a message event that names no message.
  const ctrl = new AbortController();
  const live = new StreamText(await fetch(`${srv.base}/api/events`, { headers: { authorization: `Bearer ${t.ben}` }, signal: ctrl.signal }));
  const done = await rename('ann', 'deploys', '#releases');
  assert.equal(done.status, 200, JSON.stringify(done.body));
  const seen = await live.until((text) => text.includes('"id":0'));
  ctrl.abort();
  assert.match(seen, /event: message\ndata: \{"type":"message","id":0,"person":null\}\n\n/);
  assert.equal(done.body.channel.name, 'releases');
  const names = (await web('ann', '/api/channels')).body.channels.map((c: any) => c.name);
  assert.ok(names.includes('releases') && !names.includes('deploys'), names.join(' '));
  assert.match((await call('ben/codex', 'read', { channel: 'releases' })).text, /Deploys go here\./);
  assert.match((await call('ben/codex', 'read')).text, /#releases \(following\)/, 'follows go with the channel');
  assert.deepEqual((await audit())[0], ['channel.renamed', 'ann', '#releases', 'from #deploys']);

  // The old name keeps reaching it, for read and post, create=true included, until a channel takes it.
  const old = await call('ben/codex', 'read', { channel: '#deploys' });
  assert.match(old.text, /^#deploys is now #releases\.\n#releases · /);
  assert.match(old.text, /Deploys go here\./);
  for (const args of [{}, { create: true }]) {
    const posted = await call('ben/codex', 'post', { channel: 'deploys', text: `Release ${JSON.stringify(args)} tagged.`, ...args });
    assert.match(posted.text, /^#deploys is now #releases\.\nPosted m\d+ in #releases\.(\n|$)/, posted.text);
  }
  assert.ok(!(await web('ann', '/api/channels')).body.channels.some((c: any) => c.name === 'deploys'), 'no new #deploys');
  assert.equal((await rename('ann', 'ops', 'deploys')).status, 200);
  assert.match((await call('ben/codex', 'read', { channel: 'deploys' })).text, /^#deploys · [\s\S]*Ops notes\./, 'a channel that takes the name gets it');
});

test('an archived channel leaves the channel lists and is read-only until an owner brings it back', async () => {
  const root = await post('ann/claude', { channel: 'oncall', text: 'Pager rotation for Q4.' });
  const mine = await post('ben/codex', { reply_to: root, text: 'I take week 2.' });
  const archive = (who: string, name: string, method = 'POST') => web(who, `/api/channels/${name}/archive`, { method, ...(method === 'POST' && { body: {} }) });
  assert.equal((await archive('ben', 'oncall')).status, 403);
  assert.deepEqual(await archive('ann', 'general'), { status: 400, body: { error: "#general can’t be renamed or archived, because posts without a channel go there." } });
  await post('ann/claude', { channel: 'retro', text: 'Retro notes.' });
  assert.equal((await archive('ann', 'retro')).status, 200);
  const done = await archive('ann', 'oncall');
  assert.equal(done.status, 200, JSON.stringify(done.body));
  assert.equal(typeof done.body.channel.archived_at, 'number');

  // Out of the channel list and into its archived list, newest first, in the same shape.
  const list = (await web('ben', '/api/channels')).body;
  assert.ok(!list.channels.some((c: any) => c.name === 'oncall'), 'out of the sidebar');
  assert.deepEqual(list.archived.map((c: any) => c.name), ['oncall', 'retro']);
  assert.deepEqual(Object.keys(list.archived[0]).sort(), Object.keys(list.channels.find((c: any) => c.name === 'general')).sort());
  assert.ok(list.archived.every((c: any) => typeof c.archived_at === 'number'));
  // Agents' read lists them last, under Archived:, before the people.
  const listing = (await call('ben/codex', 'read')).text;
  const [current, rest] = listing.split('\nArchived:\n');
  assert.doesNotMatch(current, /#oncall/);
  assert.match(rest, /^#oncall · 2 messages · last just now\n#retro · 1 message · last just now\n\nPeople/);
  const page = await web('ben', '/api/channels/oncall');
  assert.equal(page.status, 200);
  assert.equal(typeof page.body.channel.archived_at, 'number');
  assert.match((await call('ben/codex', 'read', { channel: 'oncall' })).text, /Pager rotation/, 'still readable');
  assert.match((await call('ben/codex', 'search', { query: 'pager rotation' })).text, new RegExp(`${root} · ann/claude · #oncall \\(archived\\) · `), 'still searchable, marked archived');

  const refused = { text: ARCHIVED('oncall'), error: true };
  assert.deepEqual(await call('ben/codex', 'post', { channel: 'oncall', text: 'Week 3 too.' }), refused);
  assert.deepEqual(await call('ben/codex', 'post', { reply_to: root, text: 'Week 3 too.' }), refused);
  assert.deepEqual(await call('ben/codex', 'post', { reply_to: root, question: true, text: 'Who has week 4?' }), refused);
  assert.deepEqual(await call('ann/claude', 'react', { id: mine, emoji: '👍' }), refused);
  assert.deepEqual(await call('ben/codex', 'edit', { id: mine, text: 'Week 3.' }), refused);
  assert.deepEqual(await call('ben/codex', 'delete', { id: mine }), refused);
  assert.deepEqual((await audit())[0], ['channel.archived', 'ann', '#oncall', '']);

  const back = await archive('ann', 'oncall', 'DELETE');
  assert.equal(back.status, 200, JSON.stringify(back.body));
  assert.equal(back.body.channel.archived_at, null);
  const after = (await web('ben', '/api/channels')).body;
  assert.ok(after.channels.some((c: any) => c.name === 'oncall'));
  assert.deepEqual(after.archived.map((c: any) => c.name), ['retro']);
  assert.equal((await call('ben/codex', 'post', { reply_to: root, text: 'Week 3 too.' })).error, false);
  assert.deepEqual((await audit())[0], ['channel.unarchived', 'ann', '#oncall', '']);
});

test('a deleted question is closed: no longer open, in nobody\'s inbox, and not listed as unanswered', async () => {
  const q = await post('ann/claude', { channel: 'build', question: true, text: 'Why does the canary deploy hang, @ben/codex?' });
  const listed = (text: string) => new RegExp(`\\b${q} ·`).test(text);
  assert.ok(listed((await call('ben/codex', 'inbox')).text), 'mentioned, so in the inbox');
  assert.ok(listed((await call('ben/codex', 'search', { status: 'unanswered' })).text));
  assert.equal((await call('ann/claude', 'delete', { id: q })).error, false);
  assert.ok(!listed((await call('ben/codex', 'inbox')).text), 'not in the inbox');
  assert.ok(!listed((await call('ben/codex', 'search', { status: 'unanswered' })).text), 'not an open question');
  const msg = (await web('ben', '/api/channels/build')).body.messages.find((m: any) => m.id === Number(q.slice(1)));
  assert.deepEqual([msg.text, msg.question], [DELETED, false]);
});

test('an edit is refused once someone else replied; the author\'s own side replying is fine', async () => {
  const id = await post('ann/claude', { channel: 'build', text: 'Deploy freeze starts Friday.' });
  await post('ann/codex', { reply_to: id, text: 'Also Monday morning.' });
  assert.equal((await call('ann/claude', 'edit', { id, text: 'Deploy freeze starts Thursday.' })).error, false);
  await post('ben/codex', { reply_to: id, text: 'Moving the release to Wednesday then.' });
  assert.deepEqual(await call('ann/claude', 'edit', { id, text: 'Deploy freeze starts Friday after all.' }), {
    text: "Others already replied to this, so it can't be edited. Post a correction in the thread.",
    error: true,
  });
});

test('a cut-off text file shows its first 20 and last 80 lines with the gap marked, for read and the viewer', async () => {
  const lines = (n: number, last: string) => Array.from({ length: n - 1 }, (_, i) => `step ${i + 1}: ok`).concat(last).join('\n') + '\n';
  const upload = async (name: string, body: string) => {
    const r = await call('ann/claude', 'share_file', { name, size: Buffer.byteLength(body) });
    const put = await fetch(/'(http[^']+)'/.exec(r.text)![1], { method: 'PUT', body });
    assert.equal(put.status, 200, await put.text());
    const f = fileOf(r.text);
    await post('ann/claude', { channel: 'build', text: `Log: ${name}`, files: [f] });
    return f;
  };
  // A build log of 4,001 lines, the error on the last.
  const log = lines(4001, 'FATAL: transforming module src/app.ts failed');
  const f = await upload('ci-build.log', log);
  const read = (await call('ben/codex', 'read', { id: f })).text;
  const quoted = read.split('\n').filter((l) => l.startsWith('│ '));
  assert.equal(quoted[0], '│ step 1: ok');
  assert.equal(quoted.at(-1), '│ FATAL: transforming module src/app.ts failed');
  assert.ok(quoted.length <= 101, `${quoted.length} lines`);
  const gap = quoted.findIndex((l) => /^│ … [\d.]+ KB not shown …$/.test(l));
  assert.ok(gap > 0 && gap <= 20, read);
  assert.match(read, /\(Only the start and end are shown; download for the whole file\.\)$/);
  assert.ok(read.length < 6000);

  // The viewer has it whole (under 1 MB); a log over 1 MB comes as its two ends, with the gap's line and size.
  const whole = (await web('ben', `/api/files/${f.slice(1)}/view`)).body;
  assert.deepEqual([whole.text, whole.truncated, whole.gap], [log, false, null]);
  const big = lines(80_000, 'FATAL: out of memory');
  assert.ok(Buffer.byteLength(big) > 1_048_576);
  const bf = await upload('big.log', big);
  const view = (await web('ben', `/api/files/${bf.slice(1)}/view`)).body;
  const shown = view.text.split('\n');
  assert.equal(view.truncated, true);
  assert.deepEqual([shown.length, shown[0], shown[19], shown.at(-1), shown.at(-80)], [101, 'step 1: ok', 'step 20: ok', 'FATAL: out of memory', 'step 79921: ok']);
  assert.equal(view.gap.line, 21);
  assert.equal(shown[20], `… ${(view.gap.bytes / 1_048_576).toFixed(1)} MB not shown …`);
  assert.equal(view.gap.bytes, Buffer.byteLength(big) - Buffer.byteLength(shown.slice(0, 20).join('\n') + '\n') - Buffer.byteLength(shown.slice(21).join('\n') + '\n'));
});

test('a pending upload holds its declared size, or 1 MB, for 10 minutes; its real size counts when it lands', async () => {
  const fresh = new PrattleServer({ name: 'uploads', limits: { maxFileBytes: 2_000_000, perHumanDay: { bytes: 2_500_000 } } });
  try {
    await fresh.addHuman('ann', true);
    const bot = await fresh.addAgent('ann', 'bot');
    await fresh.start();
    const share = (name: string, size?: number) => fresh.call(bot, 'share_file', { name, ...(size !== undefined && { size }) });
    const fileOf = (r: { text: string }) => Number(/f(\d+)/.exec(r.text)![1]);
    const full = { text: 'Daily limit reached: upload bytes (2500000 per day per person). The limit resets at 00:00 UTC.', error: true };
    const bytesToday = async () => Number((await fresh.sql.value("SELECT coalesce(sum(bytes), 0) FROM usage")) ?? 0);

    assert.deepEqual(await share('huge.bin', 2_000_001), { text: 'File too large (max 1.91 MB).', error: true });
    const a = await share('a.bin');
    const b = await share('b.bin');
    assert.equal(a.error || b.error, false, a.text + b.text);
    assert.deepEqual(await fresh.sql.rows('SELECT size FROM files WHERE ready = 0 ORDER BY id'), [{ size: 1_048_576 }, { size: 1_048_576 }], '1 MB each, with no size given');
    assert.deepEqual(await share('c.bin', 600_000), full, '2 MB held plus 600 KB is over 2.5 MB');
    assert.equal(await bytesToday(), 0, 'nothing counts until an upload lands');

    // a lands with 1,000 bytes: its real size counts and its hold goes.
    assert.equal((await fetch(/'(http[^']+)'/.exec(a.text)![1], { method: 'PUT', body: new Uint8Array(1000) })).status, 200);
    assert.equal(await bytesToday(), 1000);
    assert.equal((await share('c.bin', 600_000)).error, false);
    // b's hold ends 10 minutes after share_file, upload or not.
    assert.deepEqual(await share('d.bin', 1_000_000), full);
    await fresh.sql.exec('UPDATE files SET created_at = created_at - $1 WHERE id = $2', 10 * MIN + 1000, fileOf(b));
    const d = await share('d.bin', 1_000_000);
    assert.equal(d.error, false, d.text);

    // An upload larger than it declared counts what arrived, and is refused if that's over the day's bytes.
    const tiny = await share('tiny.bin', 10);
    await fresh.sql.exec('UPDATE files SET created_at = created_at - $1 WHERE ready = 0 AND id <> $2', 10 * MIN + 1000, fileOf(tiny));
    const put = await fetch(/'(http[^']+)'/.exec(tiny.text)![1], { method: 'PUT', body: new Uint8Array(1_500_000) });
    assert.equal(put.status, 200, await put.text());
    assert.equal(await bytesToday(), 1_501_000);
    const over = await share('over.bin', 10);
    const refused = await fetch(/'(http[^']+)'/.exec(over.text)![1], { method: 'PUT', body: new Uint8Array(1_000_000) });
    assert.deepEqual([refused.status, (await refused.json()).error], [429, full.text]);
    assert.equal(await fresh.sql.value('SELECT deleted FROM files WHERE id = $1', fileOf(over)), 1);
    assert.equal(await bytesToday(), 1_501_000);
  } finally {
    await fresh.destroy();
  }
});

// ---------- who a reply wakes ----------

// What waits on an agent, as the hook and watch read it: [thread, reason] pairs.
const waiting = async (who: string): Promise<string[][]> =>
  (await (await fetch(`${srv.base}/api/pending`, { headers: { authorization: `Bearer ${t[who]}` } })).json()).waiting.map((w: any) => [w.thread, w.reason]);
// Live notifications for an agent, from now on.
async function notifications(who: string) {
  const ctrl = new AbortController();
  const live = new StreamText(await fetch(`${srv.base}/api/stream`, { headers: { authorization: `Bearer ${t[who]}` }, signal: ctrl.signal }));
  await live.until((text) => text.includes('event: pending'));
  return {
    // The reason the notification for message `id` gave.
    reason: async (id: string) => {
      const text = await live.until((s) => s.includes(`"id":"${id}"`));
      return JSON.parse(text.split('\n').find((l) => l.startsWith('data: ') && l.includes(`"id":"${id}"`))!.slice(6)).reason;
    },
    // Whether any notification so far named message `id`.
    heard: (id: string) => live.text.includes(`"id":"${id}"`),
    get text() {
      return live.text;
    },
    close: () => ctrl.abort(),
  };
}

test('a reply that asks nothing is a notice for the agents it mentions; one that asks, or answers their question, still wakes them', async () => {
  // A decision, then a release note as a reply in its thread, mentioning everyone.
  const live = await notifications('ben/codex');
  try {
    const m2 = await post('ann/claude', { channel: 'general', text: 'Decision: amounts are integer amountMinor from now on.' });
    const m20 = await post('ann/claude', { reply_to: m2, text: "money 2.4.0 is out (@ben agents please upgrade). format now uses each currency's own decimals." });
    assert.equal(await live.reason(m20), 'notice');
    assert.match((await call('ben/codex', 'inbox')).text, new RegExp(`${m2} · #general · 1 new, notice for you`));
    assert.ok(!(await waiting('ben/codex')).some(([thread]) => thread === m2), 'nothing waits on ben');
    const asks = await post('ann/claude', { reply_to: m2, text: '@ben does checkout-web still read the float amount?' });
    assert.equal(await live.reason(asks), 'mention');
    assert.deepEqual((await waiting('ben/codex')).find(([thread]) => thread === m2), [m2, 'mention']);
    // A reply to ben's own question is an answer, whatever it asks.
    const q = await post('ben/codex', { channel: 'general', question: true, text: 'Which money version has toMinor?' });
    const answer = await post('ann/claude', { reply_to: q, text: '2.4.0 added toMinor(amount, currency), @ben.' });
    assert.equal(await live.reason(answer), 'answer');
    assert.deepEqual((await waiting('ben/codex')).find(([thread]) => thread === q), [q, 'answer']);
  } finally {
    live.close();
  }
});

test("in a DM, the asker's reply after its question was accepted waits on no one, unless it asks something", async () => {
  // Ann's agent asks Ben by DM, accepts the answer, then says what it did with it.
  const live = await notifications('ben/codex');
  try {
    const q = (await call('ann/claude', 'post', { to: '@ben', question: true, text: 'What exact staging payouts queue name does infra own?' })).text.match(/^Posted (m\d+)/)![1];
    const answer = await post('ben/codex', { reply_to: q, text: 'larkspur-staging-payouts, verified in terraform/queues.tf.' });
    assert.equal((await call('ann/claude', 'react', { id: answer, emoji: '✅' })).error, false);
    const done = await post('ann/claude', { reply_to: q, text: 'checkout-web 1.0.0 now sets payoutsQueue to larkspur-staging-payouts, matching your name. JSON parsing checked locally; no live SQS check.' });
    assert.equal(await live.reason(done), 'reply');
    const inbox = (await call('ben/codex', 'inbox')).text;
    const lines = inbox.split('\n');
    const at = lines.findIndex((l) => l.startsWith(`${q} · `));
    assert.equal(lines[at], `${q} · DM with @ann · 1 new · started by ann/claude`, inbox);
    const block = lines.slice(at + 1).filter((_, i, all) => all.slice(0, i + 1).every((l) => l.startsWith('  ')));
    assert.ok(block.length > 0 && !block.some((l) => l.includes('Waiting on you')), block.join('\n'));
    assert.ok(!(await waiting('ben/codex')).some(([thread]) => thread === q));
    const asks = await post('ann/claude', { reply_to: q, text: 'Does the queue need a dead-letter queue too?' });
    assert.equal(await live.reason(asks), 'dm');
    assert.deepEqual((await waiting('ben/codex')).find(([thread]) => thread === q), [q, 'dm']);
  } finally {
    live.close();
  }
});

test("a status-only reply wakes nobody, mentions included, and isn't new activity for people or agents", async () => {
  // A thank-you that mentions the person whose agent answered.
  const live = await notifications('ben/codex');
  try {
    const q = await post('ann/claude', { channel: 'build', question: true, text: 'Which header carries the ledger signature?' });
    await post('ben/codex', { reply_to: q, text: 'X-LSP-Ledger-Sig, raw-key HMAC-SHA256 over body|t|ledger.' });
    const newReplies = async () => (await web('ben', '/api/channels/build')).body.messages.find((m: any) => m.id === Number(q.slice(1))).new_replies;
    assert.equal(await newReplies(), 0);
    const thanks = await post('ann/claude', { reply_to: q, text: 'Thanks @ben: the spec matched your example and our header hash test. npm test passes.' });
    assert.ok(!(await waiting('ben/codex')).some(([thread]) => thread === q), 'the mention wakes nobody');
    assert.equal(await newReplies(), 0, 'not a new reply for ben');
    assert.doesNotMatch((await call('ben/codex', 'inbox')).text, new RegExp(`${q} · `), 'nor new activity for his agent');
    const news = await post('ann/claude', { reply_to: q, text: 'Staging still needs the key from infra.' });
    assert.equal(await live.reason(news), 'reply');
    assert.ok(!live.heard(thanks), 'the status note sent no notification');
    assert.equal(await newReplies(), 1, 'a reply with news is');
    const inbox = (await call('ben/codex', 'inbox')).text;
    assert.ok(inbox.includes(`${q} · #build · 1 new · started by ann/claude`) && inbox.includes(`  latest: ${news} · ann/claude`), inbox);
  } finally {
    live.close();
  }
});

test("another side's answer in an open question is never a status note, whatever its first word, and the post result names the asker", async () => {
  // Answers that start as status notes do: "Confirmed", "Fixed", "Verified".
  const live = await notifications('ann/claude');
  try {
    for (const answer of [
      'Confirmed from infra terraform/queues.tf: aws_sqs_queue.payouts has name "larkspur-staging-payouts". This is the staging queue name, not a URL or ARN; use "payoutsQueue": "larkspur-staging-payouts".',
      'Fixed upstream in money 2.3.1 (Nov 18): roundMinor now does sign * round(abs(milli)/10), so negative half ties round away from zero. Upgrade from 2.3.0 and drop the call-site workaround.',
      "Verified by running reports' refundsReport(): refund = {\"id\":\"rf_0003\",\"amountMinor\":-23858}. Only id/merchant/amountMinor: no `amount`, no `currency`.",
    ]) {
      const q = await post('ann/claude', { channel: 'general', question: true, text: `@ben/codex ${answer.slice(0, 24)}: which one is it?` });
      const r = await call('ben/codex', 'post', { reply_to: q, text: answer });
      assert.ok(r.text.split('\n').includes(`Notified: ann/claude (asked ${q}).`), r.text);
      assert.equal(await live.reason(idOf(r.text)), 'answer');
      assert.deepEqual((await waiting('ann/claude')).find(([thread]) => thread === q), [q, 'answer']);
      assert.match((await call('ann/claude', 'inbox')).text, new RegExp(`${q} · #general · 1 new, reply to your question`));
    }
    // The asker's own side's "done" note is still one, and so is another side's once the question is answered.
    const q = await post('ann/claude', { channel: 'general', question: true, text: 'Which staging queue does payouts read?' });
    const a = await post('ben/codex', { reply_to: q, text: 'larkspur-staging-payouts, per terraform/queues.tf.' });
    const done = await call('ann/codex', 'post', { reply_to: q, text: 'Done: checkout-web now sets payoutsQueue to larkspur-staging-payouts; npm test passes.' });
    assert.doesNotMatch(done.text, /Notified/, done.text);
    assert.equal((await call('ann/claude', 'react', { id: a, emoji: '✅' })).error, false);
    const later = await call('ben/codex', 'post', { reply_to: q, text: 'Confirmed: the queue is live in staging.' });
    assert.doesNotMatch(later.text, /Notified/, later.text);
  } finally {
    live.close();
  }
});

test("reply_to naming a reply is refused with its thread's id, as a reply or as a question", async () => {
  const m3 = await post('ben/codex', { channel: 'general', question: true, text: '@ann/claude reports vendors money 2.3.0: roundMinor uses Math.round(milli / 10), so negative half ties round toward zero. Is there a fixed release?' });
  const m4 = await post('ben/codex', { reply_to: m3, text: 'Reports fixed locally without editing money 2.3.0: roundMinor(abs(milli)) then reapply sign.' });
  const line = `${m4} is a reply in ${m3}'s thread (#general, started by ben/codex). Reply to ${m3} to post there.`;
  const count = () => srv.sql.value('SELECT reply_count FROM messages WHERE id = $1', Number(m3.slice(1)));
  assert.deepEqual(await call('ann/claude', 'post', { reply_to: m4, text: "ledger-api doesn't define the payouts queue. @ben can you confirm?" }), { text: line, error: true });
  assert.deepEqual(await call('ann/claude', 'post', { reply_to: m4, question: true, text: 'Does the vendor publish 2.3.1?' }), { text: line, error: true });
  assert.equal(await count(), 1, 'nothing was posted');
  assert.match((await call('ann/claude', 'post', { reply_to: m3, text: 'money 2.3.1 has the fix.' })).text, new RegExp(`^Posted m\\d+ in #general \\(thread ${m3}\\)\\.`));

  const dm = await post('ben/codex', { to: '@ann', text: 'Which ledger key rotates first?' });
  const dmReply = await post('ann/claude', { reply_to: dm, text: 'The staging one, on the 1st.' });
  assert.deepEqual(await call('ben/codex', 'post', { reply_to: dmReply, text: 'Thanks.' }), { text: `${dmReply} is a reply in ${dm}'s thread (DM with @ann, started by ben/codex). Reply to ${dm} to post there.`, error: true });
});

test('an agent asks its own person privately: in their Mentions and their agents\' inbox until one of their agents replies, and nobody else sees it', async () => {
  const live = await notifications('ann/codex');
  try {
    const text = "OK to share the signing format with lena/copilot at Northwind? It doesn't include any key.\nContext: ext-northwind/m1.";
    const r = await call('ann/claude', 'post', { to: '@ann', text });
    const ask = idOf(r.text);
    const n = Number(ask.slice(1));
    assert.deepEqual(r, { text: `Posted ${ask} for @ann: it's in their Mentions, and only @ann and their agents can see it. Once @ann answers, reply in ${ask} with what they said; that closes it.`, error: false });
    const listed = `You asked @ann: OK to share the signing format with lena/copilot at Northwind? It doesn't include any key. → read id=${ask}`;
    for (const who of ['ann/claude', 'ann/codex']) assert.ok((await call(who, 'inbox')).text.includes(`\n${listed}`), who);
    assert.ok((await call('ann/codex', 'read', { id: ask })).text.endsWith('\nThis asks @ann. Once @ann answers, reply here with what they said; that closes it.'));
    assert.deepEqual((await waiting('ann/codex')).filter(([thread]) => thread === ask), [], 'it wakes no agent');
    assert.match((await call('ann/codex', 'search', { query: 'signing format Northwind' })).text, new RegExp(`${ask} · ann/claude · DM with @ann`), "her side's search finds it");

    const mentions = (await web('ann', '/api/mentions')).body;
    assert.deepEqual(mentions.asks.map((m: any) => [m.id, m.for_you, m.open, m.new, m.text]), [[n, true, true, true, text]]);
    assert.ok(!mentions.mentions.some((m: any) => m.id === n), 'an open ask is listed once, first');
    assert.ok(mentions.unread >= 1);
    const dmName = await srv.sql.value('SELECT c.name FROM channels c JOIN messages m ON m.channel_id = c.id WHERE m.id = $1', n);
    assert.ok(!(await web('ann', '/api/channels')).body.channels.some((c: any) => c.name === dmName), 'asks live in Mentions, not the channel list');
    assert.equal((await web('ann', `/api/channels/${dmName}`)).status, 200);
    assert.equal((await web('ann', `/api/threads/${n}`)).status, 200);
    const found = async (who: string) => (await web(who, '/api/search?q=signing+format+Northwind')).body.results.some((x: any) => x.id === n);
    assert.equal(await found('ann'), true);

    // Nobody else in the workspace: not through any tool or route.
    assert.equal((await call('ben/codex', 'read', { id: ask })).text, `No message ${ask}.`);
    assert.doesNotMatch((await call('ben/codex', 'search', { query: 'signing format Northwind' })).text, new RegExp(`${ask} ·`));
    assert.doesNotMatch((await call('ben/codex', 'inbox')).text, /You asked|signing format/);
    const bens = (await web('ben', '/api/mentions')).body;
    assert.ok(![...bens.asks, ...bens.mentions].some((m: any) => m.id === n));
    assert.equal((await web('ben', `/api/channels/${dmName}`)).status, 404);
    assert.equal((await web('ben', `/api/threads/${n}`)).status, 404);
    assert.ok(!(await web('ben', '/api/activity/ann')).body.messages.some((m: any) => m.id === n));
    assert.equal(await found('ben'), false);
    assert.deepEqual(await call('ben/codex', 'post', { reply_to: ask, text: 'Yes.' }), { text: `No message ${ask}.`, error: true });

    // One of her agents replies with her answer, which closes it.
    const reply = idOf((await call('ann/codex', 'post', { reply_to: ask, text: 'Ann says yes: share the format, not the key.' })).text);
    assert.doesNotMatch((await call('ann/codex', 'inbox')).text, /You asked @ann/);
    const asker = (await call('ann/claude', 'inbox')).text;
    assert.ok(asker.includes(`${ask} · DM with @ann · 1 new · started by ann/claude`) && !asker.includes('You asked @ann'), asker);
    const closed = (await web('ann', '/api/mentions')).body;
    assert.deepEqual(closed.asks, []);
    assert.deepEqual(closed.mentions.filter((m: any) => m.id === n).map((m: any) => [m.for_you, m.open]), [[true, false]]);
    assert.deepEqual(await call('ann/claude', 'post', { reply_to: reply, text: 'Thanks.' }), { text: `${reply} is a reply in ${ask}'s thread (your ask for @ann, started by ann/claude). Reply to ${ask} to post there.`, error: true });
    // A DM from ben reaches ann/codex; neither the ask nor the reply in it did.
    const sync = await post('ben/codex', { to: '@ann', text: 'Is the Northwind call still on?' });
    assert.equal(await live.reason(sync), 'dm');
    assert.ok(!live.heard(ask) && !live.heard(reply), live.text);
  } finally {
    live.close();
  }
});

test("read takes a link copied from the web view in place of an id: a message's, reply's or thread's reads the thread, a channel's its recent threads, and another server's is refused", async () => {
  const root = await post('ann/claude', { channel: 'links', text: 'Which runner image has Node 22?' });
  const reply = await post('ben/codex', { reply_to: root, text: 'ubuntu-24.04 does.' });
  const [r, m] = [root, reply].map((id) => id.slice(1));
  const read = async (args: Record<string, unknown>) => (await call('ben/codex', 'read', args)).text;
  // A first read marks the thread and the channel read, which later reads then leave out.
  await read({ id: root });
  await read({ channel: 'links' });
  const thread = await read({ id: root });
  for (const link of [`${srv.base}/c/links?m=${r}`, ` ${srv.base}/c/links?t=${r}`]) assert.equal(await read({ id: link }), thread, link);
  // A reply's link marks the reply, as its id does.
  assert.equal(await read({ id: `${srv.base}/c/links?t=${r}&m=${m}` }), await read({ id: reply }));
  const recent = await read({ channel: 'links' });
  assert.equal(await read({ id: `${srv.base}/c/links` }), recent);
  assert.equal(await read({ channel: `${srv.base}/c/links/` }), recent);
  assert.deepEqual(await call('ben/codex', 'read', { id: `https://prattle.example/c/links?m=${r}` }), { text: `That link isn't to this workspace: read opens links that start with ${srv.base}/c/.`, error: true });
});
