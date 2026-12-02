// The router: unknown paths and wrong methods are answered before any handler runs, ids in paths are
// digits, HEAD is GET without the body, the Host and Origin checks still come first, and answers over
// 1 KB are compressed for clients that take it, live streams never.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { once } from 'node:events';
import http from 'node:http';
import { gunzipSync } from 'node:zlib';
import { PrattleServer } from './harness.ts';

const PERMISSIONS = 'camera=(), microphone=(), geolocation=(), payment=(), usb=()';
let srv: PrattleServer;
let alice = '';

before(async () => {
  srv = new PrattleServer({ name: 'routes' });
  alice = await srv.addHuman('alice', true);
  await srv.start();
});

after(async () => {
  await srv?.destroy();
});

test('404 and 405 come from the routes, as JSON with the security headers', async () => {
  const auth = { authorization: `Bearer ${alice}` };
  const missing = await fetch(`${srv.base}/api/nothing-here`);
  assert.deepEqual([missing.status, await missing.json()], [404, { error: 'Not found.' }], 'no sign-in is needed to learn a path is unknown');
  assert.deepEqual([missing.headers.get('x-content-type-options'), missing.headers.get('x-frame-options'), missing.headers.get('permissions-policy')], ['nosniff', 'DENY', PERMISSIONS]);

  const wrong = await fetch(`${srv.base}/api/me`, { method: 'DELETE', headers: auth });
  assert.deepEqual([wrong.status, wrong.headers.get('allow'), (await wrong.json()).error], [405, 'GET,HEAD', 'Method not allowed.']);
  const both = await fetch(`${srv.base}/api/settings`, { method: 'PUT', headers: auth });
  await both.text();
  assert.deepEqual([both.status, both.headers.get('allow')], [405, 'GET,HEAD,POST']);
  const foreign = await fetch(`${srv.base}/api/me`, { method: 'DELETE', headers: { ...auth, origin: 'http://evil.example' } });
  await foreign.text();
  assert.equal(foreign.status, 403, 'the Origin check comes before the method');

  for (const path of ['/api/files/abc', '/api/files/1x/view', '/api/threads/-1']) {
    const res = await fetch(`${srv.base}${path}`, { headers: auth });
    assert.deepEqual([res.status, (await res.json()).error], [404, 'Not found.'], path);
  }

  const head = await fetch(`${srv.base}/api/me`, { method: 'HEAD', headers: auth });
  assert.deepEqual([head.status, head.headers.get('content-type'), await head.text()], [200, 'application/json; charset=utf-8', '']);
  const page = await fetch(`${srv.base}/some/page`, { method: 'HEAD' });
  assert.deepEqual([page.status, page.headers.get('content-type')], [200, 'text/html; charset=utf-8'], 'the web UI answers HEAD too');
  const post = await fetch(`${srv.base}/some/page`, { method: 'POST' });
  assert.deepEqual([post.status, (await post.json()).error], [404, 'Not found.']);
  assert.equal((await fetch(`${srv.base}/healthz`)).status, 200);
});

test("a self-hosted server's pages keep the window that opened them out, but for the consent page, and signing out empties what the browser keeps for it", async () => {
  for (const path of ['/', '/settings/account', '/signin/email']) {
    const page = await fetch(`${srv.base}${path}`);
    await page.text();
    assert.equal(page.headers.get('cross-origin-opener-policy'), 'same-origin', path);
  }
  const consent = await fetch(`${srv.base}/oauth/authorize?response_type=code`);
  await consent.text();
  assert.equal(consent.headers.get('cross-origin-opener-policy'), null, 'an MCP client that opens it in a popup waits on it');
  const out = await fetch(`${srv.base}/api/logout`, { method: 'POST', headers: { origin: srv.base } });
  await out.text();
  assert.equal(out.headers.get('clear-site-data'), '"storage"');
});

test('signing out ends the session on the server for someone who can sign in again another way; a sign-in link keeps working', async () => {
  const bo = await srv.addHuman('bo');
  await srv.sql.exec("UPDATE members SET email = 'bo@bo.example' WHERE handle = 'bo'");
  const session = async (token: string) => (await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token }) })).headers.getSetCookie()[0].split(';')[0];
  const signOut = async (cookie: string) => (await fetch(`${srv.base}/api/logout`, { method: 'POST', headers: { origin: srv.base, cookie } })).text();
  const status = async (cookie: string) => (await fetch(`${srv.base}/api/me`, { headers: { cookie } })).status;
  const [boCookie, aliceCookie] = [await session(bo), await session(alice)];
  await Promise.all([signOut(boCookie), signOut(aliceCookie)]);
  assert.deepEqual([await status(boCookie), await status(aliceCookie)], [401, 200], 'a copy of the cookie stops working, unless the link is all they have');
});

test('a server that listens beyond this machine needs PRATTLE_URL to start', async () => {
  const open = new PrattleServer({ name: 'open' }, { PRATTLE_HOST: '0.0.0.0' });
  try {
    await assert.rejects(open.start(), /Set PRATTLE_URL to the address people open, like https:\/\/prattle\.example\.com: with PRATTLE_HOST=0\.0\.0\.0 the server listens beyond this machine/);
  } finally {
    await open.destroy();
  }
});

// A PDF an agent shared, with its signed download link.
async function sharedPdf(agentName: string) {
  const agent = await srv.addAgent('alice', agentName);
  const file = /\bf\d+\b/.exec((await srv.call(agent, 'share_file', { name: 'report.pdf', text: 'quarterly numbers' })).text)![0];
  return { id: file.slice(1), link: /(http\S+\/api\/files\/\S+)/.exec((await srv.call(agent, 'read', { id: file })).text)![1] };
}

test('a signed link never shows a file inline', async () => {
  const { link } = await sharedPdf('filer');
  const signed = await fetch(`${link}&inline=1`);
  await signed.arrayBuffer();
  assert.deepEqual([signed.status, signed.headers.get('content-disposition'), signed.headers.get('content-security-policy')], [200, 'attachment; filename="report.pdf"', 'sandbox']);
});

test('another site can’t start an export or a download in a signed-in browser', async () => {
  const { id } = await sharedPdf('viewer');
  const cookie = (await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token: alice }) })).headers.getSetCookie()[0].split(';')[0];
  const get = (path: string, site: string) => raw(`${srv.base}${path}`, { headers: { cookie, 'sec-fetch-site': site } });
  for (const path of ['/api/export', `/api/files/${id}?inline=1`, `/api/files/${id}/view`]) {
    for (const site of ['cross-site', 'same-site']) {
      const res = await get(path, site);
      assert.equal(res.statusCode, 403, `${path} from a ${site} page`);
      await bytes(res);
    }
  }
  const own = await get(`/api/files/${id}?inline=1`, 'same-origin');
  assert.deepEqual([own.statusCode, own.headers['content-disposition']], [200, 'inline; filename="report.pdf"'], "the web view's own request shows it");
  await bytes(own);
});

// node:http, unlike fetch, sends no Accept-Encoding of its own and hands back the bytes as sent.
function raw(url: string, opts: { method?: string; headers?: Record<string, string>; body?: string } = {}): Promise<http.IncomingMessage> {
  return new Promise((resolve, reject) => {
    const req = http.request(url, { method: opts.method ?? 'GET', headers: opts.headers }, resolve);
    req.on('error', reject);
    req.end(opts.body);
  });
}

async function bytes(res: http.IncomingMessage): Promise<Buffer> {
  const chunks: Buffer[] = [];
  for await (const c of res) chunks.push(c);
  return Buffer.concat(chunks);
}

test('a response over 1 KB is compressed for a client that accepts it, and a live stream never is', async () => {
  const agent = await srv.addAgent('alice', 'claude');
  const list = (encoding?: string) =>
    raw(srv.base, {
      method: 'POST',
      headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', authorization: `Bearer ${agent}`, ...(encoding && { 'accept-encoding': encoding }) },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' }),
    });
  const plain = await list();
  const gzipped = await list('gzip');
  assert.deepEqual([plain.headers['content-encoding'], gzipped.headers['content-encoding'], gzipped.headers.vary], [undefined, 'gzip', 'accept-encoding']);
  const [text, packed] = [await bytes(plain), await bytes(gzipped)];
  assert.deepEqual(JSON.parse(gunzipSync(packed).toString()), JSON.parse(text.toString()));
  assert.ok(packed.length * 2 < text.length, `${packed.length} of ${text.length} bytes`);
  const small = await raw(`${srv.base}/healthz`, { headers: { 'accept-encoding': 'gzip' } });
  assert.equal(small.headers['content-encoding'], undefined, 'under 1 KB stays as it is');
  await bytes(small);

  // Compression would hold events back until enough built up, so streams go as they are, and at once.
  const stream = await raw(`${srv.base}/api/events`, { headers: { authorization: `Bearer ${alice}`, 'accept-encoding': 'gzip, br, zstd' } });
  try {
    assert.deepEqual([stream.headers['content-type'], stream.headers['content-encoding']], ['text/event-stream', undefined]);
    const [first] = await once(stream, 'data', { signal: AbortSignal.timeout(5_000) });
    assert.equal(first.toString(), ':\n\n');
  } finally {
    stream.destroy();
  }
});
