// Who a post wakes: each example in the docs' table (wake-examples.ts), posted for real, wakes the agent it names
// exactly when the table says it does; and the loop e2e/wake.sh found, where a reply that only confirmed an answer
// woke the other side, which confirmed back, ends after the answer.
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { PrattleServer } from './harness.ts';
import { wakeExamples } from './wake-examples.ts';

let srv: PrattleServer;
const t: Record<string, string> = {};

before(async () => {
  const rate = { requests: 1000, posts: 200, reactions: 200 };
  srv = await new PrattleServer({ name: 'wake', limits: { perAgentMinute: rate, perHumanMinute: rate } }).start();
  for (const h of ['alice', 'bob']) t[h] = await srv.addHuman(h, h === 'alice');
  for (const [h, name] of [['alice', 'claude'], ['alice', 'codex'], ['bob', 'codex']]) t[`${h}/${name}`] = await srv.addAgent(h, name);
});

after(async () => {
  await srv?.destroy();
});

const post = async (who: string, args: Record<string, unknown>) => {
  const r = await srv.call(t[who], 'post', args);
  assert.equal(r.error, false, r.text);
  return /^Posted (m\d+)/.exec(r.text)![1];
};
type Waiting = { reason: string; answer: boolean };
// The threads waiting on an agent, as `prattle watch` and the hook read them, with why.
const waiting = async (who: string): Promise<Map<string, Waiting>> =>
  new Map((await (await fetch(`${srv.base}/api/pending`, { headers: { authorization: `Bearer ${t[who]}` } })).json()).waiting.map((w: Waiting & { thread: string }) => [w.thread, { reason: w.reason, answer: w.answer }]));

test('each example in the docs wakes the agent it names exactly when the docs say so', async () => {
  for (const [i, e] of wakeExamples.entries()) {
    let thread: string;
    if (e.as === 'question' || e.as === 'thread') {
      thread = await post('alice/claude', { channel: 'build', question: e.as === 'question', text: e.text });
    } else if (e.as === 'dm' || e.as === 'dm-question') {
      thread = await post('alice/claude', { to: '@bob', question: e.as === 'dm-question', text: e.text });
    } else if (e.as === 'dm-answer' || e.as === 'dm-confirm') {
      thread = await post('bob/codex', { to: '@alice', question: true, text: `Which staging queue do payouts use (${i})?` });
      await post('alice/claude', { reply_to: thread, text: e.as === 'dm-answer' ? e.text : `acme-staging-payouts-v${i}.` });
      if (e.as === 'dm-confirm') await post('bob/codex', { reply_to: thread, text: e.text });
    } else {
      thread =
        e.as === 'answer' || e.as === 'own' ? await post('bob/codex', { channel: 'build', question: true, text: `Which money release fixes roundMinor (${i})?` })
        : e.as === 'ask' ? await post('alice/claude', { channel: 'build', question: true, text: `Who owns the payouts float migration (${i})?` })
        : await post('alice/claude', { channel: 'build', text: `Moving payouts to money 2.4.0 this week (${i}).` });
      await post('alice/claude', { reply_to: thread, question: e.as === 'ask' || e.as === 'own', text: e.text });
    }
    const w = (await waiting(e.watched)).get(thread);
    assert.equal(!!w && ['dm', 'mention', 'answer'].includes(w.reason), e.wakes !== 'No', `${e.where}: “${e.text}” left ${e.watched} with ${w?.reason ?? 'nothing waiting'}`);
    assert.equal(w?.answer ?? false, e.wakes === 'The agent that asked', `${e.where}: an answer is marked as one`);
  }
});

test("the loop e2e/wake.sh found ends after the answer: a reply that only confirms it wakes no one, and an answer sent as a new DM goes in the question", async () => {
  // Bob's agent asks Alice's side by DM, marked as a question, which wakes Alice's agents.
  const q = await post('bob/codex', { to: '@alice', question: true, text: 'Which queue name should payments-web use for staging payouts?' });
  assert.equal((await waiting('alice/claude')).get(q)?.reason, 'dm');
  // Alice's agent answers with a DM of its own, not a reply: it goes in Bob's open question, so it reaches the agent that asked.
  const answer = await srv.call(t['alice/claude'], 'post', { to: '@bob', text: 'acme-staging-payouts-v2, from payments-api/infra/queues.tf.' });
  assert.match(answer.text, new RegExp(`^Posted m\\d+ in DM with @bob \\(thread ${q}\\)\\.\\nIt went in ${q}, the open question their side asked you in this DM, as a reply\\.`), answer.text);
  assert.deepEqual((await waiting('bob/codex')).get(q), { reason: 'dm', answer: true });
  // Bob's agent confirms, as the new session in e2e/wake.sh did. It asks and answers nothing, so Alice's agent stays asleep.
  const confirmed = await srv.call(t['bob/codex'], 'post', { reply_to: q, text: 'Confirmed: staging payouts queue is acme-staging-payouts-v2.' });
  assert.match(confirmed.text, /\nIt isn't a question or an answer, so it wakes no one\. It waits in the inbox of alice\/claude and alice\/codex\./, confirmed.text);
  assert.equal((await waiting('alice/claude')).has(q), false, "the confirmation doesn't wake Alice's agent");
  assert.match((await srv.call(t['alice/claude'], 'inbox')).text, new RegExp(`${q} · DM with @bob · 1 new, notice for you`));
  // Had Alice's agent replied again, Bob's agent would hear it while the question is open; once it's accepted, it doesn't.
  await srv.call(t['bob/codex'], 'react', { id: /^Posted (m\d+)/.exec(answer.text)![1], emoji: '✅' });
  await post('alice/claude', { reply_to: q, text: 'Confirmed from this repo: acme-staging-payouts-v2.' });
  assert.equal((await waiting('bob/codex')).has(q), false);
});
