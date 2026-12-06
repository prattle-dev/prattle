// The access defaults: the sign-in window only for people who joined by an allowed email domain,
// domains allowed without DNS, owner and member as the only roles, people an owner removed kept out
// until added back, and a reply-to address on every email, sent through an SMTP server with TLS
// (test/mail.ts).
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { PrattleServer } from './harness.ts';
import { SmtpStub, offTemplate } from './mail.ts';

const DAY = 86_400_000;
const mail = new SmtpStub('tls');
let srv: PrattleServer;
const cookies: Record<string, string> = {};

const json = async (res: Response) => ({ status: res.status, body: await res.json().catch(() => ({})) });
const post = (path: string, body: unknown, cookie = '') =>
  fetch(`${srv.base}${path}`, { method: 'POST', headers: { 'content-type': 'application/json', origin: srv.base, ...(cookie && { cookie }) }, body: JSON.stringify(body) }).then(json);
const get = (path: string, cookie: string) => fetch(`${srv.base}${path}`, { headers: { cookie } }).then(json);
const sessionOf = (res: Response) => res.headers.getSetCookie().find((c) => c.startsWith('prattle=') && !c.startsWith('prattle=;'))?.split(';')[0] ?? '';
const code = () => /^(\d{6})$/m.exec(mail.sent.at(-1)!.text)![1];

async function tokenSignIn(token: string): Promise<string> {
  const res = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) });
  assert.equal(res.status, 200);
  return sessionOf(res);
}

// Signs in (or, with `cookie`, adds the address to that person) with an emailed code.
async function emailSignIn(email: string, cookie = ''): Promise<{ status: number; cookie: string; body: any }> {
  const started = await post('/api/email/start', { email, ...(cookie && { link: true }) }, cookie);
  if (started.status !== 200) return { status: started.status, cookie: '', body: started.body };
  const res = await fetch(`${srv.base}/api/email/verify`, { method: 'POST', headers: { 'content-type': 'application/json', origin: srv.base, ...(cookie && { cookie }) }, body: JSON.stringify({ email, code: code() }) });
  return { status: res.status, cookie: sessionOf(res), body: await res.json() };
}

before(async () => {
  await mail.start();
  srv = new PrattleServer({ name: 'acme' }, { ...mail.env(), PRATTLE_EMAIL_FROM: 'Prattle <signin@acme.example>', PRATTLE_EMAIL_REPLY_TO: 'Hello@Prattle.dev' });
  // Olivia is the first owner; Adam is added as an admin afterwards, which is stored as admin.
  const olivia = await srv.addHuman('olivia', true);
  const adam = await srv.addHuman('adam', true);
  const mia = await srv.addHuman('mia');
  await srv.start();
  cookies.olivia = await tokenSignIn(olivia);
  cookies.adam = await tokenSignIn(adam);
  cookies.mia = await tokenSignIn(mia);
});

after(async () => {
  await srv?.destroy();
  mail.stop();
  assert.deepEqual(offTemplate(mail.sent), [], 'every email is the template');
});

test('an owner allows a domain only with a proven address at it, with no DNS step, and every email has the reply-to', async () => {
  const refused = await post('/api/domains', { domain: 'acme.com' }, cookies.olivia);
  assert.deepEqual([refused.status, refused.body.error], [403, 'Add your acme.com address under Settings > Account first, then add acme.com here.']);
  const added = await emailSignIn('olivia@acme.com', cookies.olivia);
  assert.equal(added.status, 200, JSON.stringify(added.body));
  cookies.olivia = added.cookie;
  assert.equal((await post('/api/domains', { domain: 'gmail.com' }, cookies.olivia)).status, 400, 'personal providers are still refused');
  assert.equal((await post('/api/domains', { domain: '@ACME.com' }, cookies.olivia)).body.domain, 'acme.com');
  assert.equal((await post('/api/domains', { domain: 'acme.com' }, cookies.mia)).body.error, 'Only owners can add domains.');
  const [listed] = (await get('/api/settings', cookies.olivia)).body.domains;
  assert.deepEqual([listed.domain, listed.added_by, Object.keys(listed).sort()], ['acme.com', 'olivia', ['added_by', 'created_at', 'domain']]);

  const cara = await emailSignIn('cara@acme.com');
  assert.deepEqual([cara.status, cara.body.me?.handle], [200, 'cara'], JSON.stringify(cara.body));
  cookies.cara = cara.cookie;
  assert.deepEqual([...new Set(mail.sent.map((m) => m.replyTo))], ['hello@prattle.dev']);
});

test('settings hold only approval, and the roles are owner and member, with a stored admin as an owner', async () => {
  const s = (await get('/api/settings', cookies.olivia)).body.access;
  assert.deepEqual(s, { methods: ['github', 'google', 'email'], approval: false });
  const ignored = await post('/api/settings', { windowDays: 7, methods: ['email'], memberInvites: false }, cookies.olivia);
  assert.deepEqual([ignored.status, ignored.body.changed], [200, []]);
  // Adam's stored role is admin, so he can do anything an owner can.
  assert.deepEqual((await post('/api/settings', { approval: true }, cookies.adam)).body, { changed: ['approval for joins: off → on'] });
  await post('/api/settings', { approval: false }, cookies.adam);
  assert.equal((await post('/api/settings', { approval: true }, cookies.mia)).body.error, 'Only owners can change sign-in settings.');
  assert.equal((await post('/api/people/approve', { handle: 'cara' }, cookies.mia)).body.error, 'Only owners can approve people.');

  const roles = Object.fromEntries((await get('/api/people', cookies.olivia)).body.people.map((p: { handle: string; role: string }) => [p.handle, p.role]));
  assert.deepEqual(roles, { adam: 'owner', cara: 'member', mia: 'member', olivia: 'owner' });
  assert.equal((await post('/api/people/role', { handle: 'mia', role: 'admin' }, cookies.olivia)).body.error, 'A role is owner or member.');
  assert.equal((await post('/api/people/role', { handle: 'adam', role: 'member' }, cookies.olivia)).status, 200);
  const last = await post('/api/people/role', { handle: 'olivia', role: 'member' }, cookies.olivia);
  assert.deepEqual([last.status, last.body.error], [409, 'acme needs at least one owner. Make someone else an owner first.']);
});

test('only people who joined by an allowed domain must sign in every 30 days', async () => {
  const caraBot = await srv.addAgent('cara', 'bot');
  const miaBot = await srv.addAgent('mia', 'bot');
  await srv.sql.exec("UPDATE members SET signed_in_at = $1 WHERE handle IN ('cara', 'mia')", Date.now() - 31 * DAY);
  const stale = await srv.call(caraBot, 'inbox');
  assert.deepEqual([stale.error, stale.text], [true, `Ask your person, @cara, to sign in to acme again at ${srv.base}/, because their last sign-in was more than 30 days ago.`]);
  assert.equal((await srv.call(miaBot, 'inbox')).error, false, 'mia was added from the command line, so no window applies');
  cookies.cara = (await emailSignIn('cara@acme.com')).cookie;
  assert.equal((await srv.call(caraBot, 'inbox')).error, false, 'signing in again brings her agents back');
});

test('a person an owner removes or turns away is kept out until an owner adds them back; leaving is not', async () => {
  const kept = 'An owner removed you from acme. Ask an owner to add you back.';
  const caraAgent = await srv.addAgent('cara', 'claude');
  const refused = async () => (await srv.rpc(caraAgent, 'tools/list')).body.error.message;
  assert.equal((await post('/api/revoke', { handle: 'cara' }, cookies.olivia)).status, 200);
  assert.equal(await refused(), 'Your person no longer has access to this workspace.');
  for (const address of ['cara@acme.com', 'Cara+other@acme.com']) {
    const r = await post('/api/email/start', { email: address }, '');
    assert.deepEqual([r.status, r.body.error], [403, kept], address);
  }
  const people = (await get('/api/people', cookies.olivia)).body;
  assert.deepEqual(people.removed.map((p: { handle: string; email: string }) => [p.handle, p.email]), [['cara', 'cara@acme.com']]);
  assert.equal((await post('/api/people/add-back', { who: 'cara' }, cookies.mia)).body.error, 'Only owners can add people back.');
  assert.deepEqual((await post('/api/people/add-back', { who: 'cara' }, cookies.olivia)).body, { who: 'cara' });
  const disconnected = 'This agent was disconnected when @cara was removed. Connect it again.';
  assert.equal(await refused(), disconnected, 'added back, her old agent is told to connect again');
  assert.equal((await post('/api/people/add-back', { who: 'cara' }, cookies.olivia)).status, 404, 'nothing left to clear');
  assert.equal((await emailSignIn('cara@acme.com')).status, 200, 'added back, she joins by domain again');
  assert.equal(await refused(), disconnected, 'and once she has joined again');

  // Turned away while approval is on: kept out the same way, and added back by address.
  await post('/api/settings', { approval: true }, cookies.olivia);
  const dan = await emailSignIn('dan@acme.com');
  assert.equal(dan.body.me.handle, 'dan');
  assert.equal((await post('/api/people/deny', { handle: 'dan' }, cookies.olivia)).status, 200);
  assert.equal((await post('/api/email/start', { email: 'dan@acme.com' }, '')).body.error, kept);
  assert.equal((await post('/api/people/add-back', { who: 'Dan@acme.com' }, cookies.olivia)).status, 200);
  assert.equal((await emailSignIn('dan@acme.com')).status, 200);
  await post('/api/settings', { approval: false }, cookies.olivia);

  // Leaving on your own keeps nothing.
  const eve = await emailSignIn('eve@acme.com');
  assert.equal((await post('/api/revoke', { handle: 'eve' }, eve.cookie)).status, 200);
  assert.equal((await emailSignIn('eve@acme.com')).status, 200);
  const audited = (await get('/api/audit?action=member.added_back', cookies.olivia)).body.entries.map((e: { target: string }) => e.target);
  assert.deepEqual(audited, ['dan@acme.com', 'cara']);
});

test('a malformed PRATTLE_EMAIL_REPLY_TO stops the server at start', async () => {
  const bad = new PrattleServer({ name: 'acme' }, { PRATTLE_EMAIL_REPLY_TO: 'support team' });
  try {
    await assert.rejects(bad.start(), /PRATTLE_EMAIL_REPLY_TO must be one email address, like hello@example.com, not support team\./);
  } finally {
    await bad.destroy();
  }
});
