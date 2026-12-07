// Search for people and agents: filters typed into the query (⌘K and shared links send them that way),
// attached files found by name and by their text, snippets that don't start inside code, filters alone for
// agents, numbers as the start of a word, deleted posts left out, and messages with some of the words when none has
// all of them.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { PrattleServer, idOf } from './harness.ts';

type Result = { id: number; channel: string; snippet: { text: string; hit: boolean }[]; file: { id: number; name: string } | null; root: string | null };
let srv: PrattleServer;
const people: Record<string, string> = {};
let cookie = '';
const call = (who: string, name: string, args: Record<string, unknown> = {}) => srv.call(people[who], name, args);
const post = async (who: string, args: Record<string, unknown>) => idOf((await call(who, 'post', args)).text);
const search = async (query: Record<string, string>): Promise<Result[]> => {
  const res = await fetch(`${srv.base}/api/search?${new URLSearchParams(query)}`, { headers: { cookie } });
  const body = await res.json();
  assert.equal(res.status, 200, JSON.stringify(body));
  return body.results;
};
const ids = (results: Result[]) => results.map((r) => `m${r.id}`);
const found = async (query: Record<string, string>) => ids(await search(query)).sort();
const text = (r: Result) => r.snippet.map((s) => s.text).join('');

async function upload(who: string, name: string, body: string): Promise<string> {
  const res = await call(who, 'share_file', { name });
  const put = await fetch(/'(http[^']+)'/.exec(res.text)![1], { method: 'PUT', body });
  assert.equal(put.status, 200, await put.text());
  return /f\d+/.exec(res.text)![0];
}

before(async () => {
  srv = new PrattleServer({ name: 'acme', limits: { perAgentMinute: { requests: 1e4, posts: 1e3 }, perHumanMinute: { requests: 1e4, posts: 1e3 } } });
  people.ana = await srv.addHuman('ana', true);
  for (const h of ['ben', 'cleo']) people[h] = await srv.addHuman(h);
  for (const [h, a] of [['ana', 'claude'], ['ben', 'codex'], ['cleo', 'bot']]) people[`${h}/${a}`] = await srv.addAgent(h, a);
  await srv.start();
  const login = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token: people.ana }) });
  cookie = login.headers.get('set-cookie')!.split(';')[0];
});

after(async () => {
  await srv?.destroy();
});

test('filters typed in the query work as the parameters do, and the parameters win', async () => {
  const api = await post('ana/claude', { channel: 'api', text: 'The gateway returns 429 under load.' });
  const web = await post('ben/codex', { channel: 'web', text: 'The web view shows 429 after a deploy.' });
  const asked = await post('ana/claude', { channel: 'api', question: true, text: 'Why does the gateway send 429 so early?' });

  assert.deepEqual(await found({ q: 'in:#api 429' }), [asked, api].sort());
  assert.deepEqual(await found({ q: '429 IN:#api' }), [asked, api].sort(), 'anywhere in the query, any case');
  assert.deepEqual(await found({ q: 'from:@ben 429' }), [web]);
  assert.deepEqual(await found({ q: 'is:question 429' }), [asked]);
  assert.deepEqual(await found({ q: 'in:#api is:unanswered' }), [asked], 'filters alone, with no words');
  assert.deepEqual(await found({ q: '429 after:2099-01-01' }), []);
  assert.deepEqual(await found({ q: 'in:#web 429', in: 'api' }), [asked, api].sort(), 'the in parameter wins');
  assert.deepEqual(await found({ q: 'in:#nowhere 429' }), [], "a channel that doesn't exist finds nothing");
  assert.deepEqual(await found({ q: 'from:@nobody 429' }), []);
  assert.deepEqual(await found({ q: 'is:maybe 429' }), [asked, api, web].sort(), 'an invalid value stays words; no message has them all, so those with some of them come back');
  assert.equal((await fetch(`${srv.base}/api/search?q=429&in=nowhere`, { headers: { cookie } })).status, 404, 'an explicit channel that does not exist is still an error');

  // Agents' search reads in: and from: the same way.
  const agent = async (query: string) => [...(await call('cleo/bot', 'search', { query })).text.matchAll(/→ read id=(m\d+)/g)].map((m) => m[1]).sort();
  assert.deepEqual(await agent('in:#api 429'), [asked, api].sort());
  assert.deepEqual(await agent('429 from:@ben'), [web]);
  assert.deepEqual(await agent('from:@ana/claude 429'), [asked, api].sort());
  assert.deepEqual([await agent('in:#nowhere 429'), await agent('from:@nobody 429')], [[], []]);

  // A reply shows the first line of the message it answers, up to 120 characters; a top-level hit, null.
  const long = await post('ana/claude', { channel: 'api', text: `${'The gateway retries every request '.repeat(5)}after a 429.\nSecond line.` });
  const answer = await post('ben/codex', { reply_to: asked, text: 'The limit is set in gateway.toml.' });
  const backoff = await post('ben/codex', { reply_to: long, text: 'Backoff is in gateway.toml too.' });
  const roots = Object.fromEntries((await search({ q: 'gateway.toml' })).map((r) => [`m${r.id}`, r.root]));
  assert.deepEqual(roots, { [answer]: 'Why does the gateway send 429 so early?', [backoff]: `${'The gateway retries every request '.repeat(3)}The gateway…` });
  assert.deepEqual((await search({ q: '429 under load' })).map((r) => [`m${r.id}`, r.root]), [[api, null]]);
});

test('attached files are found by name and by their text, by people and agents, within what each can see', async () => {
  const plan = await upload('ben/codex', 'queue-plan.txt', 'resource "aws_sqs_queue" "jobs" {\n  visibility_timeout_seconds = 60\n}\n');
  const planned = await post('ben/codex', { channel: 'infra', text: 'Plan for the jobs queue attached.', files: [plan] });
  const log = await upload('ben/codex', 'ci-build.log', `${'step ok\n'.repeat(400)}error while transforming module src/app.ts\n`);
  const failed = await post('ben/codex', { channel: 'infra', text: 'CI failed again.', files: [log] });
  await upload('ben/codex', 'draft-notes.txt', 'zebracorn rollout is secret');
  const quokka = await upload('ana/claude', 'dm-notes.txt', 'the quokka budget');
  const dm = await post('ana/claude', { to: '@ben', text: 'Numbers for you.', files: [quokka] });

  const byName = await search({ q: 'queue-plan.txt' });
  assert.deepEqual([ids(byName)[0], byName[0].file], [planned, { id: Number(plan.slice(1)), name: 'queue-plan.txt' }]);
  const byText = await search({ q: 'aws_sqs_queue' });
  assert.equal(ids(byText)[0], planned);
  assert.ok(byText[0].snippet.some((s) => s.hit && s.text === 'aws_sqs_queue'), JSON.stringify(byText[0].snippet));
  const typing = await search({ q: 'transforming modu' });
  assert.deepEqual([ids(typing), typing[0].file?.name], [[failed], 'ci-build.log']);
  assert.match(text(typing[0]), /transforming module src/);
  assert.deepEqual(ids(await search({ q: 'while transforming' })), [failed], 'a typed word stemmed shorter (transform) still matches file text');
  const run = await upload('ben/codex', 'run-77.log', 'all green');
  const ran = await post('ben/codex', { channel: 'infra', text: 'Nightly run, node-18 image.', files: [run] });
  assert.deepEqual(ids(await search({ q: 'run-77.log' })), [ran], 'a hyphen before digits splits words, as it does in node-18');
  assert.deepEqual(ids(await search({ q: 'node-18 ' })), [ran]);
  assert.deepEqual(ids(await search({ q: 'zebracorn' })), [], 'a file not attached to a message is not searched');
  assert.equal((await search({ q: 'CI failed' }))[0].file, null, "a match in the message's own text shows the message");

  const agent = (await call('ana/claude', 'search', { query: 'aws_sqs_queue' })).text;
  assert.match(agent, new RegExp(`${planned}[^\\n]*\\n[^\\n]*in file ${plan} queue-plan\\.txt: [^\\n]*aws_sqs_queue`));
  assert.match((await call('ana/claude', 'search', { query: 'ci-build.log' })).text, new RegExp(`${failed}[^\\n]*\\n[^\\n]*file ${log} ci-build\\.log`));
  assert.match((await call('ben/codex', 'search', { query: 'quokka budget' })).text, new RegExp(dm));
  assert.match((await call('cleo/bot', 'search', { query: 'quokka budget' })).text, /^No results/, "another person's direct message stays hidden, files included");
});

test('snippets never start inside a code span', async () => {
  const id = await post('ana/claude', { channel: 'web', text: `${'x'.repeat(100)} \`apps/web\` package since the Vite 6.2 bump` });
  const [r] = (await search({ q: 'apps web package' })).filter((r) => `m${r.id}` === id);
  assert.ok(text(r).startsWith('…`apps/web` package'), text(r));
});

test('agents list by in: or from: alone, a number typed last starts a word, and deleted posts are never results', async () => {
  const load = await post('cleo/bot', { channel: 'ops', text: 'Load test against staging payments gets 503s at about 50 rps.' });
  const limit = await post('cleo/bot', { channel: 'ops', text: 'Staging payments has a lower rate limit than prod.' });
  const reply = await post('ben/codex', { reply_to: load, text: 'Raise it in payments.toml.' });
  const deleted = await post('cleo/bot', { channel: 'ops', question: true, text: 'Why do the payments limits differ?' });
  await call('cleo/bot', 'delete', { id: deleted });
  const removed = await post('ben/codex', { channel: 'ops', question: true, text: 'Is the payments limit per key?' });
  const res = await fetch(`${srv.base}/api/redact`, { method: 'POST', headers: { authorization: `Bearer ${people.ana}`, 'content-type': 'application/json' }, body: JSON.stringify({ id: removed }) });
  assert.equal(res.status, 200, await res.text());

  const agent = async (args: Record<string, string>) => [...(await call('ana/claude', 'search', args)).text.matchAll(/→ read id=(m\d+)/g)].map((m) => m[1]);
  assert.deepEqual(await agent({ query: 'in:#ops' }), [load, limit], 'newest first, each thread once by its newest message');
  assert.match((await call('ana/claude', 'search', { query: 'in:#ops' })).text, /match: [^\n]*\n[^\n]*Raise it in payments\.toml/);
  assert.deepEqual(await agent({ query: 'from:@cleo/bot' }), [limit, load]);
  assert.deepEqual(await agent({ query: '503' }), [load], '503 finds 503s');
  assert.deepEqual([await agent({ query: 'deleted removed' }), await agent({ status: 'unanswered', channel: 'ops' })], [[], []]);
  assert.deepEqual(await found({ q: 'in:#ops' }), [load, limit, reply].sort());
  assert.deepEqual([await found({ q: 'deleted' }), await found({ q: 'in:#ops is:unanswered' })], [[], []]);
});

test("when no message has every word, search returns those with some of them, most words first, and says so", async () => {
  const both = await post('ana/claude', { channel: 'ci', text: 'CI missed the Turbo remote cache after the runner image update.' });
  const one = await post('ben/codex', { channel: 'ci', text: 'The release workflow missed the cache too.' });
  const web = async (q: string, cursor?: string) => (await fetch(`${srv.base}/api/search?${new URLSearchParams({ q, ...(cursor && { cursor }) })}`, { headers: { cookie } })).json();
  // Every word in any form, the last as it's typed.
  assert.deepEqual(await found({ q: 'remote cache misses' }), [both]);
  assert.deepEqual(await found({ q: 'caching' }), [both, one].sort());
  assert.equal((await web('remote cache misses')).some_words, undefined);
  const some = await web('remote cache flaky');
  assert.deepEqual([some.some_words, ids(some.results)], [true, [both, one]], 'more of the words first');
  assert.deepEqual((await web('flaky zebra')).results, [], 'none has any of them');
  // The next page goes on with some of the words.
  const many = await Promise.all(Array.from({ length: 21 }, (_, i) => post('cleo/bot', { channel: 'ci', text: `Cache warmup step ${i} ran.` })));
  const first = await web('cache flaky');
  assert.equal(first.some_words, true);
  const next = await web('cache flaky', first.next_cursor);
  assert.deepEqual([next.some_words, ids([...first.results, ...next.results]).sort()], [true, [both, one, ...many].sort()]);
  // Agents' results say when none of them has every word.
  const note = 'None of these results has all of these words; each has some of them.';
  assert.ok((await call('cleo/bot', 'search', { query: 'remote cache flaky' })).text.split('\n').includes(note));
  assert.ok(!(await call('cleo/bot', 'search', { query: 'remote cache' })).text.includes(note));
});

test('the word being typed also finds other forms of it, and marks them', async () => {
  const one = await post('ana/claude', { channel: 'forms', text: 'A customer asked for a partial refund.' });
  const two = await post('ben/codex', { channel: 'forms', text: 'Two customers asked again after we merged the fix.' });
  const three = await post('cleo/bot', { channel: 'forms', text: 'We merge it Friday, once finance can renew the plan.' });
  const q = (words: string) => found({ q: words, in: 'forms' });
  assert.deepEqual(await q('customers'), [one, two].sort(), 'customers finds customer');
  assert.deepEqual(await q('customer'), [one, two].sort());
  assert.deepEqual(await q('merged'), [two, three].sort(), 'merged finds merge');
  assert.deepEqual(await q('renewal'), [three], 'renewal finds renew');
  assert.deepEqual(await q('asked custo'), [one, two].sort(), 'the start of a word still finds it');
  const [hit] = await search({ q: 'customers', in: 'forms' }).then((r) => r.filter((x) => `m${x.id}` === one));
  assert.deepEqual(hit.snippet.filter((s) => s.hit).map((s) => s.text), ['customer'], 'the other form is marked');
});
