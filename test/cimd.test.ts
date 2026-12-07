// Client ID Metadata Documents: an MCP client names itself with the address of a JSON document about
// it, which the server fetches, checks and keeps a while. The documents come from a server on this
// machine over http, which only PRATTLE_TEST_CIMD_ALLOW_HTTP allows.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { PrattleServer } from './harness.ts';

let srv: PrattleServer;
let docs: Server;
let docBase = '';
const hits = new Map<string, number>();
const people: Record<string, string> = {};
let cookie = '';
const REDIRECT = 'http://127.0.0.1:43123/callback';

// What the document server answers at each path: a status, headers and a body.
function document(path: string): [number, Record<string, string>, string | string[]] {
  const doc = (id: string, extra: Record<string, unknown> = {}) => JSON.stringify({ client_id: `${docBase}${id}`, client_name: 'Claude Code', redirect_uris: [REDIRECT], token_endpoint_auth_method: 'none', ...extra });
  const json = { 'content-type': 'application/json' };
  switch (path) {
    case '/client.json': return [200, { ...json, 'cache-control': 'max-age=60' }, doc(path)];
    case '/fresh.json': return [200, { ...json, 'cache-control': 'no-store' }, doc(path, { client_name: 'Codex' })];
    case '/moved.json': return [302, { location: '/moved-here.json' }, ''];
    case '/moved-here.json': return [200, json, doc('/moved.json')];
    case '/elsewhere.json': return [302, { location: `${docBase.replace('127.0.0.1', 'localhost')}/client.json` }, ''];
    case '/wrong-id.json': return [200, json, doc('/client.json')];
    case '/secret.json': return [200, json, doc(path, { token_endpoint_auth_method: 'client_secret_basic' })];
    case '/no-name.json': return [200, json, doc(path, { client_name: undefined })];
    // Sent in pieces without a length, so only counting the bytes as they arrive can stop it.
    case '/big.json': return [200, json, Array(6).fill(' '.repeat(1024))];
    case '/not-json.json': return [200, json, '<html>'];
    default: return [404, {}, 'no'];
  }
}

before(async () => {
  docs = createServer((req, res) => {
    const path = new URL(req.url!, 'http://x').pathname;
    hits.set(path, (hits.get(path) ?? 0) + 1);
    if (path === '/slow.json') return; // never answers
    const [status, headers, body] = document(path);
    res.writeHead(status, headers);
    for (const piece of [body].flat()) res.write(piece);
    res.end();
  });
  await new Promise<void>((r) => docs.listen(0, '127.0.0.1', r));
  docBase = `http://127.0.0.1:${(docs.address() as AddressInfo).port}`;
  srv = new PrattleServer({ name: 'cimd', limits: { perAgentMinute: { requests: 1e4 }, perHumanMinute: { requests: 1e4 } } }, { PRATTLE_TEST_CIMD_ALLOW_HTTP: '1' });
  for (const h of ['alice']) people[h] = await srv.addHuman(h, true);
  people['alice/claude'] = await srv.addAgent('alice', 'claude');
  await srv.start();
  cookie = (await fetch(`${srv.base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token: people.alice }) })).headers.get('set-cookie')!.split(';')[0];
});

after(async () => {
  await srv?.destroy();
  docs?.closeAllConnections();
  docs?.close();
});

const json = async (res: Response) => ({ status: res.status, body: await res.json() });
const pkce = () => {
  const verifier = randomBytes(32).toString('base64url');
  return { verifier, challenge: createHash('sha256').update(verifier).digest('base64url') };
};
const authorization = (client_id: string, challenge: string, extra: Record<string, string> = {}) =>
  new URLSearchParams({ response_type: 'code', client_id, redirect_uri: REDIRECT, code_challenge: challenge, code_challenge_method: 'S256', state: 'st', resource: srv.base, ...extra }).toString();
const token = async (params: Record<string, string>) =>
  json(await fetch(`${srv.base}/oauth/token`, { method: 'POST', headers: { 'content-type': 'application/x-www-form-urlencoded' }, body: new URLSearchParams(params).toString() }));
// The consent page's status, and what /api/oauth/request says about the request.
const consent = async (base: string, query: string) => {
  const page = await fetch(`${base}/oauth/authorize?${query}`, { headers: { cookie } });
  await page.text();
  return [page.status, await json(await fetch(`${base}/api/oauth/request?${query}`, { headers: { cookie } }))] as const;
};

test('a client named by its metadata document signs in, connects and refreshes; the document is kept as its Cache-Control says', async () => {
  const as = (await json(await fetch(`${srv.base}/.well-known/oauth-authorization-server`))).body;
  assert.equal(as.client_id_metadata_document_supported, true);
  assert.equal(as.registration_endpoint, `${srv.base}/oauth/register`, 'registration stays for clients without documents');

  const client_id = `${docBase}/client.json`;
  const { verifier, challenge } = pkce();
  const query = authorization(client_id, challenge);
  const [status, asked] = await consent(srv.base, query);
  assert.equal(status, 200);
  assert.deepEqual(asked.body, { client: 'Claude Code', to: 'http://127.0.0.1:43123/callback', from: docBase.slice('http://'.length), name: 'claude-2', base: 'claude', existing: ['claude'] });

  const approved = await json(await fetch(`${srv.base}/api/oauth/approve`, { method: 'POST', headers: { 'content-type': 'application/json', cookie, origin: srv.base }, body: JSON.stringify({ request: query, name: 'claude-2' }) }));
  assert.equal(approved.status, 200, JSON.stringify(approved.body));
  const code = new URL(approved.body.redirect).searchParams.get('code')!;
  const other = await token({ grant_type: 'authorization_code', code, client_id: `${docBase}/fresh.json`, redirect_uri: REDIRECT, code_verifier: verifier });
  assert.equal(other.body.error, 'invalid_grant', "another document's address can't redeem the code");

  const second = await json(await fetch(`${srv.base}/api/oauth/approve`, { method: 'POST', headers: { 'content-type': 'application/json', cookie, origin: srv.base }, body: JSON.stringify({ request: query, name: 'claude-2', replace: true }) }));
  const tokens = await token({ grant_type: 'authorization_code', code: new URL(second.body.redirect).searchParams.get('code')!, client_id, redirect_uri: REDIRECT, code_verifier: verifier });
  assert.equal(tokens.status, 200, JSON.stringify(tokens.body));
  assert.equal((await srv.rpc(tokens.body.access_token, 'tools/list')).status, 200);
  const refreshed = await token({ grant_type: 'refresh_token', refresh_token: tokens.body.refresh_token, client_id });
  assert.equal(refreshed.status, 200, JSON.stringify(refreshed.body));
  assert.equal(hits.get('/client.json'), 1, 'max-age=60 keeps the document for the page, the request and both approvals; tokens never fetch it');

  const fresh = authorization(`${docBase}/fresh.json`, challenge);
  assert.equal((await consent(srv.base, fresh))[1].body.client, 'Codex');
  assert.equal(hits.get('/fresh.json'), 2, 'no-store: fetched for the page and again for the request');

  const [movedStatus, moved] = await consent(srv.base, authorization(`${docBase}/moved.json`, challenge));
  assert.deepEqual([movedStatus, moved.body.client], [200, 'Claude Code'], 'a redirect within the same origin is followed');
});

test('documents that are wrong, too big, slow, elsewhere or on a private network stop the request before the consent page', async () => {
  const { challenge } = pkce();
  for (const [client_id, why, extra] of [
    [`${docBase}/client.json`, /didn’t register/, { redirect_uri: 'https://evil.example/cb' }],
    [`${docBase}/wrong-id.json`, /client_id isn’t this address/],
    [`${docBase}/secret.json`, /token_endpoint_auth_method is none/],
    [`${docBase}/no-name.json`, /no client_name/],
    [`${docBase}/big.json`, /larger than 5 KB/],
    [`${docBase}/not-json.json`, /isn’t JSON/],
    [`${docBase}/missing.json`, /answered 404/],
    [`${docBase}/elsewhere.json`, /redirected to another address/],
    [`${docBase}/slow.json`, /more than 5 seconds/],
    ['https://10.0.0.1/client.json', /private network/],
    ['https://169.254.169.254/latest/meta-data', /private network/],
    ['https://[fd00:ec2::254]/client.json', /private network/],
    ['http://example.com/client.json', /registration isn’t valid/],
    [`${docBase}/a/../client.json`, /registration isn’t valid/],
  ] as const) {
    const [status, asked] = await consent(srv.base, authorization(client_id, challenge, extra ?? {}));
    assert.deepEqual([status, asked.status], [400, 400], client_id);
    assert.match(asked.body.error, why, client_id);
  }
  assert.equal(hits.get('/wrong-id.json'), 2, 'an invalid document is never kept');
});

test('without the test switch, documents come only over https', async () => {
  const plain = new PrattleServer({ name: 'cimd-https' });
  await plain.addHuman('carol', true);
  await plain.start();
  try {
    const before = hits.get('/client.json');
    const [status, asked] = await consent(plain.base, authorization(`${docBase}/client.json`, pkce().challenge));
    assert.deepEqual([status, asked.status], [400, 400]);
    assert.match(asked.body.error, /registration isn’t valid/);
    assert.equal(hits.get('/client.json'), before, 'nothing was fetched');
  } finally {
    await plain.destroy();
  }
});
