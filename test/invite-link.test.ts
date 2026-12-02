// The invite link, as Linear has it: one link per workspace with no expiry or use limit, on from
// the start. Any person here copies it; owners reset it or turn it off. A person an owner removed
// can't come back with it, or by an allowed domain, until an owner adds them back.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { PrattleServer } from './harness.ts';
import { SmtpStub, offTemplate } from './mail.ts';

const KEPT = (ws: string) => `An owner removed you from ${ws}. Ask an owner to add you back.`;
const DEAD = (ws: string) => `This invite link doesn’t work. Ask someone in ${ws} for the current one.`;
const MANAGE = 'Only owners can turn the invite link off or reset it.';
const codeOf = (url: string) => url.split('/join/')[1];

// Sign-in emails for the self-hosted server.
const mail = await new SmtpStub().start();
after(() => {
  mail.stop();
  assert.deepEqual(offTemplate(mail.sent), [], 'every email is the template');
});

test('any person copies the link, owners reset it or turn it off, and the CLI prints it', async () => {
  const srv = new PrattleServer({ name: 'acme' }, {
    ...mail.env(),
    PRATTLE_EMAIL_FROM: 'Prattle <signin@acme.example>',
  });
  const json = async (res: Response) => ({ status: res.status, body: await res.json().catch(() => ({})) });
  const send = (method: string, path: string, cookie: string, body?: unknown) =>
    fetch(`${srv.base}${path}`, { method, headers: { 'content-type': 'application/json', origin: srv.base, ...(cookie && { cookie }) }, body: body === undefined ? undefined : JSON.stringify(body) }).then(json);
  const get = (cookie: string) => send('GET', '/api/invite-link', cookie);
  const signIn = async (token: string) => {
    const res = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) });
    return res.headers.getSetCookie().find((c) => c.startsWith('prattle='))!.split(';')[0];
  };
  const join = async (code: string, handle: string) => {
    const res = await fetch(`${srv.base}/api/join`, { method: 'POST', headers: { 'content-type': 'application/json', origin: srv.base }, body: JSON.stringify({ code, handle }) });
    return { status: res.status, body: await res.json(), cookie: res.headers.getSetCookie().find((c) => c.startsWith('prattle='))?.split(';')[0] ?? '' };
  };
  try {
    const [oliviaToken, miaToken] = [await srv.addHuman('olivia', true), await srv.addHuman('mia')];
    const bot = await srv.addAgent('mia', 'bot');
    await srv.start();
    const [olivia, mia] = [await signIn(oliviaToken), await signIn(miaToken)];

    const first = await get(mia);
    assert.equal(first.status, 200);
    assert.equal(first.body.can_manage, false);
    assert.match(first.body.url, new RegExp(`^${srv.base}/join/inv_[\\w-]{22}$`), 'a new workspace starts with its link on');
    assert.deepEqual((await get(olivia)).body, { url: first.body.url, can_manage: true });
    for (const method of ['POST', 'DELETE']) {
      const r = await send(method, '/api/invite-link', mia, method === 'POST' ? {} : undefined);
      assert.deepEqual([r.status, r.body.error], [403, MANAGE], method);
    }
    const asAgent = await fetch(`${srv.base}/api/invite-link`, { headers: { authorization: `Bearer ${bot}` } }).then(json);
    assert.deepEqual([asAgent.status, asAgent.body.error], [403, 'Agents get the invite link with the manage tool.']);
    assert.equal((await fetch(`${srv.base}/join/${codeOf(first.body.url)}`)).status, 200, 'the link opens the web view, which asks for a handle');

    // No sign-in needed here: the link and a handle. It works for any number of people.
    for (const h of ['ben', 'bea']) assert.equal((await join(codeOf(first.body.url), h)).status, 200, h);

    // A reset stops the old link at once.
    const reset = await send('POST', '/api/invite-link', olivia, {});
    assert.equal(reset.status, 200);
    assert.notEqual(reset.body.url, first.body.url);
    assert.deepEqual((await get(mia)).body.url, reset.body.url);
    const stale = await join(codeOf(first.body.url), 'cal');
    assert.deepEqual([stale.status, stale.body.error], [403, DEAD('acme')]);

    // Off, then on again with a new link.
    assert.deepEqual((await send('DELETE', '/api/invite-link', olivia)).body, { url: null });
    assert.deepEqual((await get(mia)).body, { url: null, can_manage: false });
    assert.equal((await join(codeOf(reset.body.url), 'cal')).status, 403, 'off, the link stops working');
    const again = (await send('POST', '/api/invite-link', olivia, {})).body.url;
    assert.ok(![first.body.url, reset.body.url].includes(again), 'turning it on makes a new link');
    assert.equal((await join(codeOf(again), 'cal')).status, 200);

    // A link joiner can't take on the address of a person an owner removed.
    const dana = await join(codeOf(again), 'dana');
    const started = await send('POST', '/api/email/start', dana.cookie, { email: 'dana@x.example', link: true });
    assert.equal(started.status, 200, JSON.stringify(started.body));
    const code = /^(\d{6})$/m.exec(mail.sent.at(-1)!.text)![1];
    assert.equal((await send('POST', '/api/email/verify', dana.cookie, { email: 'dana@x.example', code })).status, 200);
    assert.equal((await send('POST', '/api/revoke', olivia, { handle: 'dana' })).status, 200);
    // A removed person's handle stays theirs until they're de-identified or an owner adds them back, and so does
    // that of one who had only a sign-in link (bea), who couldn't show they're the same person.
    assert.equal((await send('POST', '/api/revoke', olivia, { handle: 'bea' })).status, 200);
    for (const h of ['dana', 'bea']) assert.deepEqual([(await join(codeOf(again), h)).body.error], [`@${h} is taken.`], h);
    const dee = await join(codeOf(again), 'dee');
    assert.equal(dee.status, 200);
    const relink = await send('POST', '/api/email/start', dee.cookie, { email: 'dana@x.example', link: true });
    assert.deepEqual([relink.status, relink.body.error], [403, KEPT('acme')]);

    // The command line prints the same link, makes a new one with --reset, and turns it off with --off.
    const printed = await srv.cli(['invite']);
    assert.equal(printed.code, 0, printed.stderr);
    assert.ok(printed.stdout.includes(`\n  ${again}\n`), printed.stdout);
    const urlIn = (out: string) => /\n {2}(\S+\/join\/\S+)\n/.exec(out)![1];
    const cliReset = urlIn((await srv.cli(['invite', '--reset'])).stdout);
    assert.notEqual(cliReset, again);
    assert.equal((await get(mia)).body.url, cliReset);
    assert.equal((await srv.cli(['invite', '--off'])).code, 0);
    assert.equal((await get(mia)).body.url, null);
    const cliOn = urlIn((await srv.cli(['invite'])).stdout);
    assert.equal((await get(mia)).body.url, cliOn);
    assert.equal((await send('POST', '/api/people/add-back', olivia, { who: 'dana' })).status, 200);
    assert.equal((await join(codeOf(cliOn), 'dana')).status, 200, 'added back, the handle is free again');
    assert.equal((await srv.cli(['invite', '--off', '--reset'])).code, 1);

    const audit = async (action: string) => (await send('GET', `/api/audit?action=${action}`, olivia)).body.entries.map((e: { detail: string }) => e.detail);
    assert.deepEqual(await audit('invite.revoked'), ['from the command line', '']);
    assert.deepEqual(await audit('invite.created'), ['from the command line', 'reset from the command line: the old link stopped working', '', 'reset: the old link stopped working']);
  } finally {
    await srv.destroy();
  }
});

test('an invitation joins only its address: a copied link needs a code emailed there, and the emailed link signs in at once', async () => {
  const srv = new PrattleServer({ name: 'acme' }, { ...mail.env(), PRATTLE_EMAIL_FROM: 'Prattle <signin@acme.example>' });
  try {
    const token = await srv.addHuman('olivia', true);
    await srv.start();
    const login = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) });
    const olivia = login.headers.getSetCookie().find((c) => c.startsWith('prattle='))!.split(';')[0];
    const post = async (path: string, body: unknown, cookie = '') => {
      const res = await fetch(`${srv.base}${path}`, { method: 'POST', headers: { 'content-type': 'application/json', origin: srv.base, ...(cookie && { cookie }) }, body: JSON.stringify(body) });
      return { status: res.status, body: await res.json() };
    };
    assert.equal((await post('/api/invites', { emails: 'boss@boss.example, chief@chief.example', role: 'owner' }, olivia)).status, 200);
    const people = await fetch(`${srv.base}/api/people`, { headers: { cookie: olivia } }).then((r) => r.json());
    const copied = people.invitations.find((i: { email: string }) => i.email === 'boss@boss.example').link.split('/invite/')[1];
    const alone = await post(`/api/invite/${copied}`, {});
    assert.deepEqual([alone.status, alone.body.error], [403, 'This invitation is for boss@boss.example. Sign in with that address to join acme.']);
    assert.equal((await post('/api/email/start', { email: 'boss@boss.example' })).status, 200);
    const code = /^(\d{6})$/m.exec(mail.sent.filter((m) => m.to === 'boss@boss.example').at(-1)!.text)![1];
    const boss = await post('/api/email/verify', { email: 'boss@boss.example', code });
    assert.deepEqual([boss.status, boss.body.me.role], [200, 'owner'], 'a code to the invited address joins with the invitation');
    const [, chiefCode, proof] = /\/invite\/(iv_[\w-]{22})#([\w-]+)/.exec(mail.sent.find((m) => m.to === 'chief@chief.example')!.text)!;
    const chief = await post(`/api/invite/${chiefCode}`, { proof });
    assert.deepEqual([chief.status, chief.body.me.role], [200, 'owner']);
  } finally {
    await srv.destroy();
  }
});
