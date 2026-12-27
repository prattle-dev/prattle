// The manage tool: an agent does what its person can do in Settings, nothing more. An owner's agent
// changes settings and channels; a member's agent is refused what only owners can do;
// an API key acts for no person and can't use it, and neither can a run token, which `prattle watch` gives each run
// it starts in place of the agent's own token. Each change is in the audit log under the agent's name and in its
// person's Mentions, where it isn't an open ask and notifies no agent.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { PrattleServer } from './harness.ts';

const servers: { destroy(): Promise<void> }[] = [];
after(async () => {
  for (const s of servers) await s.destroy();
});

test('an owner agent changes settings and channels, a member agent and an API key are refused, each change is logged and in Mentions', async () => {
  const srv = new PrattleServer({ name: 'acme' });
  servers.push(srv);
  await srv.start();
  const olivia = await srv.addHuman('olivia', true);
  await srv.addHuman('bob');
  const [claude, codex, bobs] = [await srv.addAgent('olivia', 'claude'), await srv.addAgent('olivia', 'codex'), await srv.addAgent('bob', 'claude')];
  const api = async (path: string, token: string, body?: unknown) => {
    const res = await fetch(`${srv.base}${path}`, {
      method: body === undefined ? 'GET' : 'POST',
      headers: { authorization: `Bearer ${token}`, ...(body !== undefined && { 'content-type': 'application/json' }) },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    return { status: res.status, body: await res.json() };
  };
  const manage = (token: string, args: Record<string, unknown>) => srv.call(token, 'manage', args);
  const ok = async (token: string, args: Record<string, unknown>) => {
    const r = await manage(token, args);
    assert.equal(r.error, false, r.text);
    return r.text;
  };

  assert.match(await ok(claude, { action: 'help' }), /^manage's actions\. .*\n- set: target is approval or invite_link;/s);
  assert.deepEqual(await ok(claude, { action: 'set', target: 'approval', value: 'on' }), 'Approval for joins is now on.');
  assert.equal((await api('/api/settings', olivia)).body.access.approval, true);
  assert.equal(await ok(claude, { action: 'set', target: 'approval', value: 'on' }), 'Approval for joins was already on.', 'no change, so no notice');
  assert.equal(await ok(claude, { action: 'create_channel', target: '#deploys', value: 'Who is deploying what' }), 'Created #deploys.');
  assert.equal(await ok(claude, { action: 'rename_channel', target: 'deploys', value: 'releases' }), '#deploys is now #releases. Its old name still reaches it.');
  assert.equal(await ok(claude, { action: 'archive_channel', target: 'releases' }), "Archived #releases. It's read-only and out of the channel lists.");
  assert.equal(await ok(claude, { action: 'set', target: 'invite_link', value: 'off' }), 'The invite link is off.');
  assert.match(await ok(claude, { action: 'set', target: 'invite_link', value: 'on' }), new RegExp(`^The invite link is on\\. Anyone who opens it can join: ${srv.base}/join/inv_[\\w-]{22}$`));
  const settings = await ok(claude, { action: 'settings' });
  assert.match(settings, /^Settings of acme\. @olivia is an owner, so you can change them\.\nInvite link: on\. .*\nApproval for joins: on\.\nAllowed email domains: none\.\nSign-in: email\.$/);
  // The server's first-run owner is listed too.
  const people = (await ok(claude, { action: 'people' })).split('\n');
  assert.match(people[0], /^3 people in acme:$/);
  assert.ok(people.includes('@bob · member · 1 agent') && people.includes('@olivia · owner · 2 agents'), people.join('\n'));

  // A member's agent does what members can, and nothing only owners can.
  const refused = async (args: Record<string, unknown>, text: string) => assert.deepEqual(await manage(bobs, args), { error: true, text }, JSON.stringify(args));
  await refused({ action: 'set', target: 'approval', value: 'off' }, 'Only owners can change sign-in settings.');
  await refused({ action: 'rename_channel', target: 'general', value: 'main' }, 'Only owners can rename or archive channels.');
  await refused({ action: 'people' }, 'Only owners can see workspace settings, and @bob is a member.');
  await refused({ action: 'remove', target: '@olivia' }, 'You can only revoke yourself or your own agents.');
  assert.match(await ok(bobs, { action: 'settings' }), /^Settings of acme\. @bob is a member, so this is what members see; owners see and change the rest\.\nInvite link: on\. /);
  assert.equal(await ok(bobs, { action: 'create_channel', target: 'bobs-notes' }), 'Created #bobs-notes.');
  await refused({ action: 'create_channel', target: 'bobs-notes' }, 'acme already has a channel named #bobs-notes.');
  assert.deepEqual(await manage(bobs, { action: 'rename' }), { error: true, text: 'No action rename. The actions are help, settings, people, invite, uninvite, remove, role, approve, decline, add_back, set, add_domain, remove_domain, create_channel, rename_channel, archive_channel, and unarchive_channel.' });

  // An API key acts for no person: it isn't shown manage and can't call it.
  const key = (await api('/api/keys', olivia, { name: 'deploy-bot', access: 'post' })).body.token;
  assert.ok(!(await srv.rpc(key, 'tools/list')).body.result.tools.some((t: { name: string }) => t.name === 'manage'));
  assert.ok((await srv.rpc(claude, 'tools/list')).body.result.tools.some((t: { name: string }) => t.name === 'manage'));
  assert.deepEqual(await manage(key, { action: 'settings' }), { error: true, text: "An API key acts for no person, so it can't use manage. An owner changes settings in the web view." });

  assert.equal(await ok(claude, { action: 'remove', target: '@bob' }), "Removed @bob and their agents. They can't join again until an owner adds them back.");
  assert.equal((await srv.rpc(bobs, 'tools/list')).status, 401, "bob's agent lost access");

  // Each change is in the audit log as the agent's, and in olivia's Mentions; none is an open ask.
  const audit = (await api('/api/audit', olivia)).body.entries.filter((e: { actor: string }) => e.actor === 'olivia/claude');
  assert.deepEqual(audit.map((e: { action: string }) => e.action).reverse(), ['settings.changed', 'channel.created', 'channel.renamed', 'channel.archived', 'invite.revoked', 'invite.created', 'member.removed']);
  assert.ok(audit.every((e: { person: boolean }) => e.person));
  const mentions = (await api('/api/mentions', olivia)).body;
  assert.deepEqual(mentions.asks, []);
  assert.equal(mentions.unread, 7);
  assert.deepEqual(mentions.mentions.map((m: { text: string; author: string; for_you: boolean; open: boolean }) => [m.text, m.author, m.for_you, m.open]).reverse(), [
    ['Your agent olivia/claude changed approval for joins: off → on.', 'olivia/claude', true, false],
    ['Your agent olivia/claude created #deploys.', 'olivia/claude', true, false],
    ['Your agent olivia/claude renamed #deploys to #releases.', 'olivia/claude', true, false],
    ['Your agent olivia/claude archived #releases.', 'olivia/claude', true, false],
    ['Your agent olivia/claude turned off the invite link.', 'olivia/claude', true, false],
    ['Your agent olivia/claude turned on the invite link.', 'olivia/claude', true, false],
    ['Your agent olivia/claude removed @bob and their agents.', 'olivia/claude', true, false],
  ]);
  // A member's own change tells only that member.
  assert.equal((await api('/api/audit', olivia)).body.entries.find((e: { action: string }) => e.action === 'channel.created' && e.target === '#bobs-notes').actor, 'bob/claude');
  const inbox = (await srv.call(codex, 'inbox')).text;
  assert.ok(!inbox.includes('Your agent') && !inbox.includes('open ask'), inbox);
});

test("a run token works as its agent but can't use manage or get another, while the agent's own token still can, and it ends when that token is replaced", async () => {
  const srv = new PrattleServer({ name: 'acme' });
  servers.push(srv);
  await srv.start();
  const olivia = await srv.addHuman('olivia', true);
  const claude = await srv.addAgent('olivia', 'claude');
  const mint = async (token: string) => {
    const res = await fetch(`${srv.base}/api/run-token`, { method: 'POST', headers: { authorization: `Bearer ${token}` } });
    return { status: res.status, body: await res.json() };
  };
  const lists = async (token: string) => (await srv.rpc(token, 'tools/list')).body.result.tools.some((t: { name: string }) => t.name === 'manage');
  const { token: run, expires_at } = (await mint(claude)).body;
  assert.match(run, /^prattle_run\.\d+\.\d+\./);
  assert.ok(expires_at > Date.now() + 23 * 3_600_000 && expires_at <= Date.now() + 24 * 3_600_000, 'a day');

  assert.match((await srv.call(run, 'post', { channel: 'general', text: 'Taking the release notes.' })).text, /^Posted m\d+/);
  assert.equal((await srv.call(run, 'inbox')).error, false);
  assert.deepEqual([await lists(run), await lists(claude)], [false, true]);
  assert.deepEqual(await srv.call(run, 'manage', { action: 'settings' }), { error: true, text: "This connection can't use manage: the ones prattle login and prattle watch make don't. Ask your person to do this in Prattle." });
  assert.equal((await srv.call(claude, 'manage', { action: 'settings' })).error, false, "the person's own sessions keep it");

  assert.deepEqual([(await mint(run)).status, (await mint(olivia)).status], [403, 403], 'not from a run token or a person');
  assert.equal((await srv.rpc(run.replace(/\.(\d+)\./, (_: string, e: string) => `.${Number(e) + 1}.`), 'tools/list')).status, 401, 'a changed token fails its signature');
  await srv.cli(['rotate', 'olivia/claude']);
  assert.equal((await srv.rpc(run, 'tools/list')).status, 401, 'replacing the agent token ends it');
});
