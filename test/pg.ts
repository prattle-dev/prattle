// Postgres for the black-box tests: one scratch cluster and one S3 stand-in per test run, a database and
// a bucket per server, and the helpers tests use for their own SQL.
//
// SQL IN TESTS. Every call is its own transaction and returns a promise.
//
//   srv.pg                           As prattle_owner over the server's whole database: service tables
//                                    (workspaces, flags, email_sends, ...) and every workspace's tenant rows.
//                                    Row-level security doesn't apply, so tenant queries filter on
//                                    workspace_id themselves, and an INSERT into a tenant table names
//                                    workspace_id.
//   srv.pg.workspace('acme')         One workspace's tenant tables (members, messages, meta, ...), by slug,
//                                    12-character public id or bigint id, as prattle_app with
//                                    app.workspace_id set, the way the server's own transactions run.
//                                    Queries see only that workspace's rows. INSERTs leave out
//                                    workspace_id, and id on the tables the schema numbers (members,
//                                    channels, messages, reactions, files, audit, email_codes); add
//                                    RETURNING id to get it.
//   srv.sql                          Self-hosted servers only: srv.pg.workspace() for their one
//                                    workspace.
//   await srv.pg.workspaceId('acme') The bigint workspaces.id, from a slug or public id.
//   await srv.objects('w/3/')        The keys in the server's bucket under a prefix (key w/<workspace_id>/<file_id>).
//
// Each of srv.pg, srv.pg.workspace(...) and srv.sql has:
//
//   await x.rows(sql, ...params)     Every row, as objects keyed by column name.
//   await x.row(sql, ...params)      The first row, or undefined.
//   await x.value(sql, ...params)    Its first column, or undefined.
//   await x.exec(sql, ...params)     The number of rows changed.
//
// - Parameters are $1, $2, .... With no parameters, exec runs several statements separated by `;`, in
//   one transaction. Don't write BEGIN or COMMIT.
// - bigint and numeric values, so every integer column, count(*) and sum(), read as JS numbers. A
//   comparison in a select list (revoked_at > 0 AS removed) reads as true or false.
// - Flags are bigint 0 and 1: pass 0 and 1, not true and false. Times are unix milliseconds.
// - Poll with an async condition: await until(async () => (await srv.pg.value(...)) === 1, 'what').
// - A service table's workspace_id is the bigint id: name a workspace by its public id or slug with
//   `= $1` and await srv.pg.workspaceId(id).
// - The login isn't a superuser, so foreign keys can't be switched off: delete children first.
// - An error names the statement that failed.
//
// THE RUN'S SERVICES. The first test file that needs a database starts one Postgres 17 cluster and one
// VersityGW (the S3 stand-in) for the whole `node --test` run: every test file runs in its own process,
// a child of the runner, so they share by the runner's pid. It applies the migrations to a template
// database as `migrate` would (PRATTLE_TEST_MIGRATIONS: steps of table=folder[:from-to], separated by
// spaces, folders relative to the repository; crates/core/migrations by default), or, with
// PRATTLE_TEST_MIGRATE_BIN, runs that binary's `migrate` on it, as scripts/ci/previous-release.ts does
// with a newer build than the tests'; then PRATTLE_TEST_TEMPLATE_SQL, if set. It leaves a watchdog process
// that stops both and deletes their folder as soon as the runner exits, however it exits. A script run
// outside the test runner (test/conformance.ts) gets its own pair, stopped when that script exits. Each
// server the harness starts gets a database copied from the template and a bucket, both named like
// t3f9a0c12d4, and connects as prattle_master, which isn't a superuser, so row-level security and
// grants apply as on a managed Postgres.
// Folders are under node_modules/.cache/prattle-test; a folder left by a killed watchdog is removed by
// the next run. Binaries: PRATTLE_TEST_PG_BIN (the folder with initdb and
// pg_ctl), else .work/v2-pg/*/bin in a folder above this repo, else PATH; VersityGW as test/s3.ts says.
import { execFile, execFileSync, spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import pg from 'pg';
import { findBinary, freePort, listKeys, S3_KEY, S3_REGION, S3_SECRET, startS3 } from './s3.ts';

const REPO = fileURLToPath(new URL('..', import.meta.url));
const CACHE = join(REPO, 'node_modules', '.cache', 'prattle-test');
const HERE = fileURLToPath(import.meta.url);
const TEMPLATE = 'tmpl';

export interface Services {
  dir: string;
  pgPort: number;
  s3Port: number;
  // Milliseconds spent on each step when this run started them.
  timings: Record<string, number>;
}

let pgDir = '';
export function pgBin(name: string): string {
  pgDir ||=
    process.env.PRATTLE_TEST_PG_BIN ||
    dirname(
      findBinary(
        (w) => {
          const base = join(w, 'v2-pg');
          return existsSync(base) ? readdirSync(base).map((d) => join(base, d, 'bin', 'initdb')).find((f) => existsSync(f)) : undefined;
        },
        'initdb',
        'PRATTLE_TEST_PG_BIN',
      ),
    );
  return join(pgDir, name);
}

const sleepSync = (ms: number) => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return (e as NodeJS.ErrnoException).code === 'EPERM';
  }
}

// What a pid is running now, so a reused pid is never killed.
function command(pid: number): string {
  try {
    return execFileSync('ps', ['-o', 'comm=', '-p', String(pid)], { encoding: 'utf8' }).trim();
  } catch {
    return '';
  }
}

const readPid = (file: string) => (existsSync(file) ? Number(readFileSync(file, 'utf8').split('\n')[0]) || 0 : 0);

// Stops a run's Postgres and S3 stand-in and deletes its folder. Synchronous, for the watchdog.
export function stopRun(dir: string): void {
  const data = join(dir, 'pg');
  if (existsSync(join(data, 'postmaster.pid'))) {
    try {
      execFileSync(pgBin('pg_ctl'), ['-D', data, '-m', 'immediate', '-w', '-t', '20', 'stop'], { stdio: 'ignore' });
    } catch {
      const pid = readPid(join(data, 'postmaster.pid'));
      if (pid && command(pid).includes('postgres')) process.kill(pid, 'SIGKILL');
    }
  }
  const s3 = readPid(join(dir, 's3.pid'));
  if (s3 && alive(s3) && command(s3).includes('versitygw')) {
    process.kill(s3, 'SIGKILL');
    for (let i = 0; i < 100 && alive(s3); i++) sleepSync(50);
  }
  rmSync(dir, { recursive: true, force: true });
}

// Removes runs whose owner and watchdog are both gone, so a killed watchdog leaks nothing past the next run.
export function sweep(): void {
  if (!existsSync(CACHE)) return;
  for (const name of readdirSync(CACHE)) {
    const m = /^run-(\d+)-/.exec(name);
    if (!m) continue;
    const dir = join(CACHE, name);
    if (alive(Number(m[1])) || alive(readPid(join(dir, 'watchdog.pid')))) continue;
    try {
      stopRun(dir);
    } catch {}
  }
}

// The run this process belongs to: its parent's when the test runner started it, else its own.
function owner(): number {
  return process.env.NODE_TEST_CONTEXT && process.ppid > 1 ? process.ppid : process.pid;
}

// The folder for the run `pid` owns: its pid plus its start time, so a reused pid never picks up an
// old run's folder. sweep() finds these by name.
export function runFolder(pid: number): string {
  mkdirSync(CACHE, { recursive: true });
  const started = execFileSync('ps', ['-o', 'lstart=', '-p', String(pid)], { encoding: 'utf8' }).trim();
  return join(CACHE, `run-${pid}-${started.replace(/\W+/g, '')}`);
}

// Starts the watchdog that stops the services in `dir` and deletes it once `owner` exits, however it exits.
export function watch(owner: number, dir: string): void {
  const dog = spawn(process.execPath, ['--no-warnings', HERE, '--watchdog', String(owner), dir], { detached: true, stdio: 'ignore' });
  dog.unref();
  writeFileSync(join(dir, 'watchdog.pid'), String(dog.pid));
}

let shared: Promise<Services> | null = null;

// The run's Postgres and S3 stand-in, starting them if this is the first process to ask.
export function services(): Promise<Services> {
  shared ??= joinRun(owner());
  return shared;
}

async function joinRun(pid: number): Promise<Services> {
  const dir = runFolder(pid);
  try {
    mkdirSync(dir);
  } catch (e) {
    if ((e as NodeJS.ErrnoException).code !== 'EEXIST') throw e;
    return waitFor(dir);
  }
  sweep();
  writeFileSync(join(dir, 'starter.pid'), String(process.pid));
  // The watchdog first, so even a start that fails halfway is cleaned up.
  watch(pid, dir);
  try {
    const services = await startRun(dir);
    writeFileSync(join(dir, 'ready.tmp'), JSON.stringify(services));
    renameSync(join(dir, 'ready.tmp'), join(dir, 'ready.json'));
    return services;
  } catch (e) {
    writeFileSync(join(dir, 'failed.txt'), String((e as Error).stack ?? e));
    throw e;
  }
}

async function waitFor(dir: string): Promise<Services> {
  const deadline = Date.now() + 120_000;
  for (;;) {
    if (existsSync(join(dir, 'ready.json'))) return JSON.parse(readFileSync(join(dir, 'ready.json'), 'utf8'));
    if (existsSync(join(dir, 'failed.txt'))) throw new Error(`The test database didn't start:\n${readFileSync(join(dir, 'failed.txt'), 'utf8')}`);
    const starter = readPid(join(dir, 'starter.pid'));
    // Read ready.json once more: the starter may have written it and exited since the first check.
    if (starter && !alive(starter) && !existsSync(join(dir, 'ready.json'))) throw new Error(`The process starting the test database (${starter}) exited first; see ${dir}`);
    if (Date.now() > deadline) throw new Error(`The test database didn't start within 120 s; see ${dir}`);
    await new Promise((r) => setTimeout(r, 50));
  }
}

function client(port: number, user: string, database: string): pg.Client {
  return new pg.Client({ host: '127.0.0.1', port, user, database, ssl: false });
}

const run = promisify(execFile);

// Starts a scratch Postgres in dir/pg on a free port and returns the port: initdb, then `init` (which
// can add files such as a TLS certificate to the data folder), then pg_ctl with `settings` added as -c
// options. Logged in as postgres with no password; stopRun(dir) stops it.
export async function startPostgres(dir: string, settings: string[] = [], init: (data: string) => void = () => {}): Promise<number> {
  const data = join(dir, 'pg');
  await run(pgBin('initdb'), ['-D', data, '--auth=trust', '--username=postgres', '--encoding=UTF8', '--locale=en_US.UTF-8', '--no-sync', '--no-instructions']);
  init(data);
  for (let attempt = 1; ; attempt++) {
    const port = await freePort();
    // TCP only: a Unix socket's path can't be longer than 103 bytes on macOS. fsync and friends are off
    // because the data is thrown away; they don't change what queries do.
    const opts = [`-p ${port} -c listen_addresses=127.0.0.1 -c unix_socket_directories='' -c max_connections=1000 -c fsync=off -c synchronous_commit=off -c full_page_writes=off`, ...settings.map((s) => `-c ${s}`)].join(' ');
    try {
      await run(pgBin('pg_ctl'), ['-D', data, '-l', join(dir, 'pg.log'), '-o', opts, '-w', '-t', '60', 'start']);
      return port;
    } catch (e) {
      // Another process can take the port between choosing it and Postgres binding it.
      if (attempt >= 5) throw new Error(`Postgres didn't start; see ${join(dir, 'pg.log')}`, { cause: e });
    }
  }
}

async function startRun(dir: string): Promise<Services> {
  const timings: Record<string, number> = {};
  let at = Date.now();
  const step = (name: string) => {
    timings[name] = Date.now() - at;
    at = Date.now();
  };
  // The S3 stand-in starts meanwhile; it doesn't depend on Postgres.
  const s3 = startS3(dir);
  s3.catch(() => {});
  const pgPort = await startPostgres(dir);
  step('postgres');
  const su = client(pgPort, 'postgres', 'postgres');
  await su.connect();
  try {
    // Like RDS's master user: not a superuser, so row-level security and grants apply. RDS's rds_superuser
    // may end other logins' sessions.
    await su.query('CREATE ROLE prattle_master LOGIN NOSUPERUSER CREATEROLE CREATEDB');
    await su.query('GRANT pg_signal_backend TO prattle_master');
    await su.query(`CREATE DATABASE ${TEMPLATE} OWNER prattle_master`);
    const master = client(pgPort, 'prattle_master', TEMPLATE);
    await master.connect();
    const migrateBin = process.env.PRATTLE_TEST_MIGRATE_BIN;
    try {
      if (migrateBin) {
        const url = `postgres://prattle_master@127.0.0.1:${pgPort}/${TEMPLATE}?sslmode=disable`;
        try {
          await run(migrateBin, ['migrate'], { cwd: dir, env: { PATH: process.env.PATH ?? '', PRATTLE_DATABASE_URL: url } });
        } catch (e) {
          throw new Error(`${migrateBin} migrate failed: ${(e as { stderr?: string }).stderr || (e as Error).message}`, { cause: e });
        }
      } else {
        // Recorded as migrate records them (db.rs), so a server's migrate at start applies nothing again.
        const steps = (process.env.PRATTLE_TEST_MIGRATIONS ?? 'schema_migrations=crates/core/migrations').split(/\s+/).filter(Boolean);
        const tables = new Set<string>();
        for (const step of steps) {
          const [, table, folder, from, to] = /^(\w+)=([^:]+)(?::(\d*)-(\d*))?$/.exec(step) ?? [];
          if (!table) throw new Error(`PRATTLE_TEST_MIGRATIONS: ${step} isn't table=folder[:from-to]`);
          const version = (f: string) => Number(/\d+/.exec(f)![0]);
          const files = readdirSync(join(REPO, folder))
            .filter((f) => /^V\d+__.*\.sql$/.test(f))
            .filter((f) => version(f) >= Number(from || 0) && version(f) <= Number(to || Infinity))
            .sort((a, b) => version(a) - version(b));
          if (files.length === 0) continue;
          await master.query(`CREATE TABLE IF NOT EXISTS ${table} (version bigint PRIMARY KEY, name text NOT NULL, sha256 text NOT NULL, applied_at bigint NOT NULL)`);
          tables.add(table);
          for (const file of files) {
            const sql = readFileSync(join(REPO, folder, file));
            try {
              await master.query(`BEGIN;\n${sql.toString('utf8')}\n;COMMIT;`);
            } catch (e) {
              throw new Error(`${file} failed: ${(e as Error).message}`, { cause: e });
            }
            await master.query(`INSERT INTO ${table} VALUES ($1, $2, $3, $4)`, [version(file), file, createHash('sha256').update(sql).digest('hex'), Date.now()]);
          }
        }
        for (const table of tables) await master.query(`GRANT SELECT ON ${table} TO prattle_owner`);
      }
      if (process.env.PRATTLE_TEST_TEMPLATE_SQL) await master.query(process.env.PRATTLE_TEST_TEMPLATE_SQL);
    } finally {
      await master.end();
    }
    // Nothing may connect to the template, or copying it fails.
    await su.query(`ALTER DATABASE ${TEMPLATE} ALLOW_CONNECTIONS false`);
  } finally {
    await su.end();
  }
  step('template');
  const { port: s3Port } = await s3;
  step('s3_wait');
  return { dir, pgPort, s3Port, timings };
}

// A new name for a server's database and bucket.
export function newName(): string {
  return `t${randomBytes(5).toString('hex')}`;
}

// The superuser creates and drops the servers' databases. DROP DATABASE ... WITH (FORCE) ends every other
// connection first, and prattle_master may not end an autovacuum worker's, which has no role, so as
// prattle_master the drop fails whenever a worker is in the database.
let admin: pg.Pool | null = null;
async function adminPool(): Promise<pg.Pool> {
  const s = await services();
  if (!admin) {
    admin = new pg.Pool({ host: '127.0.0.1', port: s.pgPort, user: 'postgres', database: 'postgres', ssl: false, max: 2, idleTimeoutMillis: 1000, allowExitOnIdle: true });
    admin.on('error', () => {});
  }
  return admin;
}

// Creates the database and bucket `name` and returns the settings a server needs to use them, as `login`.
export async function provision(name: string, login?: string): Promise<Record<string, string>> {
  await (await adminPool()).query(`CREATE DATABASE ${name} TEMPLATE ${TEMPLATE} OWNER prattle_master`);
  // A folder in VersityGW's root is a bucket.
  mkdirSync(join((await services()).dir, 's3', name));
  return settings(name, login);
}

// Takes database `name` away, refusing new connections and ending the ones it has, as a failover does,
// or lets it back. As the superuser from another database, since no database can refuse its own.
export async function databaseAway(name: string, away: boolean): Promise<void> {
  const admin = await adminPool();
  await admin.query(`ALTER DATABASE ${name} ALLOW_CONNECTIONS ${!away}`);
  if (away) await admin.query('SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1', [name]);
}

// The settings for a server to use the database and bucket `name`, already provisioned, as `login`: a
// self-hosted server migrates at start, so it needs prattle_master.
export async function settings(name: string, login = 'prattle_master'): Promise<Record<string, string>> {
  const s = await services();
  return {
    // The scratch cluster has no TLS; on AWS the binary connects to RDS with it.
    PRATTLE_DATABASE_URL: `postgres://${login}@127.0.0.1:${s.pgPort}/${name}?sslmode=disable`,
    // Many servers share one cluster during a run; four connections each is plenty for a test.
    PRATTLE_DATABASE_POOL: '4',
    PRATTLE_S3_BUCKET: name,
    PRATTLE_S3_ENDPOINT: `http://127.0.0.1:${s.s3Port}`,
    AWS_REGION: S3_REGION,
    AWS_ACCESS_KEY_ID: S3_KEY,
    AWS_SECRET_ACCESS_KEY: S3_SECRET,
    // So an AWS client never waits on EC2's metadata service for credentials.
    AWS_EC2_METADATA_DISABLED: 'true',
  };
}

// Drops a server's database, ending any connection still open to it. Its bucket goes with the run.
export async function dropDatabase(name: string): Promise<void> {
  await (await adminPool()).query(`DROP DATABASE IF EXISTS ${name} WITH (FORCE)`);
}

// The keys under a prefix in a server's bucket.
export async function objects(bucket: string, prefix = ''): Promise<string[]> {
  return listKeys(`http://127.0.0.1:${(await services()).s3Port}`, bucket, prefix);
}

// Every integer in V1 is bigint, which pg returns as a string, as it does numeric (sum() of a bigint).
const NUMBERS = new Set([20, 1700]);
const types = { getTypeParser: ((oid: number, format?: 'text' | 'binary') => (NUMBERS.has(oid) ? (v: string) => Number(v) : pg.types.getTypeParser(oid, format))) as typeof pg.types.getTypeParser };

export type Param = string | number | bigint | boolean | null | Buffer | readonly (string | number)[];
export type Row = Record<string, any>;

// SQL against one database: as prattle_owner, or as one workspace (see the top of this file).
export class Sql {
  database: string;
  #ready: () => Promise<unknown>;
  #pool: { p: pg.Pool | null };
  // undefined: the owner over the whole database; null: the only workspace; else a slug, public id or id.
  #which: string | number | null | undefined;
  #id: number | null = null;
  #scopes: Map<string | number | null, Sql>;

  // `ready` runs before the first query (the harness creates the database there).
  constructor(database: string, ready: () => Promise<unknown> = async () => {}) {
    this.database = database;
    this.#ready = ready;
    this.#pool = { p: null };
    this.#scopes = new Map();
  }

  // The same database as one workspace: by slug, public id or bigint id; none means the only one.
  workspace(which: string | number | null = null): Sql {
    let s = this.#scopes.get(which);
    if (!s) {
      s = new Sql(this.database, this.#ready);
      s.#pool = this.#pool;
      s.#scopes = this.#scopes;
      s.#which = which;
      this.#scopes.set(which, s);
    }
    return s;
  }

  async workspaceId(which: string | number | null = null): Promise<number> {
    if (typeof which === 'number') return which;
    const owner = this.#which === undefined ? this : this.#root();
    const rows = which === null ? await owner.rows('SELECT id FROM workspaces ORDER BY id') : await owner.rows('SELECT id FROM workspaces WHERE slug = $1 OR public_id = $1', which);
    if (rows.length !== 1) throw new Error(which === null ? `Database ${this.database} has ${rows.length} workspaces, not 1; name one.` : `No workspace ${which} in database ${this.database}.`);
    return rows[0].id;
  }

  #root(): Sql {
    const r = new Sql(this.database, this.#ready);
    r.#pool = this.#pool;
    r.#scopes = this.#scopes;
    return r;
  }

  async #connect(): Promise<pg.PoolClient> {
    if (!this.#pool.p) {
      await this.#ready();
      const s = await services();
      const p = new pg.Pool({ host: '127.0.0.1', port: s.pgPort, user: 'prattle_master', database: this.database, ssl: false, max: 4, idleTimeoutMillis: 1000, allowExitOnIdle: true, types });
      // An idle connection ended by the drop at destroy() or the run's end isn't a test failure.
      p.on('error', () => {});
      // Two first queries at once: keep one pool.
      if (this.#pool.p) void p.end();
      else this.#pool.p = p;
    }
    return this.#pool.p!.connect();
  }

  async #run(sql: string, params: Param[]): Promise<pg.QueryResult[]> {
    if (this.#which !== undefined && this.#id === null) this.#id = await this.workspaceId(this.#which);
    const c = await this.#connect();
    try {
      await c.query(this.#which === undefined ? 'BEGIN; SET LOCAL ROLE prattle_owner' : `BEGIN; SET LOCAL ROLE prattle_app; SELECT set_config('app.workspace_id', '${this.#id}', true)`);
      const res: pg.QueryResult | pg.QueryResult[] = params.length ? await c.query(sql, params as unknown[]) : await c.query(sql);
      await c.query('COMMIT');
      return Array.isArray(res) ? res : [res];
    } catch (e) {
      await c.query('ROLLBACK').catch(() => {});
      throw new Error(`${(e as Error).message}\n    in: ${sql}`, { cause: e });
    } finally {
      c.release();
    }
  }

  async rows<T = Row>(sql: string, ...params: Param[]): Promise<T[]> {
    return (await this.#run(sql, params)).at(-1)!.rows as T[];
  }

  async row<T = Row>(sql: string, ...params: Param[]): Promise<T | undefined> {
    return (await this.rows<T>(sql, ...params))[0];
  }

  async value<T = any>(sql: string, ...params: Param[]): Promise<T | undefined> {
    const r = await this.row<Row>(sql, ...params);
    return r === undefined ? undefined : (Object.values(r)[0] as T);
  }

  async exec(sql: string, ...params: Param[]): Promise<number> {
    return (await this.#run(sql, params)).reduce((n, r) => n + (r.rowCount ?? 0), 0);
  }

  // Ends this database's connections (every scope shares them).
  async close(): Promise<void> {
    const p = this.#pool.p;
    this.#pool.p = null;
    await p?.end();
  }
}

// The watchdog: `node test/pg.ts --watchdog <owner pid> <run folder>` waits for the owner to exit, then stops the run.
if (process.argv[2] === '--watchdog' && process.argv[1] && realpathSync(process.argv[1]) === realpathSync(HERE)) {
  const [pid, dir] = [Number(process.argv[3]), process.argv[4]];
  const timer = setInterval(() => {
    if (alive(pid)) return;
    clearInterval(timer);
    stopRun(dir);
  }, 200);
}
