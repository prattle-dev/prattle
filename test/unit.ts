// Runs the server's unit tests, including those that need Postgres: db.rs's facade tests skip themselves
// (and say so) without PRATTLE_TEST_DATABASE_URL.
// Starts a scratch Postgres 17 with TLS on, its certificate signed by a throwaway CA (plus a second CA
// that signed nothing), runs `cargo test --profile fast` in PRATTLE_UNIT_DIR (this workspace by default) with the three test variables set
// and this script's arguments passed through, then stops the cluster and deletes its folder, also when
// cargo fails or this script is killed (test/pg.ts's watchdog).
//
//   npm run test:unit                      every unit test
//   npm run test:unit -- db::              only tests whose names contain db::
//   npm run test:unit -- -- --nocapture    arguments after a second -- go to the test binary
//
// Needs `npm ci` (for pg), openssl, cargo on PATH, and Postgres 17 as test/pg.ts finds it (on another
// machine, eval "$(scripts/test-tools.sh fetch ~/.cache/prattle-test-tools)" first).
// CARGO_TARGET_DIR is honored.
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import { chmodSync, copyFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import pg from 'pg';
import { runFolder, startPostgres, stopRun, sweep, watch } from './pg.ts';

const SERVER = fileURLToPath(new URL(process.env.PRATTLE_UNIT_DIR ?? '..', import.meta.url));
const dir = runFolder(process.pid);
mkdirSync(dir);
sweep();
watch(process.pid, dir);
let cargo: ChildProcess | null = null;
for (const signal of ['SIGINT', 'SIGTERM'] as const) process.on(signal, () => (cargo ? cargo.kill(signal) : process.exit(1)));
let code = 1;
try {
  const tls = join(dir, 'tls');
  mkdirSync(tls);
  const openssl = (...args: string[]) => execFileSync('openssl', args, { cwd: tls, stdio: 'pipe' });
  for (const [name, cn] of [['ca', 'Prattle unit test CA'], ['other', 'Prattle unit test other CA']]) {
    openssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', `${name}.key`, '-out', `${name}.pem`, '-days', '2', '-subj', `/CN=${cn}`);
  }
  openssl('req', '-newkey', 'rsa:2048', '-nodes', '-keyout', 'server.key', '-out', 'server.csr', '-subj', '/CN=localhost');
  writeFileSync(join(tls, 'ext.cnf'), 'subjectAltName=DNS:localhost,IP:127.0.0.1\n');
  openssl('x509', '-req', '-in', 'server.csr', '-CA', 'ca.pem', '-CAkey', 'ca.key', '-CAcreateserial', '-out', 'server.crt', '-days', '2', '-extfile', 'ext.cnf');
  const port = await startPostgres(dir, ['ssl=on'], (data) => {
    for (const f of ['server.crt', 'server.key']) copyFileSync(join(tls, f), join(data, f));
    chmodSync(join(data, 'server.key'), 0o600);
  });
  const su = new pg.Client({ host: '127.0.0.1', port, user: 'postgres', database: 'postgres', ssl: false });
  await su.connect();
  // The login the server uses on RDS isn't a superuser, so row-level security and grants apply.
  await su.query('CREATE ROLE prattle_master LOGIN NOSUPERUSER CREATEROLE CREATEDB');
  await su.query('CREATE DATABASE prattle OWNER prattle_master');
  await su.end();
  const env = {
    ...process.env,
    // Plain TCP for most tests; the TLS test switches to sslmode=prefer and checks the certificate.
    PRATTLE_TEST_DATABASE_URL: `postgres://prattle_master@127.0.0.1:${port}/prattle?sslmode=disable`,
    PRATTLE_TEST_SSLROOTCERT: join(tls, 'ca.pem'),
    PRATTLE_TEST_OTHER_CA: join(tls, 'other.pem'),
  };
  const proc = spawn('cargo', ['test', '--profile', 'fast', ...process.argv.slice(2)], { cwd: SERVER, env, stdio: 'inherit' });
  cargo = proc;
  code = await new Promise<number>((resolve) => {
    proc.on('exit', (c) => resolve(c ?? 1));
    proc.on('error', (e) => {
      console.error(`Couldn't run cargo: ${e.message}`);
      resolve(1);
    });
  });
} finally {
  stopRun(dir);
}
process.exitCode = code;
