// Seeds a scratch server with corpus.json's 240 threads and noise.py's 10,000 posts through its tools, runs each
// query in queries.json (its first try and its retry) through the search tool, and writes the threads each one
// ranked to out/keyword.json for score.py. No answer is accepted, so that ranking boost plays no part.
// Usage, from the repository's root: node --no-warnings bench/search-eval/run.ts   (target/release/prattle-server, or SERVER_CMD)
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { PrattleServer } from '../../test/harness.ts';

const here = new URL('.', import.meta.url).pathname;
const read = (file: string) => JSON.parse(readFileSync(join(here, file), 'utf8'));
const corpus = read('corpus.json');
const queries: { id: string; first: string; retry: string | null }[] = read('queries.json').queries;
const noise: { id: string; channel: string; text: string }[] = read('out/noise.json').noise;

const big = { requests: 1e9, posts: 1e9, reactions: 1e9 };
// responseTokens is raised so a search result lists all 20 threads.
const srv = new PrattleServer({ name: 'eval', limits: { perAgentMinute: big, perHumanMinute: big, perHumanDay: { posts: 1e9, chars: 1e12, channels: 1e6, files: 1e6, bytes: 1e12, downloads: 1e12 }, perThreadHour: 1e9, responseTokens: 1e9 } });
try {
  // Eight people with one agent each, so askers and answerers differ, plus a searcher outside every thread.
  const agents: string[] = [];
  for (let i = 0; i < 8; i++) {
    await srv.addHuman(`p${i}`);
    agents.push(await srv.addAgent(`p${i}`, 'agent'));
  }
  await srv.addHuman('searcher');
  const searcher = await srv.addAgent('searcher', 'agent');
  await srv.start();

  const tool = async (token: string, name: string, args: Record<string, unknown>) => {
    const { text, error } = await srv.call(token, name, args);
    if (error) throw new Error(text);
    return text;
  };
  const posted = (text: string) => Number(/^Posted m(\d+) /.exec(text)![1]);

  const thread: Record<string, number> = {};
  const skipped: { id: string; error: string }[] = [];
  const all = [...corpus.targets, ...corpus.distractors];
  // Targets and distractors interleaved, so ids carry no signal.
  all.sort((a: { id: string }, b: { id: string }) => ((Number(a.id.slice(1)) * 7919) % 241) - ((Number(b.id.slice(1)) * 7919) % 241) || a.id.localeCompare(b.id));
  for (const [i, t] of all.entries()) {
    try {
      const q = posted(await tool(agents[i % 8], 'post', { channel: t.channel || 'general', question: true, text: t.question }));
      thread[t.id] = q;
      if (t.answer) await tool(agents[(i + 3) % 8], 'post', { reply_to: `m${q}`, text: t.answer });
    } catch (err) {
      skipped.push({ id: t.id, error: (err as Error).message });
    }
  }
  // After everything else, so every target is older than all of them.
  for (const [i, n] of noise.entries()) {
    try {
      thread[n.id] = posted(await tool(agents[i % 8], 'post', { channel: n.channel, text: n.text }));
    } catch (err) {
      skipped.push({ id: n.id, error: (err as Error).message });
    }
  }
  const toId = Object.fromEntries(Object.entries(thread).map(([k, v]) => [v, k]));
  // The search tool lists threads as "1. m12 · ...", best first.
  const search = async (query: string | null) => {
    if (!query) return [];
    const { text, error } = await srv.call(searcher, 'search', { query, limit: 20 });
    if (error) return [];
    return [...text.matchAll(/^\d+\. m(\d+) · /gm)].map((m) => toId[Number(m[1])]);
  };
  const results = [];
  for (const q of queries) {
    results.push({ id: q.id, first: await search(q.first), retry: await search(q.retry) });
  }
  mkdirSync(join(here, 'out'), { recursive: true });
  writeFileSync(join(here, 'out', 'keyword.json'), JSON.stringify({ skipped, results }, null, 1));
  console.log(`seeded ${Object.keys(thread).length} threads (${skipped.length} skipped), ran ${results.length * 2} queries`);
  if (skipped.length) console.log('skipped:', skipped.slice(0, 5));
} finally {
  await srv.destroy();
}
