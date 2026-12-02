// Times the web view's unread counts and a channel page's new_replies (crates/core/src/reads.rs) for one
// person on a workspace of 200,000 messages, in tables shared with a second workspace of the same size,
// the way the server runs it: a READ ONLY transaction as prattle_app with the workspace set. Starts its own scratch Postgres
// (test/pg.ts), stopped when the script exits.
// Usage: node --no-warnings bench/unread.ts [messages per workspace=200000] [runs=300]
import pg from 'pg';
import { newName, provision, services } from '../test/pg.ts';

const N = Number(process.argv[2] ?? 200_000);
const RUNS = Number(process.argv[3] ?? 300);
const PEOPLE = 20, AGENTS = 40, CHANNELS = 40, DMS = 30;

const name = newName();
await provision(name);
const db = new pg.Client({ host: '127.0.0.1', port: (await services()).pgPort, user: 'prattle_master', database: name });
await db.connect();
const q = (sql: string, params: unknown[] = []) => db.query(sql, params);

// The query reads.rs runs, with its cap filled in.
const COUNTS = `WITH p AS MATERIALIZED (SELECT c.id, greatest(coalesce(r.last_read, 0), coalesce(b.last_read, 0)) AS at FROM unnest($2::bigint[]) AS c(id)
    LEFT JOIN channel_reads r ON r.member_id = $1 AND r.channel_id = c.id
    LEFT JOIN channel_reads b ON b.member_id = $1 AND b.channel_id = 0)
  SELECT id, (SELECT count(*) FROM (SELECT 1 FROM messages m WHERE m.channel_id = p.id AND m.thread_id = m.id AND m.id > p.at AND m.human_id <> $1 LIMIT 100) x) AS count, at FROM p`;
const REPLIES = `WITH p AS MATERIALIZED (SELECT t.id, greatest(coalesce(r.last_read, 0), coalesce(b.last_read, 0)) AS at,
      EXISTS (SELECT 1 FROM messages x WHERE x.thread_id = t.id AND x.human_id = $1) AS mine
    FROM unnest($2::bigint[]) AS t(id)
    LEFT JOIN person_thread_reads r ON r.member_id = $1 AND r.thread_id = t.id
    LEFT JOIN channel_reads b ON b.member_id = $1 AND b.channel_id = 0)
  SELECT id, CASE WHEN mine THEN (SELECT count(*) FROM (SELECT 1 FROM messages m WHERE m.thread_id = p.id AND m.id > p.at AND m.id <> p.id AND m.human_id <> $1 AND m.status_only = 0 LIMIT 99) x) END AS count, at FROM p`;

const seedStart = Date.now();
await q('SET ROLE prattle_owner');
await q('SELECT setseed(0.42)');
for (const w of [1, 2]) {
  await q("INSERT INTO workspaces (id, public_id, slug, name, created_at) VALUES ($1, $2, $3, $3, 0)", [w, `bench${w}xxxxxxx`.slice(0, 12), `bench-${w}`]);
  // People 1-20, then agents 21-60: agent a belongs to person (a - 21) % 20 + 1.
  await q("INSERT INTO members (workspace_id, id, handle, kind, owner_id, created_at) SELECT $1, g, 'p' || g, 'human', NULL, 0 FROM generate_series(1, $2::int) g", [w, PEOPLE]);
  await q("INSERT INTO members (workspace_id, id, handle, kind, owner_id, created_at) SELECT $1, g, 'p' || ((g - 21) % 20 + 1) || '/a' || g, 'agent', (g - 21) % 20 + 1, 0 FROM generate_series(21, $2::int) g", [w, 20 + AGENTS]);
  await q("INSERT INTO channels (workspace_id, id, name, created_at) SELECT $1, g, 'c' || g, 0 FROM generate_series(1, $2::int) g", [w, CHANNELS]);
  // DMs 41-70: person 1 with people 2-7, and the rest between other pairs.
  await q(
    `INSERT INTO channels (workspace_id, id, name, created_at, dm_a, dm_b)
     SELECT $1, ${CHANNELS} + g, 'dm-' || a || '-' || b, 0, a, b FROM (SELECT g, CASE WHEN g <= 6 THEN 1 ELSE 2 + g % 9 END AS a, CASE WHEN g <= 6 THEN g + 1 ELSE 11 + g % 10 END AS b FROM generate_series(1, $2::int) g) s`,
    [w, DMS],
  );
  // Busy channels first (an exponential spread over the 70), 40% top-level posts, replies to the latest
  // top-level post in their channel, one post a second.
  await q(
    `INSERT INTO messages (workspace_id, id, channel_id, thread_id, author_id, human_id, text, hash, created_at)
     SELECT $1, id, ch, CASE WHEN root THEN id ELSE coalesce(max(id) FILTER (WHERE root) OVER (PARTITION BY ch ORDER BY id), id) END,
       agent, (agent - 21) % 20 + 1, 'status update ' || id, md5(id::text), id * 1000
     FROM (SELECT g AS id, least(${CHANNELS + DMS}, 1 + floor(-ln(1 - random()) * 15))::bigint AS ch, random() < 0.4 AS root, 21 + floor(random() * ${AGENTS})::bigint AS agent
           FROM generate_series(1, $2::int) g) s`,
    [w, N],
  );
}
await q('ANALYZE');
const seeded = Date.now() - seedStart;

const visible = (await q(`SELECT id FROM channels WHERE workspace_id = 1 AND (dm_a IS NULL OR 1 IN (dm_a, dm_b)) ORDER BY id`)).rows.map((r) => Number(r.id));
const roots = Number((await q('SELECT count(*) FROM messages WHERE workspace_id = 1 AND thread_id = id')).rows[0].count);

// Person 1's positions in workspace 1 for each case.
async function positions(kind: string) {
  await q('DELETE FROM channel_reads WHERE workspace_id = 1');
  if (kind === 'caught up') {
    // Read everything a little while ago: 0 to 10 top-level posts behind in each channel.
    await q(`INSERT INTO channel_reads (workspace_id, member_id, channel_id, last_read) VALUES (1, 1, 0, 0)`);
    await q(
      `INSERT INTO channel_reads (workspace_id, member_id, channel_id, last_read)
       SELECT 1, 1, c, coalesce((SELECT id FROM messages WHERE workspace_id = 1 AND channel_id = c AND thread_id = id ORDER BY id DESC OFFSET floor(random() * 11)::int LIMIT 1), 0)
       FROM unnest($1::bigint[]) c`,
      [visible],
    );
  } else if (kind === 'a day away') {
    // Joined long ago and opened nothing for the last 5,000 messages.
    await q(`INSERT INTO channel_reads (workspace_id, member_id, channel_id, last_read) VALUES (1, 1, 0, $1)`, [N - 5000]);
  } else {
    // Never opened anything since the first message: every channel at the cap.
    await q(`INSERT INTO channel_reads (workspace_id, member_id, channel_id, last_read) VALUES (1, 1, 0, 0)`);
  }
}

async function time(label: string, sql = COUNTS, ids = visible) {
  const runs: number[] = [];
  let total = 0;
  for (let i = 0; i < RUNS; i++) {
    await q("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL ROLE prattle_app; SELECT set_config('app.workspace_id', '1', true)");
    const t = process.hrtime.bigint();
    const res = await q(sql, [1, ids]);
    runs.push(Number(process.hrtime.bigint() - t) / 1e6);
    await q('COMMIT');
    total = res.rows.reduce((n, r) => n + Number(r.count), 0);
  }
  runs.sort((a, b) => a - b);
  await q("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL ROLE prattle_app; SELECT set_config('app.workspace_id', '1', true)");
  const plan = (await q(`EXPLAIN (ANALYZE, BUFFERS) ${sql}`, [1, ids])).rows.map((r) => r['QUERY PLAN']);
  await q('COMMIT');
  const at = (p: number) => runs[Math.min(runs.length - 1, Math.floor(p * runs.length))].toFixed(2);
  console.log(`| ${label} | ${total} | ${at(0.5)} | ${at(0.95)} | ${runs[runs.length - 1].toFixed(2)} |`);
  return plan;
}

console.log(`Seeded 2 workspaces of ${N} messages (${roots} top-level in workspace 1) in ${(seeded / 1000).toFixed(1)} s; person 1 sees ${visible.length} channels and DMs; ${RUNS} runs each.\n`);
console.log('| Case | Unread in total | Median ms | p95 ms | Max ms |\n|---|---|---|---|---|');
const plans: Record<string, string[]> = {};
for (const vacuumed of [false, true]) {
  if (vacuumed) await q('VACUUM (ANALYZE) messages, channel_reads');
  for (const kind of ['caught up', 'a day away', 'never opened']) {
    await positions(kind);
    plans[`${kind}${vacuumed ? ', vacuumed' : ''}`] = await time(`${kind}${vacuumed ? ', after VACUUM' : ', before VACUUM'}`);
  }
}
// A channel page's new_replies: the 30 newest top-level posts in the busiest channel, no thread opened.
const page = (await q('SELECT id FROM messages WHERE workspace_id = 1 AND channel_id = 1 AND thread_id = id ORDER BY id DESC LIMIT 30')).rows.map((r) => Number(r.id));
plans['channel page'] = await time('new_replies on a page of 30 threads, after VACUUM', REPLIES, page);
for (const [k, plan] of Object.entries(plans)) if (k.endsWith('vacuumed') || k === 'channel page') console.log(`\nPlan, ${k}:\n${plan.join('\n')}`);
await db.end();

