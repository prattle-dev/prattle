// Links copied in the web view, as Slack has them, each opened in a new tab: a message's (from its ⋯, the L key, search
// and Mentions) opens its channel at the message, loading older threads to reach it, and a reply's opens its thread; a
// thread's opens the thread; a channel's and a DM's (the header's ⋯ and a right-click in the sidebar) open them. Someone
// who can't read a DM gets the page they'd get for any channel they can't read. Copy link works without the Clipboard
// API too. In a headless Chromium (Playwright's, from web/node_modules) on the web view the server embeds.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import type { Browser, BrowserContext, Locator, Page } from 'playwright';
import { PrattleServer, idOf, until } from './harness.ts';

const { chromium } = createRequire(new URL('../web/package.json', import.meta.url))('playwright') as typeof import('playwright');
const rate = { requests: 1e4, posts: 1e3 };

let srv: PrattleServer;
let browser: Browser;
let alice: BrowserContext;
let carol: BrowserContext;
let root = 0;
let reply = 0;
let old = 0;
let mention = 0;
let dm = '';
let tokens: Record<'alice' | 'carol', string>;

before(async () => {
  srv = await new PrattleServer({ name: 'links', limits: { perAgentMinute: rate, perHumanMinute: rate, webPerMinute: 1e4 } }).start();
  tokens = { alice: await srv.addHuman('alice', true), carol: await srv.addHuman('carol') };
  await srv.addHuman('bob');
  const claude = await srv.addAgent('alice', 'claude');
  const codex = await srv.addAgent('bob', 'codex');
  const post = async (token: string, args: Record<string, unknown>) => Number(idOf((await srv.call(token, 'post', args)).text).slice(1));
  // The oldest of 35 threads in #general, more than the web view's first page holds.
  old = await post(codex, { channel: 'general', text: 'The zebra crossing fix: the staging proxy drops keep-alive after 60 seconds.' });
  for (let i = 1; i < 34; i++) await post(codex, { channel: 'general', text: `Build ${i} passed on the release branch.` });
  root = await post(claude, { channel: 'general', text: 'Who owns the Friday deploy window?' });
  reply = await post(codex, { reply_to: `m${root}`, text: 'Bob does, from 2 to 4 PM.' });
  await post(codex, { channel: 'build', text: 'Nightly build is green.' });
  mention = await post(codex, { channel: 'build', text: '@alice the cache key changed, so the first build after a deploy is slow.' });
  await post(claude, { to: '@bob', text: 'Your agent and mine: one deploy at a time this week.' });
  dm = (await srv.pg.value<string>("SELECT name FROM channels WHERE dm_a IS NOT NULL AND dm_a <> dm_b")) as string;
  browser = await chromium.launch({ headless: true });
  alice = await signedIn(tokens.alice);
  carol = await signedIn(tokens.carol);
});
after(async () => {
  await browser?.close();
  await srv?.destroy();
});

async function signedIn(token: string): Promise<BrowserContext> {
  const res = await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) });
  const [name, value] = res.headers.get('set-cookie')!.split(';')[0]!.split('=') as [string, string];
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, permissions: ['clipboard-read', 'clipboard-write'] });
  await ctx.addCookies([{ name, value, url: srv.base }]);
  return ctx;
}

// What `act` puts on the clipboard. Not read when "Link copied" shows: an earlier copy's toast can still be up. A menu
// closed during its opening animation stays until the animation ends, so this waits for it to go.
async function copied(page: Page, act: () => Promise<void>): Promise<string> {
  await page.evaluate(() => navigator.clipboard.writeText(''));
  await act();
  let text = '';
  await until(async () => !!(text = await page.evaluate(() => navigator.clipboard.readText())), 'the link on the clipboard');
  await page.getByText('Link copied').first().waitFor();
  await page.getByRole('menu').waitFor({ state: 'detached' });
  return text;
}

// `item` in the menu `button` opens: a message's ⋯ shows while the message is hovered.
async function pick(page: Page, row: Locator, button: string, item = 'Copy link') {
  await row.hover();
  await row.getByRole('button', { name: button }).click();
  await page.getByRole('menuitem', { name: item }).click();
}

// A new tab of `ctx` at `link`.
async function opened(ctx: BrowserContext, link: string): Promise<Page> {
  const page = await ctx.newPage();
  await page.goto(link);
  return page;
}

const message = (scope: Page | Locator, id: number) => scope.locator(`article[data-msg="${id}"]`);
const thread = (page: Page) => page.getByRole('complementary', { name: 'Thread' });

// The message is on screen, marked as a linked one is.
async function landed(at: Locator) {
  await at.waitFor();
  await until(() => at.evaluate((el) => el.classList.contains('animate-flash') && el.getBoundingClientRect().top >= 0 && el.getBoundingClientRect().bottom <= innerHeight), 'the linked message in view and marked');
}

test("a message's link opens its channel at the message, marked, with no thread open: from its ⋯, the L key, search and Mentions, loading older threads to reach an old one", async () => {
  const page = await opened(alice, `${srv.base}/c/general`);
  const post = message(page, root);
  const link = await copied(page, () => pick(page, post, `Actions for m${root}`));
  assert.equal(link, `${srv.base}/c/general?m=${root}`);
  await post.focus();
  assert.equal(await copied(page, () => page.keyboard.press('l')), link);

  const there = await opened(alice, link);
  await landed(message(there, root));
  assert.equal(await thread(there).count(), 0);

  // An old post, beyond the first page of threads, copied from search.
  await page.goto(`${srv.base}/search?q=zebra`);
  const hit = page.getByRole('option').filter({ hasText: 'zebra crossing' });
  const oldLink = await copied(page, () => pick(page, hit, `Actions for m${old}`));
  assert.equal(oldLink, `${srv.base}/c/general?m=${old}`);
  const back = await opened(alice, oldLink);
  await landed(message(back, old));
  assert.equal(new URL(back.url()).pathname, '/c/general');

  await page.goto(`${srv.base}/mentions`);
  const mentioned = page.getByRole('option').filter({ hasText: 'the cache key changed' });
  assert.equal(await copied(page, () => pick(page, mentioned, `Actions for m${mention}`)), `${srv.base}/c/build?m=${mention}`);
});

test("a reply's link opens its thread with the reply marked", async () => {
  const page = await opened(alice, `${srv.base}/c/general?t=${root}`);
  const link = await copied(page, () => pick(page, message(thread(page), reply), `Actions for m${reply}`));
  assert.equal(link, `${srv.base}/c/general?t=${root}&m=${reply}`);
  const there = await opened(alice, link);
  await landed(message(thread(there), reply));
});

test("a thread's link, from the thread's ⋯, opens the thread beside its channel", async () => {
  const page = await opened(alice, `${srv.base}/c/general?t=${root}`);
  const link = await copied(page, async () => {
    await thread(page).getByRole('button', { name: 'Thread actions' }).click();
    await page.getByRole('menuitem', { name: 'Copy link' }).click();
  });
  assert.equal(link, `${srv.base}/c/general?t=${root}`);
  const there = await opened(alice, link);
  await message(thread(there), reply).waitFor();
  await there.getByRole('heading', { name: '# general', level: 1 }).waitFor();
});

test("a channel's link, from the header's ⋯ or a right-click in the sidebar, opens the channel", async () => {
  const page = await opened(alice, `${srv.base}/c/general`);
  const fromHeader = await copied(page, async () => {
    await page.getByRole('button', { name: 'Actions for #general' }).click();
    await page.getByRole('menuitem', { name: 'Copy link' }).click();
  });
  assert.equal(fromHeader, `${srv.base}/c/general`);
  const rows = page.getByRole('navigation', { name: 'Channels and people' }).locator('[data-channel-row]');
  const fromSidebar = await copied(page, async () => {
    await rows.getByRole('link', { name: 'build' }).click({ button: 'right' });
    await page.getByRole('menuitem', { name: 'Copy link' }).click();
  });
  assert.equal(fromSidebar, `${srv.base}/c/build`);
  const there = await opened(alice, fromSidebar);
  await there.getByRole('heading', { name: '# build', level: 1 }).waitFor();
  assert.equal(await thread(there).count(), 0);
});

test("a DM's link opens the DM; someone who can't read it gets the page they'd get for any channel they can't read", async () => {
  const page = await opened(alice, `${srv.base}/c/general`);
  const rows = page.getByRole('navigation', { name: 'Channels and people' }).locator('[data-channel-row]');
  const fromSidebar = await copied(page, async () => {
    await rows.getByRole('link', { name: '@bob' }).click({ button: 'right' });
    await page.getByRole('menuitem', { name: 'Copy link' }).click();
  });
  assert.equal(fromSidebar, `${srv.base}/c/${dm}`);
  await page.goto(fromSidebar);
  const fromHeader = await copied(page, async () => {
    await page.getByRole('button', { name: 'Actions for this DM' }).click();
    await page.getByRole('menuitem', { name: 'Copy link' }).click();
  });
  assert.equal(fromHeader, fromSidebar);
  const there = await opened(alice, fromSidebar);
  await there.getByRole('heading', { name: 'DM with @bob', level: 1 }).waitFor();
  await there.getByText('one deploy at a time').waitFor();

  const outsider = await opened(carol, fromSidebar);
  const unknown = await opened(carol, `${srv.base}/c/dm-998-999`);
  const said = async (p: Page) => (await p.locator('main').innerText()).replace(/dm-\d+-\d+/g, 'dm-…');
  await until(async () => /No channel/.test(await said(unknown)) && /No channel/.test(await said(outsider)), 'both pages to say there is no such channel');
  assert.equal(await said(outsider), await said(unknown));
  assert.equal(await outsider.getByText('one deploy at a time').count(), 0);
});

test('Copy link copies a selection where the browser has no Clipboard API, as on plain http under a name other than localhost: from a message\'s menu, with the L key, and in a dialog, which keeps focus inside it', async () => {
  const ctx = await signedIn(tokens.alice);
  // The copy event says what the selection held.
  await ctx.addInitScript(() => {
    delete (Navigator.prototype as { clipboard?: Clipboard }).clipboard;
    document.addEventListener('copy', (e) => {
      const area = e.target as HTMLTextAreaElement;
      (window as { copied?: string }).copied = area.value.slice(area.selectionStart, area.selectionEnd);
    });
  });
  try {
    const page = await opened(ctx, `${srv.base}/c/general`);
    const copiedHere = async (act: () => Promise<void>) => {
      await page.evaluate(() => delete (window as { copied?: string }).copied);
      await act();
      await until(async () => (await page.evaluate(() => (window as { copied?: string }).copied)) !== undefined, 'a copy');
      return page.evaluate(() => (window as { copied?: string }).copied);
    };
    const post = message(page, root);
    const link = `${srv.base}/c/general?m=${root}`;
    assert.equal(await copiedHere(() => pick(page, post, `Actions for m${root}`)), link);
    await page.getByText('Link copied').first().waitFor();
    await page.getByRole('menu').waitFor({ state: 'detached' });
    await post.focus();
    assert.equal(await copiedHere(() => page.keyboard.press('l')), link);
    assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('data-msg')), String(root), 'focus back on the message');

    await page.keyboard.press('Control+k');
    await page.getByRole('option', { name: 'Invite teammates' }).click();
    const dialog = page.getByRole('dialog', { name: 'Invite to links' });
    const invite = await dialog.getByRole('textbox', { name: 'Invite link' }).inputValue();
    assert.match(invite, /\/join\/inv_/);
    assert.equal(await copiedHere(() => dialog.getByRole('button', { name: 'Copy link' }).click()), invite);
    await dialog.getByRole('button', { name: 'Copied' }).waitFor();
  } finally {
    await ctx.close();
  }
});
