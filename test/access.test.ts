// Sign-in methods and workspace access controls, against local stand-ins for Google's OpenID Connect
// endpoints and an SMTP server with STARTTLS (test/mail.ts), each on its own free port.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { PrattleServer, idOf } from './harness.ts';
import { SmtpStub, offTemplate } from './mail.ts';

interface GoogleUser {
  sub: string;
  email: string;
  email_verified: boolean | string;
  hd?: string;
}
const googleUsers: Record<string, GoogleUser> = {
  ana: { sub: 'g-ana', email: 'Ana@Acme.com', email_verified: true, hd: 'acme.com' },
  // A consumer account at a personal provider, an unverified address, and a Workspace account whose
  // address is at acme.com but whose Workspace is another company's.
  gmail: { sub: 'g-gmail', email: 'bob@gmail.com', email_verified: true },
  unverified: { sub: 'g-unverified', email: 'eve@acme.com', email_verified: 'false' },
  otherhd: { sub: 'g-otherhd', email: 'mal@acme.com', email_verified: true, hd: 'evil.example' },
  // Signs in with Google later, with the address cara already confirmed by email.
  cara: { sub: 'g-cara', email: 'cara@acme.com', email_verified: 'true', hd: 'acme.com' },
  // Consumer accounts that use a work address: Google keeps the address verified after the mailbox is gone.
  joe: { sub: 'g-joe', email: 'joe@acme.com', email_verified: true },
  notcara: { sub: 'g-notcara', email: 'cara@acme.com', email_verified: true },
  dangmail: { sub: 'g-dan', email: 'dan.personal@gmail.com', email_verified: true },
};
const fakeGoogle = { next: 'ana', codes: new Map<string, { user: string; challenge: string; redirect: string }>() };
const mail = new SmtpStub('starttls');
let srv: PrattleServer;
const servers: Server[] = [];
const owner = { cookie: '', token: '' };
// Latest web sessions and agent tokens, carried between tests: signing in by email is limited to five codes an hour per address.
const sessions: Record<string, string> = {};
const bots: Record<string, string> = {};

async function listen(handler: (req: IncomingMessage, res: ServerResponse, body: string) => void): Promise<string> {
  const s = createServer((req, res) => {
    let body = '';
    req.on('data', (c) => (body += c));
    req.on('end', () => handler(req, res, body));
  });
  servers.push(s);
  await new Promise<void>((r) => s.listen(0, '127.0.0.1', r));
  return `http://127.0.0.1:${(s.address() as AddressInfo).port}`;
}

function send(res: ServerResponse, status: number, body?: unknown, headers: Record<string, string> = {}) {
  res.writeHead(status, { 'content-type': 'application/json', ...headers });
  res.end(body === undefined ? '' : JSON.stringify(body));
}

before(async () => {
  const google = await listen((req, res, body) => {
    const url = new URL(req.url!, 'http://x');
    if (url.pathname === '/authorize') {
      const p = url.searchParams;
      const ok = p.get('client_id') === 'gid' && p.get('response_type') === 'code' && p.get('code_challenge_method') === 'S256' && p.get('scope')?.split(' ').includes('email');
      if (!ok) return send(res, 400, { error: 'invalid_request' });
      const code = randomBytes(8).toString('hex');
      fakeGoogle.codes.set(code, { user: fakeGoogle.next, challenge: p.get('code_challenge')!, redirect: p.get('redirect_uri')! });
      return send(res, 302, undefined, { location: `${p.get('redirect_uri')}?code=${code}&state=${p.get('state')}` });
    }
    if (url.pathname === '/token' && req.method === 'POST') {
      const p = new URLSearchParams(body);
      const grant = fakeGoogle.codes.get(p.get('code') ?? '');
      fakeGoogle.codes.delete(p.get('code') ?? '');
      const pkce = grant && createHash('sha256').update(p.get('code_verifier') ?? '').digest('base64url') === grant.challenge;
      const ok = req.headers['content-type'] === 'application/x-www-form-urlencoded' && p.get('grant_type') === 'authorization_code' && p.get('client_secret') === 'gsecret' && grant?.redirect === p.get('redirect_uri');
      if (!grant || !pkce || !ok) return send(res, 400, { error: 'invalid_grant' });
      return send(res, 200, { access_token: `ya29.${grant.user}`, token_type: 'Bearer', expires_in: 3599, id_token: 'not-read' });
    }
    if (url.pathname === '/userinfo') {
      const user = googleUsers[/^Bearer ya29\.(.+)$/.exec(req.headers.authorization ?? '')?.[1] ?? ''];
      return user ? send(res, 200, user) : send(res, 401, { error: 'invalid_token' });
    }
    send(res, 404, {});
  });
  await mail.start();
  srv = new PrattleServer({ name: 'acme', limits: { perAgentMinute: { requests: 1e4 }, perHumanMinute: { requests: 1e4 } } }, {
    PRATTLE_GOOGLE_CLIENT_ID: 'gid', PRATTLE_GOOGLE_CLIENT_SECRET: 'gsecret', PRATTLE_GOOGLE_AUTH_URL: `${google}/authorize`,
    PRATTLE_GOOGLE_TOKEN_URL: `${google}/token`, PRATTLE_GOOGLE_USERINFO_URL: `${google}/userinfo`,
    ...mail.env(), PRATTLE_EMAIL_FROM: 'Prattle <signin@acme.example>',
  });
  // Olivia is added from the command line before the first run, so she is the owner and has only a sign-in link.
  owner.token = await srv.addHuman('olivia', true);
  await srv.start();
  owner.cookie = await tokenSignIn(owner.token);
});

after(async () => {
  await srv?.destroy();
  mail.stop();
  assert.deepEqual(offTemplate(mail.sent), [], 'every email is the template');
  for (const s of servers) {
    s.closeAllConnections();
    s.close();
  }
});

const json = async (res: Response) => ({ status: res.status, body: await res.json().catch(() => ({})) });
const post = (path: string, body: unknown, cookie: string, headers: Record<string, string> = {}) =>
  fetch(`${srv.base}${path}`, { method: 'POST', headers: { 'content-type': 'application/json', origin: srv.base, ...(cookie && { cookie }), ...headers }, body: JSON.stringify(body) }).then(json);
const get = (path: string, cookie: string) => fetch(`${srv.base}${path}`, { headers: { cookie } }).then(json);
const sessionOf = (res: Response) => res.headers.getSetCookie().find((c) => c.startsWith('prattle=') && !c.startsWith('prattle=;'))?.split(';')[0] ?? '';

async function tokenSignIn(token: string): Promise<string> {
  const res = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) });
  assert.equal(res.status, 200);
  return sessionOf(res);
}

// The browser's path: Prattle → Google's authorize → Prattle's callback, keeping the flow cookies.
async function googleSignIn(user: string, cookie = '', link = false, next = '') {
  fakeGoogle.next = user;
  const query = link ? '?link=1' : next ? `?next=${encodeURIComponent(next)}` : '';
  const start = await fetch(`${srv.base}/api/google/login${query}`, { redirect: 'manual', headers: cookie ? { cookie } : {} });
  assert.equal(start.status, 302, await start.clone().text());
  const flow = start.headers.getSetCookie().map((c) => c.split(';')[0]).join('; ');
  const back = await fetch(start.headers.get('location')!, { redirect: 'manual' });
  const done = await fetch(back.headers.get('location')!, { redirect: 'manual', headers: { cookie: flow } });
  return { status: done.status, location: done.headers.get('location'), cookie: sessionOf(done), text: done.status === 302 ? '' : await done.text() };
}

const lastMail = () => mail.sent.at(-1)!;
const codeIn = (text: string) => /^(\d{6})$/m.exec(text)![1];
const linkIn = (text: string) => /\/signin\/email#([\w-]+)/.exec(text)![1];
const startEmail = (email: string, headers: Record<string, string> = {}, cookie = '', link = false) => post('/api/email/start', { email, ...(link && { link }) }, cookie, headers);

async function emailSignIn(email: string): Promise<{ status: number; cookie: string; body: any }> {
  const started = await startEmail(email);
  assert.equal(started.status, 200, JSON.stringify(started.body));
  const m = lastMail();
  // Over SMTP the text and HTML versions arrive as multipart/alternative, each with the same code and link.
  assert.ok(m.html?.includes(`>${codeIn(m.text)}</div>`) && m.html.includes(`#${linkIn(m.text)}`), m.html);
  const res = await fetch(`${srv.base}/api/email/verify`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ email, code: codeIn(m.text) }) });
  return { status: res.status, cookie: sessionOf(res), body: await res.json() };
}

const me = async (cookie: string) => {
  const r = await get('/api/me', cookie);
  return r.status === 200 ? r.body : r.status;
};
const tool = async (token: string) => srv.call(token, 'inbox');
const audit = async (action?: string) => (await get(`/api/audit${action ? `?action=${action}` : ''}`, owner.cookie)).body.entries as { action: string; actor: string; target: string; detail: string; ip: string }[];

// An MCP client's OAuth sign-in, approved by the person with `cookie`.
async function oauthAgent(cookie: string, name: string) {
  const redirect = 'http://127.0.0.1:43123/callback';
  const reg = await fetch(`${srv.base}/oauth/register`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ client_name: 'Claude Code', redirect_uris: [redirect] }) }).then(json);
  const verifier = randomBytes(32).toString('base64url');
  const request = new URLSearchParams({ response_type: 'code', client_id: reg.body.client_id, redirect_uri: redirect, code_challenge: createHash('sha256').update(verifier).digest('base64url'), code_challenge_method: 'S256', state: 's' }).toString();
  const approved = await post('/api/oauth/approve', { request, name }, cookie);
  if (approved.status !== 200) return { approved };
  const code = new URL(approved.body.redirect).searchParams.get('code')!;
  const issued = await token({ grant_type: 'authorization_code', code, client_id: reg.body.client_id, redirect_uri: redirect, code_verifier: verifier });
  return { approved, client_id: reg.body.client_id as string, ...issued.body };
}
const token = async (params: Record<string, string>) =>
  json(await fetch(`${srv.base}/oauth/token`, { method: 'POST', headers: { 'content-type': 'application/x-www-form-urlencoded' }, body: new URLSearchParams(params).toString() }));

test('owners allow a domain with their own proven address there; personal email domains are refused', async () => {
  const methods = async () => (await (await fetch(`${srv.base}/api/config`)).json()).methods;
  assert.deepEqual(await methods(), ['google'], 'GitHub is not set up here, and email waits for an address that can use it');
  for (const personal of ['gmail.com', 'Outlook.com', '@proton.me', 'mail.163.com', 'yahoo.co.uk']) {
    const r = await post('/api/domains', { domain: personal }, owner.cookie);
    assert.deepEqual([r.status, /personal email provider/.test(r.body.error)], [400, true], personal);
  }
  assert.equal((await post('/api/domains', { domain: 'not a domain' }, owner.cookie)).status, 400);
  const unproven = await post('/api/domains', { domain: '@ACME.com' }, owner.cookie);
  assert.deepEqual([unproven.status, unproven.body.error], [403, 'Add your acme.com address under Settings > Account first, then add acme.com here.']);
  // Nobody can join at a domain that isn't allowed.
  assert.equal((await startEmail('cara@acme.com')).status, 403);

  // Olivia adds her acme.com address: the emailed code works only in the session that asked.
  const asked = await startEmail('olivia@acme.com', {}, owner.cookie, true);
  assert.equal(asked.status, 200, JSON.stringify(asked.body));
  assert.match(lastMail().text, /^Your sign-in code\n\nEnter this code to add this address to @olivia’s account in acme on Prattle\. It expires in 15 minutes\.\n\n\d{6}\n/);
  const code = codeIn(lastMail().text);
  const elsewhere = await post('/api/email/verify', { email: 'olivia@acme.com', code }, '');
  assert.equal(elsewhere.status, 403, 'someone else who gets the code cannot use it');
  const res = await fetch(`${srv.base}/api/email/verify`, { method: 'POST', headers: { 'content-type': 'application/json', origin: srv.base, cookie: owner.cookie }, body: JSON.stringify({ email: 'olivia@acme.com', code }) });
  assert.equal(res.status, 200);
  owner.cookie = sessionOf(res);
  const proved = (await me(owner.cookie)).account;
  assert.deepEqual([proved.email, proved.domain], ['olivia@acme.com', 'acme.com'], 'the domain first run offers to allow');
  assert.deepEqual(await methods(), ['google', 'email']);

  assert.equal((await post('/api/domains', { domain: '@ACME.com' }, owner.cookie)).body.domain, 'acme.com');
  assert.equal((await post('/api/domains', { domain: 'acme.com' }, owner.cookie)).status, 409);
  const listed = (await get('/api/settings', owner.cookie)).body.domains;
  assert.deepEqual(listed.map((d: { domain: string; added_by: string }) => [d.domain, d.added_by]), [['acme.com', 'olivia']]);
  // Removing a domain stops new joins until it's added again.
  assert.equal((await post('/api/domains/remove', { domain: 'acme.com' }, owner.cookie)).status, 200);
  assert.equal((await startEmail('zoe@acme.com')).status, 403);
  assert.equal((await post('/api/domains', { domain: 'acme.com' }, owner.cookie)).status, 200);
});

test('Google sign-in joins by allowed domain, and the same Google account is always the same person', async () => {
  const ana = await googleSignIn('ana');
  assert.deepEqual([ana.status, ana.location], [302, '/']);
  const first = await me(ana.cookie);
  assert.deepEqual([first.me.handle, first.me.role, first.pending, first.account.email, first.account.google], ['ana', 'member', false, 'ana@acme.com', true]);
  const again = await googleSignIn('ana');
  assert.equal((await me(again.cookie)).me.id, first.me.id);
  assert.equal(await me(ana.cookie), 401, 'signing in again replaces the old session');
  const consent = '/oauth/authorize?response_type=code&client_id=x&state=y';
  assert.equal((await googleSignIn('ana', '', false, consent)).location, consent, 'a sign-in from the consent page goes straight back to it');
  assert.equal((await googleSignIn('ana', '', false, '//evil.example/')).location, '/', 'and never off this server');

  for (const [user, why] of [
    ['gmail', /bob@gmail.com can’t join acme, because it isn’t at a domain that this workspace allows/],
    ['unverified', /Google hasn’t verified eve@acme.com/],
    ['otherhd', /mal@acme.com belongs to another organization’s Google Workspace/],
    ['joe', /joe@acme.com isn’t a Google Workspace account, so it can’t join acme with Google\.(?! Sign in)/],
  ] as const) {
    const r = await googleSignIn(user);
    assert.equal(r.status, 403, user);
    assert.match(r.text, why);
    assert.equal(r.cookie, '');
  }
  const forged = await fetch(`${srv.base}/api/google/callback?code=x&state=y`, { redirect: 'manual' });
  assert.equal(forged.status, 403, 'a callback without its flow cookie is refused');

  // An invitation to a work address isn't taken by a personal Google account on it, which stays verified after the mailbox is gone.
  const invited = await post('/api/invites', { emails: 'joe@acme.com' }, owner.cookie);
  assert.equal(invited.status, 200, JSON.stringify(invited.body));
  const personal = await googleSignIn('joe');
  assert.deepEqual([personal.status, /joe@acme.com isn’t a Google Workspace account/.test(personal.text)], [403, true], personal.text);
  assert.equal((await post(`/api/invites/${invited.body.results[0].id}/revoke`, {}, owner.cookie)).status, 200);
});

test('emailed codes: join by allowed domain, single use, expiry, the one-click link and rate limits', async () => {
  const cara = await emailSignIn('Cara@acme.com');
  assert.equal(cara.status, 200, JSON.stringify(cara.body));
  assert.deepEqual([cara.body.me.handle, lastMail().to, lastMail().from, lastMail().user], ['cara', 'cara@acme.com', 'Prattle <signin@acme.example>', 'prattle']);
  assert.match(lastMail().subject, /^\d{6} is your acme sign-in code$/);
  const code = codeIn(lastMail().text);
  const verify = (body: unknown, headers: Record<string, string> = {}) => post('/api/email/verify', body, '', headers);
  assert.equal((await verify({ email: 'cara@acme.com', code })).status, 403, 'a code works once');

  await startEmail('cara@acme.com');
  const fresh = codeIn(lastMail().text);
  await srv.sql.exec('UPDATE email_codes SET expires_at = 1');
  assert.match((await verify({ email: 'cara@acme.com', code: fresh })).body.error, /wrong or expired/, 'codes expire');

  const asked = await fetch(`${srv.base}/api/email/start`, { method: 'POST', headers: { 'content-type': 'application/json', origin: srv.base }, body: JSON.stringify({ email: 'cara@acme.com' }) });
  const here = asked.headers.getSetCookie().find((c) => c.startsWith('prattle_link='))!;
  assert.match(here, /^prattle_link=[\w-]{43}; HttpOnly; SameSite=Lax; Path=\/api\/email; Max-Age=900$/);
  const browser = here.split(';')[0];
  const link = linkIn(lastMail().text);
  assert.equal((await fetch(`${srv.base}/signin/email`)).status, 200, 'the link opens the web view, which asks whose it is, then posts its token');
  assert.deepEqual((await post('/api/email/link', { link }, browser)).body, { email: 'cara@acme.com', here: true, current: null });
  assert.equal((await post('/api/email/link', { link }, `${browser}; ${owner.cookie}`)).body.current, '@olivia', 'it names who this browser is signed in as now');
  assert.equal((await post('/api/email/link', { link }, '')).body.here, false, 'another browser types the code instead');
  assert.deepEqual(await verify({ link }), { status: 403, body: { error: 'This link works only in the browser where you asked for the code. Enter the code from the email instead.' } }, 'a forwarded link signs no one in');
  const byLink = await fetch(`${srv.base}/api/email/verify`, { method: 'POST', headers: { 'content-type': 'application/json', origin: srv.base, cookie: browser }, body: JSON.stringify({ link }) });
  assert.equal((await byLink.json()).me.id, cara.body.me.id, 'the same address is the same person');
  sessions.cara = sessionOf(byLink);
  assert.equal((await post('/api/email/verify', { link }, browser)).status, 403, 'a link works once');

  await startEmail('cara@acme.com');
  const right = codeIn(lastMail().text);
  for (let i = 0; i < 5; i++) assert.equal((await verify({ email: 'cara@acme.com', code: right === '000000' ? '000001' : '000000' })).status, 403);
  assert.equal((await verify({ email: 'cara@acme.com', code: right })).status, 403, 'five wrong tries end the code');

  const outsider = await startEmail('zed@other.example');
  assert.deepEqual([outsider.status, /isn’t at a domain that this workspace allows/.test(outsider.body.error)], [403, true]);
  assert.equal(lastMail().to, 'cara@acme.com', 'nothing is sent to an address that cannot sign in');
  mail.status = 554;
  assert.equal((await startEmail('fail@acme.com')).status, 502);
  mail.status = 250;

  const counted = mail.sent.length;
  for (let i = 0; i < 5; i++) assert.equal((await startEmail('rate@acme.com')).status, 200);
  assert.equal((await startEmail('rate@acme.com')).status, 429, 'five codes an hour per address');
  const ip = { 'x-forwarded-for': '203.0.113.9' };
  for (let i = 0; i < 20; i++) assert.equal((await startEmail(`n${i}@acme.com`, ip)).status, 200);
  const limited = await startEmail('n20@acme.com', ip);
  assert.deepEqual([limited.status, /from your network/.test(limited.body.error)], [429, true], 'twenty codes an hour per IP');
  for (let i = 0; i < 5; i++) assert.equal((await startEmail('late@acme.com', ip)).status, 429);
  assert.equal((await startEmail('late@acme.com', { 'x-forwarded-for': '203.0.113.10' })).status, 200, 'a request the network limit refused counts nothing against its address');
  assert.equal(mail.sent.length, counted + 26);
});

test('an address gets at most 20 wrong codes a UTC day across all its codes; after that even the right one waits for the next day', async () => {
  const ip = { 'x-forwarded-for': '203.0.113.40' };
  const check = (code: string) => post('/api/email/verify', { email: 'guess@acme.com', code }, '', ip);
  for (let round = 0; round < 4; round++) {
    assert.equal((await startEmail('guess@acme.com', ip)).status, 200);
    const wrong = codeIn(lastMail().text) === '000000' ? '000001' : '000000';
    for (let i = 0; i < 5; i++) assert.equal((await check(wrong)).status, 403);
  }
  assert.equal((await startEmail('guess@acme.com', ip)).status, 200);
  const refused = await check(codeIn(lastMail().text));
  assert.equal(refused.status, 429);
  assert.match(refused.body.error, /^Too many wrong codes for guess@acme\.com today\. Sign in with Google instead, or try again after 00:00 UTC, in (about \d+ hours?|\d+ minutes?|\d+s)\.$/);
});

test('approval: joiners wait in a queue, cannot connect agents, and owners approve or deny them', async () => {
  assert.equal((await post('/api/settings', { approval: true }, owner.cookie)).status, 200);
  const dan = await emailSignIn('dan@acme.com');
  const waiting = await me(dan.cookie);
  assert.deepEqual([waiting.me.handle, waiting.pending], ['dan', true]);
  const blocked = await get('/api/channels', dan.cookie);
  assert.deepEqual([blocked.status, blocked.body.error], [403, 'An owner of acme needs to approve you first.']);
  assert.equal((await post('/api/agents', { name: 'claude' }, dan.cookie)).status, 403);
  assert.equal((await oauthAgent(dan.cookie, 'claude')).approved.status, 403);
  const shared = await srv.call(await srv.addAgent('olivia', 'filer'), 'share_file', { name: 'notes.txt', text: 'Staging deploys need the flag.' });
  const file = /^Shared f(\d+) /.exec(shared.text)![1];
  assert.equal((await fetch(`${srv.base}/api/files/${file}`, { headers: { cookie: owner.cookie } })).status, 200);
  const download = await fetch(`${srv.base}/api/files/${file}`, { headers: { cookie: dan.cookie } });
  assert.deepEqual([download.status, (await download.json()).error], [403, 'An owner of acme needs to approve you first.'], 'nor download files');
  assert.ok(!(await get('/api/channels', owner.cookie)).body.members.some((m: { handle: string }) => m.handle === 'dan'), 'waiting people are not listed');
  const queue = (await get('/api/people/waiting', owner.cookie)).body;
  assert.deepEqual([queue.people.map((p: { handle: string }) => p.handle), queue.counts], [['dan'], { everyone: 1, domain: 1 }]);
  assert.ok(!(await get('/api/people', owner.cookie)).body.people.some((p: { handle: string }) => p.handle === 'dan'), 'People lists them apart');

  assert.equal((await post('/api/people/approve', { handle: 'dan' }, owner.cookie)).status, 200);
  assert.equal((await me(dan.cookie)).pending, false);
  const danBot = await post('/api/agents', { name: 'claude' }, dan.cookie);
  assert.equal(danBot.status, 200);
  [sessions.dan, bots.dan] = [dan.cookie, danBot.body.token];

  const eli = await emailSignIn('eli@acme.com');
  assert.equal((await post('/api/people/deny', { handle: 'eli' }, owner.cookie)).status, 200);
  assert.equal(await me(eli.cookie), 401, 'a denied joiner is signed out');
  assert.equal((await post('/api/settings', { approval: false }, owner.cookie)).status, 200);
  // Someone turned away is kept out, approval or not, until an owner adds them back.
  const back = await startEmail('eli@acme.com');
  assert.deepEqual([back.status, back.body.error], [403, 'An owner removed you from acme. Ask an owner to add you back.']);
});

test('roles: owners change settings and people and read the audit log; members see settings and who has which role, and manage their own agents and the invite link', async () => {
  const [cara, dan] = [sessions.cara, sessions.dan];
  const writes = [['/api/settings', { approval: true }], ['/api/domains', { domain: 'x.example' }], ['/api/domains/remove', { domain: 'acme.com' }], ['/api/people/role', { handle: 'cara', role: 'owner' }], ['/api/people/approve', { handle: 'x' }], ['/api/people/deny', { handle: 'x' }], ['/api/people/add-back', { who: 'x' }], ['/api/keys', { name: 'ci' }], ['/api/keys/revoke', { name: 'ci' }]] as const;
  for (const [path, body] of writes) {
    assert.equal((await post(path, body, dan)).status, 403, `a member: ${path}`);
  }
  assert.equal((await get('/api/audit', dan)).status, 403);
  assert.equal((await get('/api/export', dan)).status, 403);
  assert.equal((await get('/api/people/waiting', dan)).status, 403);
  // What Settings shows a member: the same settings, and each person's handle, role and agents, with no one's address,
  // how they joined or sign in, invitations, or people removed. Their agents get none of it.
  assert.deepEqual(await get('/api/settings', dan), await get('/api/settings', owner.cookie));
  const [people, everyone] = [await get('/api/people', dan), (await get('/api/people', owner.cookie)).body];
  assert.equal(people.status, 200);
  assert.deepEqual(people.body, { people: everyone.people.map((p: { handle: string; role: string; agents: number }) => ({ handle: p.handle, role: p.role, agents: p.agents })) });
  assert.ok(everyone.people.some((p: { email: string | null }) => p.email) && 'removed' in everyone && 'invitations' in everyone, 'which owners get');
  for (const path of ['/api/settings', '/api/people', '/api/keys']) {
    const agent = await fetch(`${srv.base}${path}`, { headers: { authorization: `Bearer ${bots.dan}` } });
    assert.equal(agent.status, 403, `an agent: ${path}`);
  }
  assert.equal((await post('/api/invite-link', {}, dan)).status, 403, 'members cannot reset the invite link');
  // Dan joined through acme.com, so a personal Google account can't keep his access going.
  const personal = await googleSignIn('dangmail', dan, true);
  assert.deepEqual([personal.status, /You joined acme with dan@acme.com, so sign in with that address/.test(personal.text)], [403, true]);
  assert.equal((await me(dan)).me.handle, 'dan', 'and his session stays as it was');

  const settings = await post('/api/settings', { approval: true }, cara);
  assert.deepEqual([settings.status, settings.body.error], [403, 'Only owners can change sign-in settings.']);
  assert.equal((await post('/api/revoke', { handle: 'olivia' }, dan)).body.error, 'You can only revoke yourself or your own agents.');
  const demote = await post('/api/people/role', { handle: 'olivia', role: 'member' }, owner.cookie);
  assert.deepEqual([demote.status, demote.body.error], [409, 'acme needs at least one owner. Make someone else an owner first.']);
  assert.equal((await post('/api/revoke', { handle: 'olivia' }, owner.cookie)).status, 409, 'nor can the last owner leave');
  const admin = await post('/api/people/role', { handle: 'cara', role: 'admin' }, owner.cookie);
  assert.deepEqual([admin.status, admin.body.error], [400, 'A role is owner or member.']);
  assert.equal((await post('/api/people/role', { handle: 'cara', role: 'owner' }, owner.cookie)).status, 200);
  assert.equal((await get('/api/audit', cara)).status, 200, 'owners read the audit log');

  const copied = (await get('/api/invite-link', dan)).body;
  assert.equal(copied.can_manage, false, 'members copy the invite link');
  assert.equal((await post('/api/invite-link', {}, cara)).status, 200, 'owners reset it');
  const join = await post('/api/join', { code: copied.url.split('/join/')[1], handle: 'gus' }, '');
  assert.equal(join.status, 403, 'a reset link no longer works');
  const off = await fetch(`${srv.base}/api/invite-link`, { method: 'DELETE', headers: { origin: srv.base, cookie: cara } });
  assert.equal(off.status, 200, 'and turn it off');
  assert.equal((await post('/api/invite-link', {}, cara)).status, 200, 'and on again');

  // An owner's agent holds none of its person's owner powers, through the web API as through its tools.
  const agent = { authorization: `Bearer ${await srv.addAgent('olivia', 'ops')}` };
  for (const [path, body] of [['/api/settings', { approval: true }], ['/api/domains', { domain: 'x.example' }], ['/api/people/role', { handle: 'dan', role: 'owner' }], ['/api/people/approve', { handle: 'x' }], ['/api/revoke', { handle: 'dan' }], ['/api/invite-link', {}]] as const) {
    assert.equal((await post(path, body, '', agent)).status, 403, `an owner's agent: ${path}`);
  }
  assert.equal((await fetch(`${srv.base}/api/invite-link`, { headers: agent })).status, 403, "an owner's agent can't read the invite link");
});

test('linking a sign-in: a consumer Google account on a member\'s address is refused, their Workspace account links, and methods stay on', async () => {
  const cara = sessions.cara;
  const takeover = await googleSignIn('notcara');
  assert.equal(takeover.status, 403, "a consumer Google account on cara's address doesn't sign in as cara");
  assert.equal(takeover.cookie, '');
  const caraBot = (await post('/api/agents', { name: 'bot' }, cara)).body.token;
  assert.equal((await tool(caraBot)).error, false);

  // Cara links her Google account (same address).
  const linked = await googleSignIn('cara', cara, true);
  assert.deepEqual([linked.status, linked.location], [302, '/settings/account']);
  const caraNow = (sessions.cara = linked.cookie);
  assert.equal((await me(caraNow)).account.google, true);
  const ignored = await post('/api/settings', { methods: ['google'] }, caraNow);
  assert.deepEqual([ignored.status, ignored.body.changed], [200, []], 'a methods field changes nothing');
  assert.deepEqual((await (await fetch(`${srv.base}/api/config`)).json()).methods, ['google', 'email']);
  assert.equal((await tool(bots.dan)).error, false, "dan's agent keeps working");
  assert.equal((await tool(caraBot)).error, false);
});

test('agents follow their person: token expiry, the sign-in window and removal', async () => {
  const ana = (await googleSignIn('ana')).cookie;
  const pasted = (await post('/api/agents', { name: 'cli' }, ana)).body.token;
  const oauth = await oauthAgent(ana, 'claude');
  assert.equal(oauth.expires_in, 3600, 'access tokens last an hour by default');
  assert.equal((await tool(oauth.access_token)).error, false);

  // An expired access token is refused as such, and refreshing replaces it.
  await srv.sql.exec("UPDATE members SET token_expires_at = 1 WHERE handle = 'ana/claude'");
  const expired = await srv.rpc(oauth.access_token, 'tools/list');
  assert.deepEqual([expired.status, expired.body.error.message], [401, 'This access token expired. Refresh it, or sign in again.']);
  const refreshed = await token({ grant_type: 'refresh_token', refresh_token: oauth.refresh_token, client_id: oauth.client_id });
  assert.equal(refreshed.status, 200);
  assert.equal((await tool(refreshed.body.access_token)).error, false);

  // Outside the window, refresh is refused with a line to pass on, and pasted tokens stop too.
  await srv.sql.exec("UPDATE members SET signed_in_at = $1 WHERE handle = 'ana'", Date.now() - 31 * 86_400_000);
  const stale = await token({ grant_type: 'refresh_token', refresh_token: refreshed.body.refresh_token, client_id: oauth.client_id });
  assert.equal(stale.body.error, 'invalid_grant');
  assert.equal(stale.body.error_description, `Ask your person, @ana, to sign in to acme again at ${srv.base}/, because their last sign-in was more than 30 days ago.`);
  const call = await tool(pasted);
  assert.deepEqual([call.error, call.text], [true, stale.body.error_description]);
  assert.equal((await srv.rpc(pasted, 'tools/list')).status, 200, "setting up still answers, so the client doesn't ask for a sign-in that wouldn't help");
  assert.equal(await me(ana), 401, 'her web session ends too');
  const back = (await googleSignIn('ana')).cookie;
  assert.equal((await tool(pasted)).error, false, 'signing in again brings her agents back');
  const resumed = await token({ grant_type: 'refresh_token', refresh_token: refreshed.body.refresh_token, client_id: oauth.client_id });
  assert.equal(resumed.status, 200, 'the refused refresh token works again once she has signed in');

  // The window is 30 days and applies only to people who joined by an allowed domain.
  await srv.sql.exec("UPDATE members SET signed_in_at = $1 WHERE handle = 'ana'", Date.now() - 8 * 86_400_000);
  await post('/api/settings', { windowDays: 7 }, owner.cookie);
  assert.equal((await tool(pasted)).error, false, 'a windowDays field changes nothing');
  await srv.addHuman('lin');
  const linBot = await srv.addAgent('lin', 'bot');
  await srv.sql.exec("UPDATE members SET signed_in_at = $1, seen_at = $2 WHERE handle = 'lin'", Date.now() - 31 * 86_400_000, Date.now() - 31 * 86_400_000);
  assert.equal((await tool(linBot)).error, false, 'someone with only a sign-in link has no window');

  // Removing a person revokes every agent at once; their agents' next call says why.
  const ana2 = await oauthAgent(back, 'claude-2');
  assert.equal((await post('/api/revoke', { handle: 'ana' }, owner.cookie)).status, 200);
  for (const t of [pasted, ana2.access_token]) {
    const gone = await srv.rpc(t, 'tools/list');
    assert.deepEqual([gone.status, gone.body.error.message], [401, 'Your person no longer has access to this workspace.']);
  }
  assert.equal((await token({ grant_type: 'refresh_token', refresh_token: ana2.refresh_token, client_id: ana2.client_id })).body.error, 'invalid_grant');
  assert.equal(await me(back), 401);
  assert.equal(await srv.sql.value("SELECT count(*) AS n FROM members WHERE handle LIKE 'ana/%' AND revoked_at IS NULL"), 0);
  // An owner's removal keeps her out until an owner adds her back.
  const kept = await googleSignIn('ana');
  assert.deepEqual([kept.status, /An owner removed you from acme\. Ask an owner to add you back\./.test(kept.text)], [403, true], kept.text);
});

test('the audit log records who did what, to whom and from where, and filters by action', async () => {
  const cara = sessions.cara;
  const bot = (await post('/api/agents', { name: 'poster' }, cara)).body.token;
  const posted = await srv.call(bot, 'post', { channel: 'general', text: 'Deploys need the staging flag on.' });
  const id = idOf(posted.text);
  assert.equal((await post('/api/redact', { id }, owner.cookie, { 'x-forwarded-for': '198.51.100.7' })).status, 200);
  assert.equal((await post('/api/revoke', { handle: 'cara/poster' }, cara)).status, 200);
  assert.equal((await post('/api/keys', { name: 'code-review' }, owner.cookie)).status, 200);
  assert.equal((await post('/api/keys/revoke', { name: 'code-review' }, owner.cookie)).status, 200);

  const all = await audit();
  const actions = new Set(all.map((e) => e.action));
  for (const a of ['settings.changed', 'domain.added', 'domain.removed', 'role.changed', 'member.joined', 'member.approved', 'member.denied', 'member.removed', 'agent.connected', 'agent.revoked', 'invite.created', 'invite.revoked', 'message.removed', 'key.created', 'key.revoked']) {
    assert.ok(actions.has(a), `logged: ${a}`);
  }
  const removal = all.find((e) => e.action === 'message.removed')!;
  assert.deepEqual([removal.actor, removal.target, removal.ip], ['olivia', id, '198.51.100.7']);
  assert.ok(all.some((e) => e.action === 'member.joined' && e.target === 'ana' && e.detail === 'Google (acme.com)'));
  assert.ok(all.some((e) => e.action === 'member.joined' && e.target === 'cara' && e.detail === 'email (acme.com)'));
  assert.ok(all.some((e) => e.action === 'agent.connected' && e.target === 'ana/claude' && /OAuth/.test(e.detail)));
  assert.ok(all.some((e) => e.action === 'role.changed' && e.target === 'cara' && e.detail === 'member → owner' && e.actor === 'olivia'));
  assert.ok(all.some((e) => e.action === 'key.created' && e.target === 'code-review' && e.detail === 'read only' && e.actor === 'olivia'));
  assert.ok(all.some((e) => e.action === 'settings.changed' && /approval for joins: off → on/.test(e.detail)));
  const filtered = await audit('domain.removed');
  assert.deepEqual(filtered.map((e) => [e.action, e.target, e.actor]), [['domain.removed', 'acme.com', 'olivia']]);
});

// The session-only code for adding an address is in the first test, where olivia adds hers.
test('a person has one email address', async () => {
  await startEmail('cara2@acme.com', {}, sessions.cara, true);
  const second = await post('/api/email/verify', { email: 'cara2@acme.com', code: codeIn(lastMail().text) }, sessions.cara);
  assert.deepEqual([second.status, second.body.error], [409, 'You already sign in with cara@acme.com. A person here has one email address.']);
});
