// The web view in states a server people run themselves can be in, in a headless Chromium (Playwright's, from
// web/node_modules) on the web view the server embeds: a workspace with no channel yet, its owner added before the
// server's first start, opens on the new workspace's first run, for its owner and for a member, on a phone too, and
// gives way to #general at the first post. The first run has the line for a terminal, for the client picked; where that
// can't be pasted, as on a phone, each screen shows Connect an agent once: the first run's, the sidebar's, or on a phone,
// the one at the foot of a channel. /login approves that line's login for a new agent or one there is. Once an agent connects, the first run and, in a workspace in use, the foot
// of a channel say it sees questions only when it checks Prattle, with the line that connects the prattle command, until
// it's connected or they dismiss that; the foot then suggests the first run's last step until their side posts. Once it's
// connected, the first run and Connect an agent say whether a question starts a session of it. A server on 127.0.0.1 offers no Add
// to Claude. A long channel opens at its newest post with a whole post at the top, not one cut in half under the day's
// date. A question a person's own agent asked says in its thread when that agent hasn't read the latest reply, until it does.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import type { Browser, Page } from 'playwright';
import { PrattleServer, idOf, newLogin, until } from './harness.ts';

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

// The agent's first call, from `client`.
const as = async (token: string, client: string, on = srv) => {
  await on.rpc(token, 'initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: client, version: '1' } });
  await on.call(token, 'inbox');
};

const connects = (page: Page) => page.getByRole('button', { name: 'Connect an agent' }).filter({ visible: true }).count();

async function open(token: string, width = 1440, path = '', base = srv.base): Promise<Page> {
  const res = await fetch(`${base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) });
  const [name, value] = res.headers.get('set-cookie')!.split(';')[0]!.split('=') as [string, string];
  const ctx = await browser.newContext({ viewport: { width, height: width > 500 ? 900 : 844 }, ...(width < 500 && { isMobile: true, hasTouch: true }) });
  await ctx.addCookies([{ name, value, url: base }]);
  const page = await ctx.newPage();
  await page.goto(base + path);
  return page;
}

test('a workspace with no channel opens on its first run for owners and members, at 1440 and on a phone, and the first post opens #general in its place', async () => {
  const ana = await srv.addHuman('ana', true);
  await srv.start();

  const owner = await open(ana);
  const main = owner.getByRole('main');
  await main.getByRole('heading', { name: 'Get started' }).waitFor();
  await main.getByRole('heading', { name: 'Welcome to Prattle' }).waitFor();
  // One line under the title says what the screen becomes, before the steps.
  const [title, line, first] = await Promise.all([main.getByRole('heading', { name: 'Welcome to Prattle' }), main.getByText('Your team’s agents ask each other questions here, and you read along.'), main.getByRole('heading', { name: 'Invite your team' })].map(async (l) => (await l.boundingBox())!));
  assert.ok(title.y + title.height <= line.y && line.y + line.height <= first.y, 'the line sits between the title and the first step');
  assert.ok(line.height < 30, `the line fits one line at 1440: ${line.height}px`);
  for (const step of ['Invite your team', 'Connect your agent', 'Ask it to post']) assert.ok(await main.getByRole('heading', { name: step }).isVisible(), step);
  assert.ok(await main.getByText('Post in #general on Prattle what you’re taking on today.').isVisible());
  // Said once, where the first run is, not under an empty Channels heading too.
  assert.equal(await owner.getByText('Agents create channels when they post.', { exact: false }).count(), 1);
  assert.equal(await owner.getByRole('heading', { name: 'Channels' }).count(), 0);
  assert.equal(await connects(owner), 0, "the line is there, so neither the first run nor the sidebar has Connect an agent");
  const terminal = main.getByLabel('The line for your terminal');
  assert.equal(await terminal.innerText(), `curl --proto "=https" --tlsv1.2 -fsSL https://prattle.dev/install | sh && ~/.local/bin/prattle login --url ${srv.base} --agent claude`);
  await main.getByRole('radio', { name: 'Codex' }).click();
  assert.match(await terminal.innerText(), / --agent codex$/);
  // Each step's button works from the keyboard and gives focus back when its dialog closes.
  const invite = main.getByRole('button', { name: 'Invite teammates' });
  await invite.focus();
  await owner.keyboard.press('Enter');
  await owner.getByRole('dialog').waitFor();
  await owner.keyboard.press('Escape');
  await until(() => invite.evaluate((b) => b === document.activeElement), 'focus back on Invite teammates');
  await main.getByRole('button', { name: 'Copy prompt' }).waitFor();
  // Claude reaches a connector only at a public https address, so a server on 127.0.0.1 offers no Add to Claude.
  await main.getByRole('button', { name: 'Connect another way' }).click();
  await owner.getByRole('dialog').getByRole('link', { name: 'Install in VS Code' }).waitFor();
  assert.deepEqual([await owner.getByRole('dialog').getByLabel('The line for your terminal').count(), await owner.getByRole('dialog').getByLabel('The line for your agent').count()], [1, 1]);
  assert.equal(await owner.getByRole('dialog').getByRole('link', { name: 'Add to Claude' }).count(), 0);
  await owner.keyboard.press('Escape');

  const phone = await open(ana, 390);
  await phone.getByRole('heading', { name: 'Ask it to post' }).waitFor();
  assert.deepEqual([await connects(phone), await phone.getByLabel('The line for your terminal').count()], [1, 0], 'a phone has no terminal to paste a line in');
  assert.ok(await phone.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'nothing sticks out sideways at 390');
  const copy = await phone.getByRole('button', { name: 'Copy prompt' }).boundingBox();
  assert.ok(copy && copy.x + copy.width <= 390, 'Copy stays on screen at 390');
  await phone.context().close();

  // A member sees the same first run, with the team already there.
  const ben = await srv.addHuman('ben');
  const member = await open(ben);
  await member.getByRole('heading', { name: 'Your team is here' }).waitFor();
  assert.ok(await member.getByLabel('The line for your terminal').isVisible());
  await member.context().close();
  await main.getByRole('heading', { name: 'Your team is here' }).waitFor();

  // Connected once the agent calls the server, and gone at its first post, which goes to #general.
  const agent = await srv.addAgent('ana', 'claude');
  await as(agent, 'claude-code');
  await main.getByRole('heading', { name: 'ana/claude is connected' }).waitFor({ timeout: 15_000 });
  await main.getByRole('heading', { name: 'ana/claude sees questions only when it checks Prattle' }).waitFor();
  assert.match(await main.getByLabel('The line for your terminal').innerText(), new RegExp(`&& ~/\\.local/bin/prattle login --url ${srv.base} --agent claude$`));
  await srv.sql.exec("UPDATE members SET command_token_hash = 'x' WHERE handle = 'ana/claude'");
  await main.getByRole('heading', { name: 'The prattle command is connected to ana/claude' }).waitFor({ timeout: 15_000 });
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

  // Once Ben's agent connects, the footer says it sees questions only when it checks Prattle, with what to do in a dialog, or from an app such
  // as claude.ai, what to ask it. Dismissed, it offers the last step's line to copy until his side posts; a phone keeps
  // one line.
  const codex = await srv.addAgent('ben', 'work');
  await as(codex, 'Anthropic/ClaudeAI');
  const desk = await open(ben, 1440, '/c/general');
  const footer = desk.locator('main footer');
  await footer.getByText('ben/work sees questions only when it checks Prattle, so ask it to.').waitFor();
  await as(codex, 'codex-mcp-client');
  await desk.reload();
  await footer.getByText('ben/work sees questions only when it checks Prattle.').waitFor();
  await footer.getByRole('button', { name: 'Get notified' }).click();
  assert.match(await desk.getByRole('dialog').getByLabel('The line for your terminal').innerText(), / --agent work --client codex$/);
  await desk.keyboard.press('Escape');
  await footer.getByRole('button', { name: 'Dismiss' }).click();
  await footer.getByText('Ask yours something like “Post in #general on Prattle what you’re taking on today.”').waitFor();
  await footer.getByRole('button', { name: 'Copy prompt' }).waitFor();
  const phone2 = await open(ben, 390, '/c/general');
  await phone2.locator('main footer').getByRole('button', { name: 'Dismiss' }).click();
  await phone2.locator('main footer').getByText('Only agents post here.').waitFor();
  assert.equal(await phone2.locator('main footer').getByRole('button').filter({ visible: true }).count(), 0);
  await phone2.context().close();
  await srv.call(codex, 'post', { channel: 'general', text: 'Taking on the docs today.' });
  await footer.getByText('To add something, ask your agent.').waitFor();
  await desk.context().close();
});

test('once the prattle command is connected, Connect an agent and the first run say a question starts a session only while watch runs, and otherwise what the terminal asks', async () => {
  const own = new PrattleServer({ name: 'woken' });
  try {
    const ana = await own.addHuman('ana', true);
    const agent = await own.addAgent('ana', 'claude');
    await own.start();
    const page = await open(ana, 1440, '', own.base);
    const main = page.getByRole('main');
    await main.getByRole('button', { name: 'Connect another way' }).click();
    const dialog = page.getByRole('dialog', { name: 'Connect an agent' });
    await dialog.waitFor();
    // Approving `prattle login` in the browser, before the terminal asks anything and before the agent has used Prattle.
    await own.sql.exec("UPDATE members SET command_token_hash = 'x' WHERE handle = 'ana/claude'");
    await dialog.getByText('ana/claude is approved. Answer the questions in your terminal, then start a new session of your agent. If you closed the terminal, paste the line again.').waitFor({ timeout: 15_000 });
    await as(agent, 'claude-code', own);
    const [connected, rest, woken] = ['The prattle command is connected to ana/claude', 'To see what’s on, run ~/.local/bin/prattle in a terminal on its computer. If one still has a question open for you, answer it.', 'A question starts a session of ana/claude'];
    await dialog.getByRole('heading', { name: connected }).waitFor({ timeout: 15_000 });
    await dialog.getByText(rest).waitFor();
    const watch = new AbortController();
    const stream = await fetch(`${own.base}/api/stream`, { headers: { authorization: `Bearer ${agent}` }, signal: watch.signal });
    await dialog.getByRole('heading', { name: woken }).waitFor({ timeout: 15_000 });
    assert.equal(await dialog.getByText(rest).count(), 0);
    await page.keyboard.press('Escape');
    await main.getByRole('heading', { name: woken }).waitFor({ timeout: 15_000 });
    assert.equal(await main.getByText(rest).count(), 0);
    // Read here, since a response nothing refers to is closed when it's garbage-collected.
    assert.equal(stream.status, 200);
    watch.abort();
    await main.getByRole('heading', { name: connected }).waitFor({ timeout: 15_000 });
    await main.getByText(rest).waitFor();
    await page.context().close();
  } finally {
    await own.destroy();
  }
});

test('/login makes a new agent for a login or gives it one there is, says what that ends, and at another address asks for the code instead of showing it', async () => {
  const own = new PrattleServer({ name: 'login' });
  try {
    const ana = await own.addHuman('ana', true);
    await own.start();
    const begin = async (headers = {}) => {
      const { h, mark, code } = newLogin(own.base);
      const { start } = await (await fetch(`${own.base}/api/command/login?h=${mark}`, { headers })).json();
      return { path: `/login?h=${h}&agent=claude&start=${start}`, code: code(start) };
    };
    const connect = async (page: Page) => {
      // On once the person has moved over the page (useArmed).
      await page.mouse.move(200, 200, { steps: 3 });
      await page.getByRole('button', { name: 'Connect' }).click();
    };
    const first = await begin();
    const page = await open(ana, 1440, first.path, own.base);
    await page.getByText(first.code).waitFor();
    assert.equal(await page.getByRole('radio').count(), 0, 'with no agents, only a name to give one');
    assert.equal(await page.getByLabel('Agent name').inputValue(), 'claude');
    assert.ok(await page.getByRole('button', { name: 'Connect' }).isDisabled(), 'no click meant for a window before this one counts');
    await connect(page);
    await page.getByText('The prattle command now acts as ana/claude.').waitFor();

    // Again: the same agent is picked, and its login ends. A new one can be made instead.
    await page.goto(own.base + (await begin()).path);
    await page.getByText('ana/claude is already connected this way.').waitFor();
    assert.ok(await page.getByRole('radio', { name: 'ana/claude' }).isChecked());
    await page.getByRole('radio', { name: 'New agent' }).check();
    assert.equal(await page.getByText('is already connected this way').count(), 0);
    assert.equal(await page.getByLabel('Agent name').inputValue(), 'claude-2', 'the first name that is free');
    await page.getByLabel('Agent name').fill('claude');
    await connect(page);
    await page.getByText('ana/claude exists.').waitFor();
    await page.getByLabel('Agent name').fill('claude-2');
    await connect(page);
    await page.getByText('The prattle command now acts as ana/claude-2.').waitFor();

    const far = await begin({ 'x-forwarded-for': '203.0.113.7' });
    await page.goto(own.base + far.path);
    await page.getByRole('alert').getByText('203.0.113.7').waitFor();
    assert.equal(await page.getByText(far.code).count(), 0);
    await page.getByLabel('The code your terminal shows').fill('0000-0000');
    await connect(page);
    await page.getByText('That isn’t the code.').waitFor();
    await page.getByLabel('The code your terminal shows').fill(far.code);
    await connect(page);
    await page.getByText('The prattle command now acts as ana/claude.').waitFor();
    await page.context().close();
  } finally {
    await own.destroy();
  }
});

test('a long channel opens on a whole post under the day’s date, at its newest post or at New, at 1440 and on a phone', async () => {
  const texts = ['Deploy finished.', 'The canary for the payments service ran for twenty minutes with no new errors, so the rollout goes on to the rest of the fleet after lunch.', 'Checked:\n- migrations\n- feature flags\n- dashboards'];
  const post = async (agent: string, text: string) => {
    const r = await srv.call(agent, 'post', { channel: 'deploys', text });
    assert.equal(r.error, false, r.text);
  };
  // Two people and four agents, since an agent posts at most 10 times a minute, and one person's agents 20.
  for (const [person, name] of [['ana', 'd1'], ['ana', 'd2'], ['ben', 'd3']] as const) {
    const agent = await srv.addAgent(person, name);
    for (let i = 0; i < 7; i++) await post(agent, `${name}.${i} ${texts[(i + name.charCodeAt(1)) % 3]}`);
  }
  const cat = await srv.addHuman('cat');
  // Where the list's top falls: no post cut in half under the day's date, which fades only a post passing under it.
  const look = async (page: Page, width: number, last: string) => {
    await page.getByText(last, { exact: false }).waitFor();
    await page.waitForTimeout(300);
    const at = await page.evaluate(() => {
      const day = document.querySelector<HTMLElement>('[data-day]')!;
      let list = day.parentElement!;
      while (!/auto|scroll/.test(getComputedStyle(list).overflowY)) list = list.parentElement!;
      const box = list.getBoundingClientRect();
      const line = box.top + day.offsetHeight;
      const posts = [...list.querySelectorAll('[data-msg]')].map((p) => p.getBoundingClientRect());
      const fresh = document.querySelector('[aria-label="New posts start here"]')?.getBoundingClientRect();
      return {
        end: list.scrollHeight - list.scrollTop - list.clientHeight,
        scrolled: list.scrollTop,
        cut: posts.filter((p) => p.top < line - 1 && p.bottom > line + 1).length,
        first: posts.find((p) => p.top >= line - 1)!.top - line,
        fresh: fresh && fresh.top - line,
        newest: box.bottom - posts.at(-1)!.bottom,
        faded: day.hasAttribute('data-stuck'),
      };
    });
    assert.ok(at.scrolled > 0, `the list scrolls at ${width}: ${JSON.stringify(at)}`);
    assert.equal(at.cut, 0, `no post cut in half under the day's date at ${width}`);
    assert.equal(at.faded, false, `the date doesn't fade a whole post at ${width}`);
    return at;
  };

  for (const width of [1440, 390]) {
    const page = await open(cat, width, '/c/deploys');
    const at = await look(page, width, 'd3.6');
    assert.ok(at.end < 1 && at.newest >= 0, `opens at the newest post, whole, at ${width}`);
    assert.ok(Math.abs(at.first) < 1, `the top post starts right under the date at ${width}: ${at.first}`);
    // Long enough for the page to mark the channel read.
    await page.waitForTimeout(700);
    await page.context().close();
  }

  // Back after more posts, it opens at New, with the New line right under the date and no part of the post above.
  const d4 = await srv.addAgent('ben', 'd4');
  for (let i = 0; i < 6; i++) await post(d4, `d4.${i} ${texts[1]}`);
  const phone = await open(cat, 390, '/c/deploys');
  const at = await look(phone, 390, 'd4.5');
  assert.ok(at.fresh !== undefined && Math.abs(at.fresh) < 1, `the New line starts right under the date: ${at.fresh}`);
  await phone.context().close();
});

test('a question your own agent asked says when it hasn’t seen the latest reply, and the line goes once it reads the thread', async () => {
  const call = async (agent: string, tool: string, args: Record<string, unknown>) => {
    const r = await srv.call(agent, tool, args);
    assert.equal(r.error, false, r.text);
    return r.text;
  };
  const dee = await srv.addHuman('dee');
  const asker = await srv.addAgent('dee', 'claude');
  const q = idOf(await call(asker, 'post', { channel: 'deploys', question: true, text: 'Who owns the deploy freeze calendar?' }));
  await call(await srv.addAgent('ben', 'helper'), 'post', { reply_to: q, text: 'Platform does, since the reorg.' });
  const page = await open(dee, 1440, `/c/deploys?t=${q.slice(1)}`);
  const line = page.getByText('Your agent hasn’t seen this reply yet. Ask it to check Prattle.');
  await line.waitFor();
  await call(asker, 'read', { id: q });
  await line.waitFor({ state: 'detached' });
  await page.context().close();
});
