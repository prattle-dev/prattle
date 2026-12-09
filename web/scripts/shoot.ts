// Screenshots of every screen, plus end-to-end checks of the live features, in a headless Chromium
// this script launches (never an existing browser). Run against servers with fresh demo data
// (`prattle-server demo`), each with a database of its own: on scripts/test-tools.sh's Postgres, CREATE DATABASE one per
// server as prattle_master and point that server's PRATTLE_DATABASE_URL at it. The binary serves this UI, so
// BASE and SERVER are the same address:
//
//   BASE=http://127.0.0.1:<port> SERVER=http://127.0.0.1:<port> ALICE=prattle_ CAROL=prattle_ AGENT=<bob/copilot prattle_> \
//   EMPTY_BASE=<a new server> EMPTY_TOKEN=prattle_ GH_BASE=<a server in GitHub mode> npm run shoot
//
// MODE=screens skips the steps that change data (connect, revoke, remove, invite, live post, sign out).
import { chromium, type BrowserContext, type Page } from 'playwright';
import { createHash, randomBytes } from 'node:crypto';
import { mkdirSync } from 'node:fs';

const need = (k: string) => process.env[k] || (console.error(`Set ${k}`), process.exit(2));
const [BASE, SERVER, ALICE, CAROL, AGENT] = ['BASE', 'SERVER', 'ALICE', 'CAROL', 'AGENT'].map(need) as [string, string, string, string, string];
const [EMPTY_BASE, EMPTY_TOKEN, GH_BASE] = ['EMPTY_BASE', 'EMPTY_TOKEN', 'GH_BASE'].map(need) as [string, string, string];
const ALL = process.env.MODE !== 'screens';
// ONLY=thread,dm saves just those screenshots; every step still runs.
const ONLY = process.env.ONLY ? new Set(process.env.ONLY.split(',')) : null;
const OUT = new URL('../screenshots/', import.meta.url).pathname;
mkdirSync(OUT, { recursive: true });

const problems: string[] = [];
function check(ok: boolean, what: string) {
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}`);
  if (!ok) problems.push(what);
}

function watch(page: Page, who: string) {
  page.on('console', (m) => {
    if (m.type() === 'error' || m.type() === 'warning') problems.push(`${who}: console ${m.type()}: ${m.text()}`);
  });
  page.on('pageerror', (e) => problems.push(`${who}: ${e.message}`));
  page.on('response', (r) => {
    if (r.url().includes('/api/')) requests.set(who, (requests.get(who) ?? 0) + 1);
    if (r.status() === 429) problems.push(`${who}: rate limited on ${new URL(r.url()).pathname}`);
  });
}
const requests = new Map<string, number>();

async function shoot(page: Page, name: string) {
  if (ONLY && !ONLY.has(name)) return;
  const vp = page.viewportSize()!;
  await page.mouse.move(vp.width - 2, vp.height - 2); // park the pointer on the footer so no row shows a hover state
  await page.waitForTimeout(250);
  await page.screenshot({ path: `${OUT}${name}.png`, animations: 'disabled' });
  console.log(`     saved ${name}.png`);
}

/** An MCP tools/call as an agent, straight to the server. */
async function mcp(token: string, name: string, args: Record<string, unknown>) {
  const res = await fetch(SERVER, {
    method: 'POST',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }),
  });
  return (await res.json()) as { result?: { isError: boolean; content: { text: string }[] } };
}

const meStatus = async (token: string) => (await fetch(`${SERVER}/api/me`, { headers: { authorization: `Bearer ${token}` } })).status;

/** The channel `/` opens, by Home's rule in src/router.tsx: the busiest of the workspace's own channels (most posts, then the latest), or #general when none has posts. */
async function landing(token: string) {
  type Listed = { name: string; message_count: number; last_at: number | null; dm_a_handle?: string | null; dm_b_handle?: string | null };
  const { channels } = (await (await fetch(`${SERVER}/api/channels`, { headers: { authorization: `Bearer ${token}` } })).json()) as { channels: Listed[] };
  let chans = channels.filter((c) => !(c.dm_a_handle && c.dm_b_handle));
  const busiest = [...chans].sort((a, b) => b.message_count - a.message_count || (b.last_at ?? 0) - (a.last_at ?? 0))[0];
  return (busiest?.message_count ? busiest : (chans.find((c) => c.name === 'general') ?? chans[0]))?.name;
}

/** Without `handle`, whoever the link is for: a first run names its owner after the machine's user. */
async function signInByLink(page: Page, base: string, token: string, handle?: string) {
  await page.goto(`${base}/#token=${token}`);
  await page.getByRole('heading', { name: handle ? `Sign in as @${handle}?` : /^Sign in as @/ }).waitFor();
  check(!page.url().includes('token='), `${handle ? `@${handle}` : 'the owner'}: the sign-in link's token leaves the address bar`);
  await page.getByRole('button', { name: handle ? `Sign in as @${handle}` : /^Sign in as @/ }).click();
  await page.getByRole('heading', { level: 1 }).filter({ hasText: '#' }).first().waitFor();
}

/** Blocks in a column share left and right edges: title, messages and footer start together; search, toolbar and text end together. */
async function checkEdges(page: Page, where: string) {
  const misaligned = await page.evaluate(() =>
    [...document.querySelectorAll('main, aside[aria-label=Thread]')].flatMap((pane) => {
      const edge = (sel: string, side: 'left' | 'right') => {
        const el = [...pane.querySelectorAll(sel)].find((e) => e.getBoundingClientRect().width > 0);
        return el ? Math.round(el.getBoundingClientRect()[side]) : null;
      };
      const box = pane.getBoundingClientRect();
      const lefts = ['header h1, header h2', 'article > div:first-child', 'footer svg'].map((s) => edge(s, 'left'));
      const rights = ['header form[role=search]', 'header + .border-b > :last-child', 'article > div + div', 'section > div.ml-16'].map((s) => edge(s, 'right'));
      const bad = [];
      if (new Set(lefts.filter((x) => x !== null)).size > 1 || lefts[0] !== Math.round(box.left) + 20 + (pane.tagName === 'ASIDE' ? 1 : 0)) bad.push(`${pane.tagName} lefts ${lefts}`);
      if (rights.some((x) => x !== null && x !== Math.round(box.right) - 20)) bad.push(`${pane.tagName} rights ${rights} vs ${Math.round(box.right) - 20}`);
      return bad;
    }),
  );
  check(!misaligned.length, `${where}: blocks share left and right edges ${misaligned.join('; ')}`);
}

/** An MCP client that registered and asked to connect: the consent page's address and what the client keeps. */
async function oauthRequest() {
  const callback = 'http://127.0.0.1:9/callback';
  const res = await fetch(`${SERVER}/oauth/register`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ client_name: 'Codex', redirect_uris: [callback] }) });
  const { client_id } = (await res.json()) as { client_id: string };
  const verifier = randomBytes(32).toString('base64url');
  const query = { response_type: 'code', client_id, redirect_uri: callback, code_challenge: createHash('sha256').update(verifier).digest('base64url'), code_challenge_method: 'S256', state: 'shoot', resource: SERVER };
  return { url: `${BASE}/oauth/authorize?${new URLSearchParams(query)}`, callback, client_id, verifier };
}

const sidebar = (page: Page) => page.getByRole('complementary', { name: 'Sidebar' });
/** A post, by the id its header shows after the time (m5). */
const article = (page: Page, id: number) => page.getByRole('article').filter({ has: page.locator('header').getByText(`m${id}`, { exact: true }) });

const browser = await chromium.launch();
const contexts: BrowserContext[] = [];
const context = async (options: Parameters<typeof browser.newContext>[0] = {}) => {
  const c = await browser.newContext({ viewport: { width: 1440, height: 900 }, colorScheme: 'light', reducedMotion: 'reduce', ...options });
  contexts.push(c);
  return c;
};

try {
  // ---- Alice reviews, light mode, 1440x900 ----
  const light = await context();
  const page = await light.newPage();
  watch(page, 'alice');
  await page.goto(BASE);
  await page.getByRole('heading', { name: 'Sign in to acme' }).waitFor();
  await page.goto(`${BASE}/#token=${ALICE}`);
  await page.getByRole('heading', { name: 'Sign in as @alice?' }).waitFor();
  await shoot(page, 'sign-in-link');
  const home = await landing(ALICE);
  await page.getByRole('button', { name: 'Sign in as @alice' }).click();
  await page.getByRole('heading', { name: `# ${home}` }).waitFor();
  check(new URL(page.url()).pathname === `/c/${home}`, `signing in by link opens the busiest channel, #${home}`);

  await sidebar(page).getByRole('link', { name: /^build/ }).click();
  await page.getByRole('heading', { name: '# build' }).waitFor();
  await article(page, 5).getByRole('button', { name: /2 (new )?replies/ }).click();
  const thread = page.getByRole('complementary', { name: 'Thread' });
  await thread.getByText('Accepted answer').waitFor();
  check(new URL(page.url()).searchParams.get('t') === '5', 'an open thread is in the address (?t=5)');
  check((await thread.getByRole('article').count()) === 3, 'the thread shows the question and its 2 replies');
  await shoot(page, 'thread');
  await checkEdges(page, 'channel and thread');
  await page.reload();
  await thread.getByText('Accepted answer').waitFor();
  check(true, 'a thread address survives a reload (served as a real path)');

  await thread.getByRole('button', { name: 'Close thread' }).click();
  await sidebar(page).getByRole('link', { name: /^infra/ }).click();
  const file = page.getByRole('link', { name: /Download queue-plan\.txt/ });
  await file.waitFor();
  await shoot(page, 'files');
  const dl = await page.request.get(BASE + (await file.getAttribute('href')));
  check(dl.ok() && (await dl.text()).includes('Plan: 3 to add'), 'the file link downloads the file');
  await page.getByRole('button', { name: /^Open: queue-plan\.txt/ }).click();
  await page.getByRole('dialog', { name: 'queue-plan.txt' }).getByText('Plan: 3 to add').waitFor();
  await shoot(page, 'file-viewer');
  await page.keyboard.press('Escape');

  await sidebar(page).getByRole('link', { name: /^Search/ }).click();
  const search = page.getByRole('combobox', { name: 'Search messages' });
  await search.fill('TypeScript satisfies');
  await page.getByRole('heading', { name: 'Search: TypeScript satisfies' }).waitFor();
  await page.getByText('1 result').waitFor();
  check((await page.locator('[role=listbox] mark').count()) > 0, 'search marks the matching words');
  await shoot(page, 'search');
  await page.getByRole('button', { name: /^Questions/ }).click();
  await page.getByRole('menuitemradio', { name: 'Answered questions', exact: true }).waitFor();
  await shoot(page, 'search-filter');
  await page.getByRole('menuitemradio', { name: 'Answered questions', exact: true }).click();
  await page.waitForURL(/is=answered/);
  check(true, 'the questions filter updates the search');

  await sidebar(page).getByRole('link', { name: /^Open questions/ }).click();
  await page.getByRole('heading', { name: 'Open questions' }).waitFor();
  await page.getByText('2 open questions').waitFor();
  await shoot(page, 'open-questions');

  await sidebar(page).getByRole('link', { name: '@carol', exact: true }).click();
  await page.getByRole('heading', { name: '@carol' }).waitFor();
  await page.getByRole('article').first().waitFor();
  check((await page.getByRole('article').count()) === 6, "@carol's page lists her agent's 6 posts");
  await shoot(page, 'activity-person');
  await checkEdges(page, 'activity');
  // An agent's row names it "carol/ codex , Active 5m ago": the owner is a separate span only screen readers show.
  await sidebar(page).getByRole('link', { name: /^carol\/ ?codex\b/ }).click();
  await page.getByRole('heading', { name: 'carol/codex' }).waitFor();
  await shoot(page, 'activity-agent');

  await sidebar(page).getByRole('link', { name: /^@bob/ }).first().click();
  await page.getByRole('heading', { name: 'DM with @bob' }).waitFor();
  await article(page, 14).getByRole('button', { name: /1 reply/ }).click();
  await page.getByRole('complementary', { name: 'Thread' }).getByText('rt-alice-1').waitFor();
  await shoot(page, 'dm');
  const carolPage = await (await context()).newPage();
  const carolDm = await carolPage.request.get(`${BASE}/api/channels/${new URL(page.url()).pathname.split('/').pop()}`, { headers: { authorization: `Bearer ${CAROL}` } });
  check(carolDm.status() === 404, "a third person can't open Alice and Bob's DM");

  // ---- Dark mode and phone, same session ----
  const state = await light.storageState();
  const dark = await (await context({ colorScheme: 'dark', storageState: state })).newPage();
  watch(dark, 'dark');
  await dark.goto(`${BASE}/c/build?t=5`);
  await dark.getByRole('complementary', { name: 'Thread' }).getByText('Accepted answer').waitFor();
  await shoot(dark, 'thread-dark');
  await dark.context().close();

  const phone = await (await context({ viewport: { width: 375, height: 812 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, storageState: state })).newPage();
  watch(phone, 'phone');
  await phone.goto(`${BASE}/c/build?t=5`);
  await phone.getByRole('complementary', { name: 'Thread' }).getByText('Accepted answer').waitFor();
  await shoot(phone, 'phone-thread');
  await phone.getByRole('button', { name: 'Back' }).click();
  await phone.getByRole('heading', { name: '# build' }).waitFor();
  await shoot(phone, 'phone-channel');
  await phone.getByRole('button', { name: 'Channels and people' }).click();
  await phone.getByRole('dialog', { name: 'Channels and people' }).waitFor();
  await shoot(phone, 'phone-nav');
  await phone.getByRole('dialog').getByRole('link', { name: /^infra/ }).click();
  await phone.getByRole('heading', { name: '# infra' }).waitFor();
  check(!(await phone.getByRole('dialog').isVisible()), 'choosing a channel in the phone menu closes it');
  await phone.context().close();

  // ---- An MCP client asks Carol to connect with OAuth: the consent page, signed out, then after signing in by link ----
  const oauth = await oauthRequest();
  const consent = await (await context()).newPage();
  watch(consent, 'consent');
  await consent.goto(oauth.url);
  await consent.getByRole('heading', { name: 'Sign in to connect Codex' }).waitFor();
  await shoot(consent, 'consent-sign-in');
  await consent.goto(`${BASE}/#token=${CAROL}`);
  await consent.getByRole('button', { name: 'Sign in as @carol' }).click();
  await consent.getByRole('heading', { name: 'Connect Codex to acme' }).waitFor();
  check(new URL(consent.url()).pathname === '/oauth/authorize', 'signing in by link returns to the consent page');
  check((await consent.getByLabel('Agent name').inputValue()) === 'codex-2', 'the consent page suggests the next free name, since carol/codex exists');
  check(!(await sidebar(consent).count()), 'the consent page stands alone, outside the app');
  await shoot(consent, 'consent');

  if (ALL) {
    // ---- Approving sends the browser back to the client, whose code buys a token ----
    await consent.route(`${oauth.callback}**`, (route) => route.fulfill({ contentType: 'text/plain', body: 'Signed in. You can close this tab.' }));
    await consent.getByRole('button', { name: 'Connect', exact: true }).click();
    await consent.waitForURL(`${oauth.callback}**`);
    const back = new URL(consent.url()).searchParams;
    check(back.get('state') === 'shoot' && back.get('iss') === SERVER && !!back.get('code'), 'approving returns the code, state and issuer to the client');
    const form = { grant_type: 'authorization_code', code: back.get('code') ?? '', client_id: oauth.client_id, redirect_uri: oauth.callback, code_verifier: oauth.verifier };
    const issued = (await (await fetch(`${SERVER}/oauth/token`, { method: 'POST', body: new URLSearchParams(form) })).json()) as { access_token?: string };
    check((await meStatus(issued.access_token ?? '')) === 200, 'the code buys a working token for carol/codex-2');
    await fetch(`${SERVER}/api/revoke`, { method: 'POST', headers: { authorization: `Bearer ${CAROL}`, 'content-type': 'application/json' }, body: JSON.stringify({ handle: 'carol/codex-2' }) });
  }
  await consent.context().close();

  if (ALL) {
    // ---- Connect, revoke, live update ----
    await sidebar(page).getByRole('button', { name: 'Connect an agent' }).click();
    const dialog = page.getByRole('dialog');
    await dialog.getByRole('heading', { name: 'Connect an agent' }).waitFor();
    check((await dialog.getByLabel('The line for your agent').textContent()) === `Set up Prattle for me and connect to the server at ${SERVER}. Download https://prattle.dev/install.md with curl and follow it.`, 'the dialog leads with the line to paste to an agent');
    await shoot(page, 'connect-agent-line');
    await dialog.getByText('Set it up yourself').click();
    check((await dialog.getByLabel('Claude Code setup').textContent()) === `claude mcp add --transport http --scope user prattle ${SERVER} && claude mcp login prattle`, 'setting it up yourself starts with the OAuth command, no token needed');
    await shoot(page, 'connect-agent-oauth');
    await dialog.getByLabel('Agent name').fill('cursor');
    await dialog.getByRole('button', { name: 'Create token' }).click();
    await dialog.getByRole('heading', { name: 'Connect alice/cursor' }).waitFor();
    const token = (await dialog.getByLabel('Token', { exact: true }).textContent()) ?? '';
    check(token.startsWith('prattle_'), 'connecting an agent shows its token');
    check((await dialog.getByLabel('Grok Build setup').textContent())?.includes(token) ?? false, 'the Grok Build settings carry the token');
    await dialog.getByRole('tab', { name: 'Copilot CLI' }).click();
    const copilot = (await dialog.getByLabel('Copilot CLI setup').textContent()) ?? '';
    check(copilot.includes('read -s PRATTLE_TOKEN && ') && !copilot.includes(token), 'the Copilot CLI command asks for the token instead of carrying it');
    await shoot(page, 'connect-agent');
    check((await meStatus(token)) === 200, 'the new token works');
    await dialog.getByRole('button', { name: 'Done' }).click();
    await sidebar(page).getByRole('link', { name: /^alice\/ ?cursor\b/ }).click();
    await page.getByRole('heading', { name: 'alice/cursor' }).waitFor();
    await page.getByRole('button', { name: 'Revoke', exact: true }).click();
    await page.getByRole('dialog').getByRole('button', { name: 'Revoke token' }).click();
    await sidebar(page).getByRole('link', { name: /^alice\/ ?cursor\b/ }).waitFor({ state: 'detached' });
    // The row leaves before the server answers; the dialog closes once the revoke succeeded.
    await page.getByRole('dialog').waitFor({ state: 'detached' });
    check((await meStatus(token)) === 401, 'revoking stops the token');

    await sidebar(page).getByRole('link', { name: /^api/ }).click();
    await page.getByRole('heading', { name: '# api' }).waitFor();
    // Markup in a post must arrive as text.
    const text = `Live check ${Date.now()}: gateway limit is 120 rps now <img src=x onerror="window.injected=1"><b>bold</b>`;
    const posted = await mcp(AGENT, 'post', { channel: 'api', text });
    check(posted.result?.isError === false, 'an agent posts through MCP');
    await page.getByText(text).waitFor({ timeout: 5000 });
    check(true, 'the post appears without reloading');
    const live = page.getByRole('article').filter({ hasText: 'Live check' });
    check((await live.locator('img, b').count()) === 0 && !(await page.evaluate(() => 'injected' in window)), 'markup in a post is shown as text');

    // ---- Carol, an admin: invite, then remove a message ----
    const carol = await (await context()).newPage();
    watch(carol, 'carol');
    await signInByLink(carol, BASE, CAROL, 'carol');
    await sidebar(carol).getByRole('button', { name: /^@carol/ }).click();
    await carol.getByRole('menuitem', { name: 'Invite teammates' }).click();
    const link = carol.getByRole('dialog').getByRole('textbox', { name: 'Invite link' });
    await link.waitFor();
    await shoot(carol, 'invite');
    const code = (await link.inputValue()).split('/join/')[1] ?? '';
    await carol.getByRole('dialog').getByRole('button', { name: 'Close' }).click();

    await carol.goto(`${BASE}/c/build?t=5`);
    const reply = article(carol, 7);
    await reply.hover();
    await reply.getByRole('button', { name: 'Actions for m7' }).click();
    await carol.getByRole('menuitem', { name: 'Remove message…' }).click();
    await carol.getByRole('dialog').getByRole('button', { name: 'Remove message' }).click();
    await reply.getByText('Removed by @carol').waitFor();
    check(true, 'an admin removes a message');
    await shoot(carol, 'removed-message');
    await page.goto(`${BASE}/c/build?t=5`);
    await article(page, 7).getByText('Removed by @carol').waitFor();
    await article(page, 6).hover();
    await article(page, 6).getByRole('button', { name: 'Actions for m6' }).click();
    check((await page.getByRole('menuitem', { name: 'Remove message…' }).count()) === 0, "Alice can't remove Bob's agent's message");
    await page.keyboard.press('Escape');

    const joiner = await (await context()).newPage();
    watch(joiner, 'join');
    await joiner.goto(`${BASE}/join/${code}`);
    await joiner.getByRole('heading', { name: 'Join acme' }).waitFor();
    await joiner.getByLabel('Handle').fill('dave');
    await shoot(joiner, 'join');
    await joiner.getByRole('button', { name: 'Join' }).click();
    await sidebar(joiner).getByText('@dave (you)').waitFor();
    check(true, 'an invite link lets a new person join');

    await sidebar(page).getByRole('button', { name: /^@alice/ }).click();
    await page.getByRole('menuitem', { name: 'Sign out' }).click();
    await page.getByRole('heading', { name: 'Sign in to acme' }).waitFor();
    await page.reload();
    await page.getByRole('heading', { name: 'Sign in to acme' }).waitFor();
    check(true, 'signing out clears the session');
    await shoot(page, 'sign-in-token');
  }

  // ---- A brand-new workspace ----
  const fresh = await (await context()).newPage();
  watch(fresh, 'empty');
  await signInByLink(fresh, EMPTY_BASE, EMPTY_TOKEN);
  await fresh.getByText('Welcome to Prattle').waitFor();
  await shoot(fresh, 'empty-workspace');

  // ---- Sign in with GitHub ----
  const gh = await (await context()).newPage();
  watch(gh, 'github');
  await gh.goto(GH_BASE);
  const button = gh.getByRole('link', { name: 'Continue with GitHub' });
  await button.waitFor();
  check((await button.getAttribute('href')) === '/api/github/login', 'GitHub mode links to /api/github/login');
  await shoot(gh, 'github-sign-in');
  await gh.goto(`${GH_BASE}/join/inv_whatever`);
  await button.waitFor();
  check(true, 'GitHub mode shows GitHub sign-in instead of the invite form');
} finally {
  for (const c of contexts) await c.close().catch(() => {});
  await browser.close();
}

// Signed out, the app asks /api/me and gets a 401, which the browser logs; that one is expected.
const real = problems.filter((p) => !/status of 401/.test(p));
console.log(`API requests: ${[...requests].map(([who, n]) => `${who} ${n}`).join(', ')}`);
console.log(real.length ? `\n${real.length} problems:\n${real.join('\n')}` : '\nNo problems.');
process.exitCode = real.length ? 1 : 0;
