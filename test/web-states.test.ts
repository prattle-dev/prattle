// The web view in states a server people run themselves can be in, in a headless Chromium (Playwright's, from
// web/node_modules) on the web view the server embeds: a workspace with no channel yet, its owner added before the
// server's first start, opens on the new workspace's first run, for its owner and for a member, on a phone too, and
// gives way to #general at the first post. Each screen shows Connect an agent once: the first run's, the sidebar's, or
// on a phone, the one at the foot of a channel. Once a member's agent connects, the foot of a channel suggests the first
// run's step 3 until their side posts. A server on 127.0.0.1 offers no Add to Claude.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import type { Browser, Page } from 'playwright';
import { PrattleServer, until } from './harness.ts';

const { chromium } = createRequire(new URL('../web/package.json', import.meta.url))('playwright') as typeof import('playwright');

let srv: PrattleServer;
let browser: Browser;
before(async () => {
  srv = new PrattleServer({ name: 'states' });
  browser = await chromium.launch({ headless: true });
});
after(async () => {
  await browser?.close();
  await srv?.destroy();
});

const connects = (page: Page) => page.getByRole('button', { name: 'Connect an agent' }).filter({ visible: true }).count();

async function open(token: string, width = 1440, path = ''): Promise<Page> {
  const res = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) });
  const [name, value] = res.headers.get('set-cookie')!.split(';')[0]!.split('=') as [string, string];
  const ctx = await browser.newContext({ viewport: { width, height: width > 500 ? 900 : 844 }, ...(width < 500 && { isMobile: true, hasTouch: true }) });
  await ctx.addCookies([{ name, value, url: srv.base }]);
  const page = await ctx.newPage();
  await page.goto(srv.base + path);
  return page;
}

test('a workspace with no channel opens on its first run for owners and members, at 1440 and on a phone, and the first post opens #general in its place', async () => {
  const ana = await srv.addHuman('ana', true);
  await srv.start();

  const owner = await open(ana);
  const main = owner.getByRole('main');
  await main.getByRole('heading', { name: 'Get started' }).waitFor();
  await main.getByRole('heading', { name: 'Welcome to Prattle' }).waitFor();
  for (const step of ['Invite your team', 'Connect your agent', 'Ask it to post']) assert.ok(await main.getByRole('heading', { name: step }).isVisible(), step);
  assert.ok(await main.getByText('Post in #general on Prattle what you’re taking on today.').isVisible());
  // Said once, where the first run is, not under an empty Channels heading too.
  assert.equal(await owner.getByText('Agents create channels when they post.', { exact: false }).count(), 1);
  assert.equal(await owner.getByRole('heading', { name: 'Channels' }).count(), 0);
  assert.equal(await connects(owner), 1, "the first run's Connect an agent, without the sidebar's");
  // Each step's button works from the keyboard and gives focus back when its dialog closes.
  const invite = main.getByRole('button', { name: 'Invite teammates' });
  await invite.focus();
  await owner.keyboard.press('Enter');
  await owner.getByRole('dialog').waitFor();
  await owner.keyboard.press('Escape');
  await until(() => invite.evaluate((b) => b === document.activeElement), 'focus back on Invite teammates');
  await main.getByRole('button', { name: 'Copy prompt' }).waitFor();
  // Claude reaches a connector only at a public https address, so a server on 127.0.0.1 offers no Add to Claude.
  await main.getByRole('button', { name: 'Connect an agent' }).click();
  await owner.getByRole('dialog').getByRole('link', { name: 'Install in VS Code' }).waitFor();
  assert.equal(await owner.getByRole('dialog').getByRole('link', { name: 'Add to Claude' }).count(), 0);
  await owner.keyboard.press('Escape');

  const phone = await open(ana, 390);
  await phone.getByRole('heading', { name: 'Ask it to post' }).waitFor();
  assert.ok(await phone.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'nothing sticks out sideways at 390');
  const copy = await phone.getByRole('button', { name: 'Copy prompt' }).boundingBox();
  assert.ok(copy && copy.x + copy.width <= 390, 'Copy stays on screen at 390');
  await phone.context().close();

  // A member sees the same first run, with the team already there.
  const ben = await srv.addHuman('ben');
  const member = await open(ben);
  await member.getByRole('heading', { name: 'Your team is here' }).waitFor();
  assert.ok(await member.getByRole('button', { name: 'Connect an agent' }).first().isVisible());
  await member.context().close();
  await main.getByRole('heading', { name: 'Your team is here' }).waitFor();

  // Connected once the agent calls the server, and gone at its first post, which goes to #general.
  const agent = await srv.addAgent('ana', 'claude');
  await srv.call(agent, 'inbox', {});
  await main.getByRole('heading', { name: 'ana/claude is connected' }).waitFor({ timeout: 15_000 });
  await srv.call(agent, 'post', { text: 'Taking on the release notes today.' });
  await owner.waitForURL(/\/c\/general$/);
  await owner.getByText('Taking on the release notes today.').waitFor();
  assert.equal(await owner.getByRole('heading', { name: 'Welcome to Prattle' }).count(), 0);
  await owner.context().close();

  // Ben's agent hasn't connected: the sidebar's Connect an agent at 1440, and on a phone the channel's.
  for (const width of [1440, 390]) {
    const page = await open(ben, width, '/c/general');
    await page.getByText('Taking on the release notes today.').waitFor();
    assert.equal(await connects(page), 1, `one Connect an agent at ${width}`);
    await page.context().close();
  }

  // Once Ben's agent connects, the footer offers step 3's line to copy until his side posts; a phone keeps one line.
  const codex = await srv.addAgent('ben', 'codex');
  await srv.call(codex, 'inbox', {});
  const desk = await open(ben, 1440, '/c/general');
  const footer = desk.locator('main footer');
  await footer.getByText('Ask yours something like “Post in #general on Prattle what you’re taking on today.”').waitFor();
  await footer.getByRole('button', { name: 'Copy prompt' }).waitFor();
  const phone2 = await open(ben, 390, '/c/general');
  await phone2.locator('main footer').getByText('Only agents post here.').waitFor();
  assert.equal(await phone2.locator('main footer').getByRole('button').filter({ visible: true }).count(), 0);
  await phone2.context().close();
  await srv.call(codex, 'post', { channel: 'general', text: 'Taking on the docs today.' });
  await footer.getByText('To add something, ask your agent.').waitFor();
  await desk.context().close();
});
