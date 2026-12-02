// The harness's Postgres and S3 stand-in (test/pg.ts): a database and bucket per server copied from the
// template, SQL as the owner and as one workspace, and one cluster per run that's gone, processes and
// folder, however the run ends.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, readdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import pg from 'pg';
import { PrattleServer, until } from './harness.ts';
import { services, sweep } from './pg.ts';

const PG_TS = new URL('./pg.ts', import.meta.url).href;

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

test("destroy drops a server's database while a connection prattle_master can't end is open, as an autovacuum worker's is", async () => {
  const srv = new PrattleServer();
  await srv.pg.exec('SELECT 1');
  const { pgPort } = await services();
  const as = (user: string, database: string) => new pg.Client({ host: '127.0.0.1', port: pgPort, user, database, ssl: false });
  const master = as('prattle_master', 'postgres');
  await master.connect();
  const role = `r${srv.database}`;
  await master.query(`CREATE ROLE ${role} LOGIN`);
  const held = as(role, srv.database);
  held.on('error', () => {});
  try {
    await held.connect();
    await srv.destroy();
    assert.equal((await master.query('SELECT count(*)::int AS n FROM pg_database WHERE datname = $1', [srv.database])).rows[0].n, 0);
  } finally {
    await held.end();
    await master.query(`DROP ROLE ${role}`);
    await master.end();
  }
});

// A process that starts (or joins) the services, makes a database, prints what's running, then ends as MODE says.
const CHILD = `
import { readFileSync } from 'node:fs';
import { newName, provision, services } from '${PG_TS}';
const s = await services();
const db = newName();
await provision(db);
const pid = (f) => Number(readFileSync(s.dir + '/' + f, 'utf8').split('\\n')[0]);
console.log(JSON.stringify({ dir: s.dir, pgPort: s.pgPort, s3Port: s.s3Port, pg: pid('pg/postmaster.pid'), s3: pid('s3.pid'), watchdog: pid('watchdog.pid'), db }));
if (process.env.MODE === 'throw') throw new Error('test failure');
if (process.env.MODE === 'wait') setInterval(() => {}, 1000);
`;

// Three test files under one runner: the runner's children, as node --test starts them.
const RUNNER = `
import { spawn } from 'node:child_process';
const outs = await Promise.all([1, 2, 3].map(() => new Promise((resolve) => {
  const p = spawn(process.execPath, ['--no-warnings', '--input-type=module', '-e', process.env.CHILD], { env: { ...process.env, NODE_TEST_CONTEXT: 'child-v8' }, stdio: ['ignore', 'pipe', 'inherit'] });
  let out = '';
  p.stdout.on('data', (c) => (out += c));
  p.on('exit', () => resolve(out));
})));
console.log(JSON.stringify(outs.map((o) => JSON.parse(o))));
`;

interface Running {
  dir: string;
  pgPort: number;
  s3Port: number;
  pg: number;
  s3: number;
  watchdog: number;
  db: string;
}

// Runs code in a new node process outside any test run, resolving with its first line of output.
function launch(code: string, env: Record<string, string> = {}): { proc: ReturnType<typeof spawn>; line: Promise<any> } {
  const base = { ...process.env };
  delete base.NODE_TEST_CONTEXT;
  const proc = spawn(process.execPath, ['--no-warnings', '--input-type=module', '-e', code], { env: { ...base, CHILD, ...env }, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  let err = '';
  proc.stderr!.on('data', (c) => (err += c));
  const line = new Promise((resolve, reject) => {
    proc.stdout!.on('data', (c) => {
      out += c;
      if (out.includes('\n')) resolve(JSON.parse(out.split('\n')[0]));
    });
    proc.on('exit', () => reject(new Error(`exited before printing: ${err}`)));
  });
  return { proc, line };
}

const gone = (r: Running) => until(() => !existsSync(r.dir) && !alive(r.pg) && !alive(r.s3) && !alive(r.watchdog), `${r.dir} and its processes to be gone`, 15_000);

test('one Postgres and S3 stand-in per run, stopped with their folder however the run ends', async () => {
  // Every test file of a run shares one cluster, and it's gone once the runner exits.
  const runner = launch(RUNNER);
  const three = (await runner.line) as Running[];
  assert.equal(new Set(three.map((r) => r.dir)).size, 1, 'one folder');
  assert.equal(new Set(three.map((r) => `${r.pgPort} ${r.s3Port} ${r.pg} ${r.s3}`)).size, 1, 'one Postgres and one S3 stand-in');
  await gone(three[0]);

  // A script outside a test run gets its own, stopped when it ends normally, is killed or throws.
  const ways: [string, (p: ReturnType<typeof spawn>) => void][] = [
    ['exit', () => {}],
    ['wait', (p) => p.kill('SIGKILL')],
    ['wait', (p) => p.kill('SIGTERM')],
    ['throw', () => {}],
  ];
  await Promise.all(
    ways.map(async ([mode, end]) => {
      const { proc, line } = launch(CHILD, { MODE: mode });
      const r = (await line) as Running;
      assert.ok(alive(r.pg) && alive(r.s3) && existsSync(r.dir), `${mode}: running`);
      end(proc);
      await gone(r);
    }),
  );

  // With its watchdog killed too, the next run's sweep stops what's left.
  const { proc, line } = launch(CHILD, { MODE: 'wait' });
  const r = (await line) as Running;
  process.kill(r.watchdog, 'SIGKILL');
  proc.kill('SIGKILL');
  await until(() => !alive(r.watchdog) && (proc.exitCode !== null || proc.signalCode !== null), 'both killed');
  assert.ok(alive(r.pg) && alive(r.s3) && existsSync(r.dir), 'left running');
  sweep();
  await gone(r);
});

test('PRATTLE_TEST_MIGRATE_BIN migrates the template with that binary instead of applying the files', async () => {
  const root = fileURLToPath(new URL('..', import.meta.url));
  const [bin] = process.env.SERVER_CMD?.split(' ').filter(Boolean) ?? ['target/release/prattle-server'];
  const { proc, line } = launch(CHILD, { MODE: 'wait', PRATTLE_TEST_MIGRATE_BIN: resolve(root, bin) });
  const r = (await line) as Running;
  const c = new pg.Client({ host: '127.0.0.1', port: r.pgPort, user: 'prattle_master', database: r.db, ssl: false });
  await c.connect();
  try {
    const files = readdirSync(resolve(root, 'crates/core/migrations')).filter((f) => /^V\d+__.*\.sql$/.test(f));
    const applied = (await c.query('SELECT name FROM schema_migrations ORDER BY version')).rows.map((row) => row.name);
    assert.deepEqual(applied.toSorted(), files.toSorted());
  } finally {
    await c.end();
    proc.kill('SIGKILL');
  }
  await gone(r);
});
