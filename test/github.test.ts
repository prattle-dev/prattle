// Sign in with GitHub against a local fake of the parts of GitHub that Prattle calls, with the server
// in its own process pointed at the fake through PRATTLE_GITHUB_API_URL and PRATTLE_GITHUB_WEB_URL.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, createHmac, createVerify, generateKeyPairSync, randomBytes } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { join } from 'node:path';
import { PrattleServer, StreamText, until } from './harness.ts';

const { publicKey, privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });

interface GitHubUser {
  login: string;
  state: string | null;
  role?: string;
  hidden?: boolean;
}
// GitHub's view of the world: users, their org memberships, and what the fake has issued.
const users: Record<number, GitHubUser> = {
  1: { login: 'Octo-Cat', state: 'active', role: 'admin' },
  2: { login: '9lives', state: 'active', role: 'member' },
  3: { login: 'outsider', state: null },
  4: { login: 'newbie', state: 'pending', role: 'member' },
  5: { login: 'founder', state: 'active', role: 'admin' },
  // Private org membership: left out of member lists, confirmed when asked about directly.
  6: { login: 'quiet-owner', state: 'active', role: 'admin', hidden: true },
  8: { login: 'leaver', state: 'active', role: 'member' },
};
const fake = { next: 1, codes: new Map<string, { user: number; challenge: string | null }>(), membersStatus: 200, membershipStatus: 0 };
// The server sweeps every 120 ms. The fake answers 503 to the first page of every sweep except one
// the test lets through, and a sweep that can't list members changes nothing.
const gate = { open: false, started: 0, refused: 0, calls: [] as string[] };
let srv: PrattleServer, ghServer: Server, ghBase: string;
const admin = { handle: '', token: '' };

function fakeGitHub(req: IncomingMessage, res: ServerResponse) {
  const url = new URL(req.url!, 'http://x');
  const send = (status: number, body?: unknown, headers: Record<string, string> = {}) => {
    res.writeHead(status, { 'content-type': 'application/json', ...headers });
    res.end(body === undefined ? '' : JSON.stringify(body));
  };
  const bearer = /^Bearer (.+)$/.exec(req.headers.authorization ?? '')?.[1];
  const user = users[Number(/^gho_(\d+)$/.exec(bearer ?? '')?.[1])];
  const appJwt = () => {
    const [h, p, sig] = (bearer ?? '').split('.');
    const claims = p && JSON.parse(Buffer.from(p, 'base64url').toString());
    return !!sig && createVerify('RSA-SHA256').update(`${h}.${p}`).verify(publicKey, Buffer.from(sig, 'base64url')) && claims.iss === '123' && claims.exp > Date.now() / 1000;
  };
  if (url.pathname === '/orgs/acme/members' && url.searchParams.get('role') === 'all' && url.searchParams.get('page') === '1') {
    if (!gate.open) {
      gate.refused++;
      return send(503, { message: 'Not now' });
    }
    gate.open = false;
    gate.started++;
    gate.calls = [];
  }
  gate.calls.push(`${req.method} ${url.pathname}${url.search}`);
  let body = '';
  req.on('data', (c) => (body += c));
  req.on('end', () => {
    if (url.pathname === '/login/oauth/authorize') {
      const code = `code-${fake.codes.size}`;
      fake.codes.set(code, { user: fake.next, challenge: url.searchParams.get('code_challenge') });
      return send(302, undefined, { location: `${url.searchParams.get('redirect_uri')}?code=${code}&state=${url.searchParams.get('state')}` });
    }
    if (url.pathname === '/login/oauth/access_token') {
      const b = JSON.parse(body);
      const grant = fake.codes.get(b.code);
      fake.codes.delete(b.code);
      const pkce = grant && createHash('sha256').update(b.code_verifier ?? '').digest('base64url') === grant.challenge;
      if (!grant || !pkce || b.client_secret !== 'shh') return send(200, { error: 'bad_verification_code' });
      return send(200, { access_token: `gho_${grant.user}`, token_type: 'bearer' });
    }
    // Every account has a verified address at acme.com, which must never admit anyone by domain.
    if (url.pathname === '/user') return user ? send(200, { id: Number(bearer!.slice(4)), login: user.login, email: `${user.login}@acme.com` }) : send(401, {});
    if (url.pathname === '/user/memberships/orgs/acme') return user?.state ? send(200, { state: user.state, role: user.role }) : send(404, {});
    if (url.pathname === '/orgs/acme/installation') return appJwt() ? send(200, { id: 7 }) : send(401, {});
    if (url.pathname === '/app/installations/7/access_tokens') return appJwt() ? send(201, { token: 'ghs_inst', expires_at: new Date(Date.now() + 3600_000).toISOString() }) : send(401, {});
    if (url.pathname === '/orgs/acme/members') {
      if (bearer !== 'ghs_inst') return send(401, {});
      if (fake.membersStatus !== 200) return send(fake.membersStatus, { message: 'nope' });
      // One member per page, to exercise pagination.
      const ids = Object.keys(users).map(Number).filter((id) => users[id].state === 'active' && !users[id].hidden && (url.searchParams.get('role') !== 'admin' || users[id].role === 'admin'));
      const page = Number(url.searchParams.get('page'));
      const next: Record<string, string> = page < ids.length ? { link: `<${ghBase}/orgs/acme/members?per_page=100&page=${page + 1}>; rel="next"` } : {};
      return send(200, ids.slice(page - 1, page).map((id) => ({ id, login: users[id].login })), next);
    }
    const byId = /^\/user\/(\d+)$/.exec(url.pathname);
    if (byId) return bearer === 'ghs_inst' && users[Number(byId[1])] ? send(200, { id: Number(byId[1]), login: users[Number(byId[1])].login }) : send(404, {});
    const one = /^\/orgs\/acme\/memberships\/([^/]+)$/.exec(url.pathname);
    if (one) {
      if (bearer !== 'ghs_inst') return send(401, {});
      if (fake.membershipStatus) return send(fake.membershipStatus, {});
      const u = Object.values(users).find((x) => x.login === one[1]);
      return u?.state ? send(200, { state: u.state, role: u.role }) : send(404, {});
    }
    send(404, {});
  });
}

before(async () => {
  ghServer = createServer(fakeGitHub);
  await new Promise<void>((r) => ghServer.listen(0, '127.0.0.1', r));
  ghBase = `http://127.0.0.1:${(ghServer.address() as AddressInfo).port}`;
  srv = new PrattleServer({}, {
    PRATTLE_NAME: 'acme', PRATTLE_GITHUB_ORG: 'Acme', PRATTLE_GITHUB_CLIENT_ID: 'Iv1.abc', PRATTLE_GITHUB_CLIENT_SECRET: 'shh', PRATTLE_GITHUB_APP_ID: '123',
    PRATTLE_GITHUB_WEBHOOK_SECRET: 'hook-secret', PRATTLE_GITHUB_WEB_URL: ghBase, PRATTLE_GITHUB_API_URL: ghBase,
    PRATTLE_GITHUB_SWEEP_MINUTES: '0.002', PRATTLE_HEARTBEAT_SECONDS: '0.1',
  });
  srv.env.PRATTLE_GITHUB_PRIVATE_KEY_FILE = join(srv.root, 'app.pem');
  writeFileSync(srv.env.PRATTLE_GITHUB_PRIVATE_KEY_FILE, privateKey.export({ type: 'pkcs8', format: 'pem' }));
  await srv.start();
  // The first run creates an admin who isn't linked to GitHub and prints their sign-in link.
  await until(() => /#token=prattle_/.test(srv.output), 'the first-run admin');
  admin.handle = /created admin @([a-z0-9-]+)/.exec(srv.output)![1];
  admin.token = /#token=(prattle_[A-Za-z0-9_-]+)/.exec(srv.output)![1];
});

after(async () => {
  await srv?.destroy();
  ghServer?.closeAllConnections();
  ghServer?.close();
});

// Follows the browser's path: Prattle → GitHub authorize → Prattle callback, keeping cookies.
async function signIn(userId: number) {
  fake.next = userId;
  const start = await fetch(`${srv.base}/api/github/login`, { redirect: 'manual' });
  const flow = start.headers.get('set-cookie')!.split(';')[0];
  const back = await fetch(start.headers.get('location')!, { redirect: 'manual' });
  const done = await fetch(back.headers.get('location')!, { redirect: 'manual', headers: { cookie: flow } });
  const session = done.headers.getSetCookie().find((c) => c.startsWith('prattle=') && !c.startsWith('prattle=;'));
  return { status: done.status, cookie: session?.split(';')[0] ?? '', text: done.status === 200 || done.status === 403 ? await done.text() : '' };
}
const me = async (cookie: string) => fetch(`${srv.base}/api/me`, { headers: { cookie } }).then((r) => (r.ok ? r.json() : r.status));
// Active people other than the first-run admin and the sweep markers, as the web UI lists them.
async function people(): Promise<{ handle: string; admin: boolean; role: string }[]> {
  const { members } = await (await fetch(`${srv.base}/api/channels`, { headers: { authorization: `Bearer ${admin.token}` } })).json();
  return members.filter((m: { kind: string; handle: string }) => m.kind === 'human' && m.handle !== admin.handle && !m.handle.startsWith('sweep-'));
}
const handles = async () => (await people()).map((p) => p.handle).sort();
const roles = async () => Object.fromEntries((await people()).map((p) => [p.handle, p.role]));

// Runs one membership sweep inside the server and waits until it has finished. Each sweep gets a
// marker: a GitHub-linked member whose account GitHub doesn't know, so a sweep that completes removes
// it in the same write as anyone else who left. In the in-process test, sweep() returned the removed
// handles, or null when the check failed; here the same outcomes are read from who is still a member.
let sweeps = 0;
async function runSweep(): Promise<void> {
  const marker = 9000 + ++sweeps;
  await srv.sql.exec("INSERT INTO members (handle, kind, github_id, created_at) VALUES ($1, 'human', $2, $3)", `sweep-${sweeps}`, marker, Date.now());
  const started = gate.started;
  gate.open = true;
  await until(() => gate.started > started, 'the server to start a membership sweep');
  if (fake.membersStatus !== 200) {
    // A failed listing ends the sweep at once; the next periodic sweep shows the server moved on.
    const refused = gate.refused;
    await until(() => gate.refused > refused, 'the next periodic sweep');
    return;
  }
  await until(async () => (await srv.sql.value('SELECT count(*) FROM members WHERE github_id = $1 AND revoked_at IS NULL', marker)) === 0, 'the membership sweep to finish');
}

test('only active org members can sign in, and the same account maps to the same person', async () => {
  assert.equal((await (await fetch(`${srv.base}/api/config`)).json()).github, 'acme');
  await srv.sql.exec("INSERT INTO domains (domain, created_at) VALUES ('acme.com', 0)");
  const outsider = await signIn(3);
  assert.equal(outsider.status, 403);
  assert.match(outsider.text, /for members of the acme GitHub organization/);
  assert.match((await signIn(4)).text, /accept your pending invitation/);

  const octo = await signIn(1);
  assert.equal(octo.status, 302);
  const first = await me(octo.cookie);
  assert.deepEqual([first.me.handle, first.github], ['octo-cat', 'acme']);
  const again = await signIn(1);
  assert.equal((await me(again.cookie)).me.id, first.me.id);
  assert.equal(await me(octo.cookie), 401, 'signing in again replaces the old session');
  assert.equal((await me((await signIn(2)).cookie)).me.handle, 'gh-9lives');
  assert.deepEqual(await handles(), ['gh-9lives', 'octo-cat'], 'two people besides the first-run admin');
});

// Org ownership sets the role only when someone signs in; a sweep never changes it (below).
test('an org owner who signs in becomes an owner of the workspace; an org member stays a member', async () => {
  const octo = await me((await signIn(1)).cookie);
  const nine = await me((await signIn(2)).cookie);
  assert.deepEqual([octo.me.handle, octo.me.role], ['octo-cat', 'owner']);
  assert.deepEqual([nine.me.handle, nine.me.role], ['gh-9lives', 'member']);
});

test('a stale or forged callback is refused', async () => {
  fake.next = 1;
  const start = await fetch(`${srv.base}/api/github/login`, { redirect: 'manual' });
  const back = await fetch(start.headers.get('location')!, { redirect: 'manual' });
  assert.equal((await fetch(back.headers.get('location')!, { redirect: 'manual' })).status, 403, 'no state cookie');
  const flow = start.headers.get('set-cookie')!.split(';')[0];
  const forged = back.headers.get('location')!.replace(/state=[^&]+/, 'state=evil');
  assert.equal((await fetch(forged, { redirect: 'manual', headers: { cookie: flow } })).status, 403);
  for (const path of ['/api/join']) assert.equal((await fetch(`${srv.base}${path}`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' })).status, 403);
});

test('leaving the org revokes the person and their agents, by sweep or webhook; a sweep never changes a role', async () => {
  const nine = await signIn(2);
  const human = (await me(nine.cookie)).me;
  const created = await fetch(`${srv.base}/api/agents`, { method: 'POST', headers: { cookie: nine.cookie, origin: srv.base, 'content-type': 'application/json' }, body: JSON.stringify({ name: 'claude' }) });
  const { token } = await created.json();
  const ctrl = new AbortController();
  const stream = new StreamText(await fetch(`${srv.base}/api/stream`, { headers: { authorization: `Bearer ${token}` }, signal: ctrl.signal }));
  const everyone = await handles();

  const before = await roles();
  fake.membersStatus = 500;
  await runSweep();
  assert.deepEqual(await handles(), everyone, 'a failed listing removes nobody');
  assert.deepEqual(await roles(), before, 'and changes no role either');
  fake.membersStatus = 200;
  await runSweep();
  assert.deepEqual(await handles(), everyone);
  const pages = gate.calls.filter((c) => c.startsWith('GET /orgs/acme/members?role=all')).map((c) => Number(new URL(c.slice(4), 'http://x').searchParams.get('page')));
  const listed = Object.values(users).filter((u) => u.state === 'active' && !u.hidden).length;
  assert.deepEqual(pages, Array.from({ length: listed }, (_, i) => i + 1), 'pages through every member');
  assert.ok(pages.length >= 2);

  // A change of org role, either way, changes nobody's role in the workspace.
  users[1].role = 'member';
  users[2].role = 'admin';
  await runSweep();
  assert.deepEqual(await roles(), before, "a sweep after org roles change leaves everyone's role as it was");
  users[1].role = 'admin';
  users[2].role = 'member';

  const quiet = await signIn(6);
  assert.equal((await me(quiet.cookie)).me.admin, true);
  const withQuiet = await handles();
  await runSweep();
  assert.deepEqual(await handles(), withQuiet, 'a member hidden from the list is confirmed and kept');
  assert.equal((await me(quiet.cookie)).me.admin, true, 'and keeps their role');
  fake.membershipStatus = 500;
  users[6].state = null;
  await runSweep();
  assert.deepEqual(await handles(), withQuiet, "nobody is removed when GitHub won't confirm it");
  fake.membershipStatus = 0;
  await runSweep();
  assert.deepEqual(await handles(), withQuiet.filter((h) => h !== 'quiet-owner'));
  assert.equal(await me(quiet.cookie), 401);

  assert.equal(await stream.closes(300), false, 'the stream stays open while the token works');
  const beforeNine = await handles();
  users[2].state = null;
  await runSweep();
  assert.deepEqual(await handles(), beforeNine.filter((h) => h !== 'gh-9lives'));
  assert.equal((await srv.rpc(token, 'tools/list')).status, 401, "the person's agents lose access too");
  assert.equal(await stream.closes(2000), true, 'an open notification stream is closed');
  ctrl.abort();
  assert.equal(await me(nine.cookie), 401);
  assert.equal((await signIn(2)).status, 403);

  users[2].state = 'active';
  const back = await signIn(2);
  assert.notEqual((await me(back.cookie)).me.id, human.id, 'someone who rejoins starts as a new member with no agents');
  const hook = (payload: unknown, secret = 'hook-secret') => {
    const raw = JSON.stringify(payload);
    return fetch(`${srv.base}/api/github/webhook`, { method: 'POST', body: raw, headers: { 'x-github-event': 'organization', 'x-hub-signature-256': `sha256=${createHmac('sha256', secret).update(raw).digest('hex')}` } });
  };
  const removed = { action: 'member_removed', organization: { login: 'acme' }, membership: { user: { id: 2, login: '9lives' } } };
  assert.equal((await hook(removed, 'wrong')).status, 401);
  assert.equal((await hook({ ...removed, organization: { login: 'other-org' } })).status, 204);
  assert.equal((await me(back.cookie)).me.handle, 'gh-9lives', 'events for other orgs are ignored');
  assert.equal((await hook(removed)).status, 204);
  assert.equal(await me(back.cookie), 401);
});

test('a stream closes once its token stops working, even if another process rotated it', async () => {
  await srv.addHuman('streamer');
  const token = await srv.addAgent('streamer', 'bot');
  const ctrl = new AbortController();
  const res = await fetch(`${srv.base}/api/stream`, { headers: { authorization: `Bearer ${token}` }, signal: ctrl.signal });
  assert.equal(res.status, 200);
  const stream = new StreamText(res);
  const rotated = await srv.cli(['rotate', 'streamer/bot']);
  assert.equal(rotated.code, 0, rotated.stderr);
  assert.equal(await stream.closes(2000), true);
  ctrl.abort();
});

test('a stream closes once its person loses standing: here, a domain joiner whose last sign-in was over 30 days ago', async () => {
  await srv.addHuman('lapsed');
  const token = await srv.addAgent('lapsed', 'bot');
  const ctrl = new AbortController();
  const res = await fetch(`${srv.base}/api/stream`, { headers: { authorization: `Bearer ${token}` }, signal: ctrl.signal });
  assert.equal(res.status, 200);
  const stream = new StreamText(res);
  assert.equal(await stream.closes(300), false);
  await srv.sql.exec("UPDATE members SET email = 'lapsed@acme.example', joined_by = 'email', signed_in_at = 1 WHERE handle = 'lapsed'");
  assert.equal(await stream.closes(2000), true);
  ctrl.abort();
});

test("an agent whose person left the org can't refresh, even before a sweep removes them", async () => {
  const leaver = await signIn(8);
  const redirect = 'http://127.0.0.1:43123/callback';
  const json = async (res: Response) => ({ status: res.status, body: await res.json() });
  const token = (params: Record<string, string>) => fetch(`${srv.base}/oauth/token`, { method: 'POST', headers: { 'content-type': 'application/x-www-form-urlencoded' }, body: new URLSearchParams(params).toString() }).then(json);
  const { client_id } = (await json(await fetch(`${srv.base}/oauth/register`, { method: 'POST', body: JSON.stringify({ client_name: 'Codex', redirect_uris: [redirect] }) }))).body;
  const verifier = randomBytes(32).toString('base64url');
  const request = new URLSearchParams({ response_type: 'code', client_id, redirect_uri: redirect, code_challenge: createHash('sha256').update(verifier).digest('base64url'), code_challenge_method: 'S256' }).toString();
  const approved = await json(await fetch(`${srv.base}/api/oauth/approve`, { method: 'POST', headers: { cookie: leaver.cookie, origin: srv.base, 'content-type': 'application/json' }, body: JSON.stringify({ request, name: 'codex' }) }));
  const code = new URL(approved.body.redirect).searchParams.get('code')!;
  const issued = await token({ grant_type: 'authorization_code', code, client_id, redirect_uri: redirect, code_verifier: verifier });
  assert.equal(issued.status, 200, JSON.stringify(issued.body));

  // The roles are owner and member, in a GitHub org's workspace too.
  const role = await json(await fetch(`${srv.base}/api/people/role`, { method: 'POST', headers: { authorization: `Bearer ${admin.token}`, 'content-type': 'application/json' }, body: JSON.stringify({ handle: 'leaver', role: 'admin' }) }));
  assert.deepEqual([role.status, role.body.error], [400, 'A role is owner or member.']);

  // Membership answers are cached for about 10 minutes; a restart starts with none. Sweeps stay closed (503), so nobody is removed.
  users[8].state = null;
  await srv.stop();
  await srv.start();
  const refused = await token({ grant_type: 'refresh_token', refresh_token: issued.body.refresh_token, client_id });
  assert.deepEqual([refused.status, refused.body.error], [400, 'invalid_grant']);
  assert.equal(refused.body.error_description, "Your person, @leaver, is no longer in the acme GitHub organization, so this agent can't connect.");
  assert.equal((await me(leaver.cookie)).me.handle, 'leaver', 'removing the person is left to the sweep and the webhook');
});
