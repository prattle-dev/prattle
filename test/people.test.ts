// People's records: erase acts on one person and never on a current member by handle, rotate gives a
// person a new sign-in link and an agent a new token, the audit log
// labels every action, handles starting with former- are kept for removed people, export runs the retention sweep first, and a reserve of each month's
// sign-in emails is kept for members. Also: a write waits out the workspace's write lock.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { PrattleServer, until } from './harness.ts';

import type { Sql } from './pg.ts';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
const DAY = 86_400_000;
const n = async (db: Sql, sql: string, ...p: (string | number)[]) => Number(await db.value(sql, ...p));

async function signInCookie(srv: PrattleServer, token: string): Promise<string> {
  const res = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) });
  return res.headers.get('set-cookie')!.split(';')[0];
}

test('erase acts on one person: the only account to have had the handle, or the one named by --id', async () => {
  const srv = new PrattleServer({ name: 'acme' });
  try {
    await srv.addHuman('ana', true);
    await srv.addHuman('cleo');
    await srv.addAgent('cleo', 'bot');
    await srv.sql.exec("UPDATE members SET email = 'cleo.old@acme.com' WHERE handle = 'cleo'");
    assert.equal((await srv.cli(['revoke', 'cleo'])).code, 0);
    // An owner adds her back, and someone new takes the handle before she returns.
    await srv.sql.exec('UPDATE removed_addresses SET added_back_at = removed_at');
    await srv.addHuman('cleo');
    const db = srv.sql;
    const [old, now] = (await db.rows<{ id: number }>("SELECT id FROM members WHERE handle = 'cleo' ORDER BY id")).map((r) => r.id);
    await db.exec("UPDATE members SET email = 'cleo.old@acme.com' WHERE id = $1", old);
    await db.exec("UPDATE members SET email = 'cleo.new@acme.com' WHERE id = $1", now);

    const ambiguous = await srv.cli(['erase', 'cleo', '--messages']);
    assert.equal(ambiguous.code, 1);
    const day = '\\d{4}-\\d\\d-\\d\\d';
    assert.match(
      ambiguous.stderr,
      new RegExp(`^@cleo matches 2 accounts, so nothing was erased\\. Name the one to erase:\\n  prattle-server erase --id ${old} --messages   removed ${day}, joined ${day}, cleo\\.old@acme\\.com\\n  prattle-server erase --id ${now} --messages   current member, joined ${day}, cleo\\.new@acme\\.com\\n$`),
    );
    assert.equal(await n(db, "SELECT count(*) FROM members WHERE handle = 'cleo' AND email IS NOT NULL"), 2, 'nothing erased');

    const erased = await srv.cli(['erase', '--id', String(old)]);
    assert.equal(erased.code, 0, erased.stderr);
    assert.match(erased.stdout, new RegExp(`^Erased @cleo as former-${old}: signed out, sign-in details cleared, 1 agent revoked and renamed\\.`));
    assert.deepEqual({ ...(await db.row('SELECT handle, email, token_hash IS NOT NULL AS signed_in, revoked_at FROM members WHERE id = $1', now)) }, { handle: 'cleo', email: 'cleo.new@acme.com', signed_in: true, revoked_at: null });

    const agent = await n(db, `SELECT id FROM members WHERE handle = 'former-${old}/bot'`);
    assert.match((await srv.cli(['erase', '--id', String(agent)])).stderr, /former-\d+\/bot is an agent/);
    assert.match((await srv.cli(['erase', '--id', '99999'])).stderr, /No person has the id 99999/);
    assert.match((await srv.cli(['erase', 'cleo', '--id', String(now)])).stderr, /^Usage: prattle-server erase <handle>/);
    // A removed person nobody replaced is named by their handle.
    await srv.addHuman('dan');
    await srv.cli(['revoke', 'dan']);
    assert.match((await srv.cli(['erase', 'dan'])).stdout, /^Erased @dan as former-\d+:/);
  } finally {
    await srv.destroy();
  }
});

test('erase by handle never acts on a current member, whose handle may have belonged to someone already de-identified', async () => {
  const srv = new PrattleServer({ name: 'acme' });
  try {
    await srv.addHuman('ana', true);
    await srv.addHuman('cleo');
    await srv.cli(['revoke', 'cleo']);
    const db = srv.sql;
    await db.exec("UPDATE members SET revoked_at = $1 WHERE handle = 'cleo'", Date.now() - 31 * DAY);
    // Exporting runs the retention sweep, which de-identifies the old Cleo.
    assert.equal((await srv.cli(['export', join(srv.root, 'prattle-erase-export')])).code, 0);
    assert.equal(await n(db, "SELECT count(*) FROM members WHERE handle = 'cleo'"), 0);
    await srv.addHuman('cleo');
    await db.exec("UPDATE members SET email = 'cleo.new@acme.com' WHERE handle = 'cleo'");
    const id = await n(db, "SELECT id FROM members WHERE handle = 'cleo'");

    // The request came from the old Cleo: nothing is erased.
    const r = await srv.cli(['erase', 'cleo']);
    assert.equal(r.code, 1);
    assert.match(r.stderr, new RegExp(`^@cleo is a current member, so nothing was erased\\. .*\\n  prattle-server erase --id ${id}   current member, joined \\d{4}-\\d\\d-\\d\\d, cleo\\.new@acme\\.com\\n$`));
    assert.deepEqual({ ...(await db.row('SELECT handle, email, revoked_at FROM members WHERE id = $1', id)) }, { handle: 'cleo', email: 'cleo.new@acme.com', revoked_at: null });
    // By id, when the request is the current member's.
    const byId = await srv.cli(['erase', '--id', String(id)]);
    assert.equal(byId.code, 0, byId.stderr);
    assert.match(byId.stdout, new RegExp(`^Erased @cleo as former-${id}:`));
    assert.match((await srv.cli(['--help'])).stdout, /a\s+handle names a removed person, a current member needs --id/);
  } finally {
    await srv.destroy();
  }
});

test("rotate prints a new sign-in link for a person and a new token for an agent, and the old ones stop working", async () => {
  const srv = new PrattleServer({ name: 'acme' });
  const login = (token: string) => fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) }).then((r) => r.status);
  const mcp = (token: string) =>
    fetch(srv.base, {
      method: 'POST',
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json', accept: 'application/json, text/event-stream' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' }),
    }).then((r) => r.status);
  try {
    const [oldLink, oldBot] = [await srv.addHuman('dana'), await srv.addAgent('dana', 'bot')];
    await srv.start();
    const person = await srv.cli(['rotate', 'Dana']);
    assert.equal(person.code, 0, person.stderr);
    const link = new RegExp(`^New sign-in link for @dana \\(contains the token; send it privately; their old link stops working\\):\\n  ${srv.base.replace(/\./g, '\\.')}/#token=(prattle_[\\w-]+)\\n$`).exec(person.stdout);
    assert.ok(link, person.stdout);
    assert.deepEqual([await login(link[1]), await login(oldLink)], [200, 401]);
    const agent = await srv.cli(['rotate', 'dana/bot']);
    assert.equal(agent.code, 0, agent.stderr);
    const token = /^New token for dana\/bot \(shown once; store it like a password\):\n  (prattle_[\w-]+)\nPut it in place of the old one in the agent's MCP settings; the old one stops working now\.\n$/.exec(agent.stdout);
    assert.ok(token, agent.stdout);
    assert.deepEqual([await mcp(token[1]), await mcp(oldBot)], [200, 401]);
  } finally {
    await srv.stop();
  }
});

test('a command prints links to the address the server last started at, unless PRATTLE_URL names another', async () => {
  const srv = new PrattleServer({ name: 'acme' }, { PRATTLE_URL: 'https://prattle.acme.test' });
  try {
    await srv.addHuman('dana');
    await srv.start();
    const stored = await srv.cli(['rotate', 'dana'], { PRATTLE_URL: '' });
    assert.match(stored.stdout, /\n {2}https:\/\/prattle\.acme\.test\/#token=prattle_/, stored.stdout);
    const named = await srv.cli(['rotate', 'dana'], { PRATTLE_URL: 'https://chat.acme.test' });
    assert.match(named.stdout, /\n {2}https:\/\/chat\.acme\.test\/#token=prattle_/, named.stdout);
  } finally {
    await srv.stop();
  }
});

test('the audit log filter offers every action the server records, and the web view labels each one', async () => {
  const srv = new PrattleServer({ name: 'acme' });
  try {
    const ana = await srv.addHuman('ana', true);
    await srv.addHuman('bo');
    await srv.addHuman('cy');
    await srv.addHuman('dee');
    await srv.cli(['revoke', 'bo']);
    // Removed with a sign-in address on record, so dee is kept out until an owner adds her back.
    await srv.sql.exec("UPDATE members SET email = 'dee@acme.com' WHERE handle = 'dee'");
    await srv.cli(['revoke', 'dee']);
    await srv.sql.exec("UPDATE members SET revoked_at = $1 WHERE handle = 'bo'", Date.now() - 31 * DAY);
    // Exporting runs the retention sweep first, which de-identifies bo.
    assert.equal((await srv.cli(['export', join(srv.root, 'prattle-fixes-export')])).code, 0);
    assert.equal((await srv.cli(['erase', '--id', String(await n(srv.sql, "SELECT id FROM members WHERE handle = 'cy'"))])).code, 0);
    await srv.start();
    const cookie = await signInCookie(srv, ana);
    const back = await fetch(`${srv.base}/api/people/add-back`, { method: 'POST', headers: { cookie, origin: srv.base, 'content-type': 'application/json' }, body: JSON.stringify({ who: 'dee' }) });
    assert.equal(back.status, 200, await back.clone().text());
    const audit = await (await fetch(`${srv.base}/api/audit`, { headers: { cookie } })).json();
    const recorded = (await srv.sql.rows<{ action: string }>('SELECT DISTINCT action FROM audit')).map((r) => r.action);
    for (const a of ['data.exported', 'member.purged', 'member.erased', 'member.added_back']) assert.ok(recorded.includes(a), a);
    for (const a of recorded) assert.ok(audit.actions.includes(a), `the filter offers ${a}`);
    const source = readFileSync(join(ROOT, 'web/src/pages/SettingsPage.tsx'), 'utf8');
    const block = /const ACTIONS: Record<string, string> = \{([\s\S]*?)\n\};/.exec(source)![1];
    const labels = Object.fromEntries([...block.matchAll(/'([a-z._]+)': '([^']+)'/g)].map((m) => [m[1], m[2]]));
    for (const a of audit.actions) assert.ok(labels[a], `a label for ${a}`);
  } finally {
    await srv.destroy();
  }
});

test("a write waits out the workspace's write lock while another transaction holds it for 3 seconds", async () => {
  const srv = new PrattleServer({ name: 'acme' });
  try {
    await srv.addHuman('ana', true);
    const token = await srv.addAgent('ana', 'bot');
    await srv.start();
    // Every write takes the workspace's row lock first.
    const id = await srv.pg.workspaceId();
    const started = Date.now();
    const held = srv.pg.exec(`SELECT 1 FROM workspaces WHERE id = ${id} FOR NO KEY UPDATE; SELECT pg_sleep(3)`);
    await until(() => srv.pg.exec('SELECT 1 FROM workspaces WHERE id = $1 FOR NO KEY UPDATE NOWAIT', id).then(() => false, () => true), 'the lock to be held');
    const post = await srv.call(token, 'post', { channel: 'general', text: 'written once the lock is free' });
    assert.equal(post.error, false, post.text);
    assert.ok(Date.now() - started >= 2900, 'it waited for the lock');
    await held;
  } finally {
    await srv.destroy();
  }
});

test('export runs the retention sweep first, and starting the server afterwards keeps its rows', async () => {
  const srv = new PrattleServer({ name: 'acme' });
  try {
    await srv.addHuman('ana', true);
    await srv.addHuman('bo');
    await srv.cli(['revoke', 'bo']);
    const db = srv.sql;
    await db.exec('UPDATE members SET revoked_at = $1 WHERE revoked_at IS NOT NULL', Date.now() - 31 * DAY);
    const out = join(srv.root, 'prattle-fixes-export');
    const r = await srv.cli(['export', out]);
    assert.equal(r.code, 0, r.stderr);
    const newest = async () => (await db.value<string>("SELECT handle FROM members WHERE kind = 'human' ORDER BY id DESC"))!;
    assert.match(await newest(), /^former-\d+$/, 'the sweep ran');
    await srv.start();
    assert.match(await newest(), /^former-\d+$/, 'starting the server, which applies the migrations, keeps the rows');
  } finally {
    await srv.destroy();
  }
});
