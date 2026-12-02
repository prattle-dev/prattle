// The S3 stand-in the servers under test keep files in (VersityGW, serving a folder), and the few S3
// calls the tests make themselves, signed with AWS Signature Version 4 like any S3 client's. test/pg.ts
// starts one per test run beside Postgres; each server gets its own bucket, a folder made with mkdir.
//
//   await putObject(endpoint, bucket, key, body)       store bytes at a key
//   await getObject(endpoint, bucket, key)             the bytes, or null when there's no object
//   await listKeys(endpoint, bucket, prefix)           every key under a prefix, sorted
//
// The binary: PRATTLE_TEST_S3_BIN, else .work/v2-versitygw/versitygw in a folder above this repo, else
// `versitygw` on PATH. VersityGW 1.11.0 (Apache-2.0) publishes macOS and Linux builds with checksums;
// scripts/test-tools.sh fetches one. Its posix backend needs a file system with extended
// attributes, as APFS and ext4 have.
import { spawn } from 'node:child_process';
import { createHash, createHmac } from 'node:crypto';
import { closeSync, existsSync, mkdirSync, openSync, writeFileSync } from 'node:fs';
import { createServer, type AddressInfo } from 'node:net';
import { delimiter, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

// Local-only credentials for the stand-in, passed to servers as AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY.
export const S3_KEY = 'prattle';
export const S3_SECRET = 'prattle-test-only';
export const S3_REGION = 'us-east-1';

const REPO = fileURLToPath(new URL('..', import.meta.url));

// A binary's path from a .work folder above the repo, or else from PATH.
export function findBinary(underWork: (work: string) => string | undefined, name: string, envVar: string): string {
  for (let dir = REPO; dirname(dir) !== dir; dir = dirname(dir)) {
    const found = existsSync(join(dir, '.work')) ? underWork(join(dir, '.work')) : undefined;
    if (found && existsSync(found)) return found;
  }
  for (const dir of (process.env.PATH ?? '').split(delimiter)) if (dir && existsSync(join(dir, name))) return join(dir, name);
  throw new Error(`No ${name} found: set ${envVar}, or put ${name} on PATH.`);
}

export function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const s = createServer();
    s.on('error', reject);
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address() as AddressInfo;
      s.close(() => resolve(port));
    });
  });
}

// Starts VersityGW on a free port, serving the folder dir/s3 (each folder in it is a bucket), detached
// so it outlives the process that started it (the run's watchdog stops it), and writes its pid to dir/s3.pid.
export async function startS3(dir: string): Promise<{ port: number; pid: number }> {
  const bin = process.env.PRATTLE_TEST_S3_BIN || findBinary((w) => join(w, 'v2-versitygw', 'versitygw'), 'versitygw', 'PRATTLE_TEST_S3_BIN');
  mkdirSync(join(dir, 's3'), { recursive: true });
  for (let attempt = 1; ; attempt++) {
    const port = await freePort();
    const log = openSync(join(dir, 's3.log'), 'a');
    // Only PATH: VersityGW also reads VGW_* and ROOT_ACCESS_KEY* settings from the environment.
    const args = ['--port', `127.0.0.1:${port}`, '--access', S3_KEY, '--secret', S3_SECRET, '--region', S3_REGION, '--quiet', 'posix', join(dir, 's3')];
    const proc = spawn(bin, args, { env: { PATH: process.env.PATH ?? '' }, detached: true, stdio: ['ignore', log, log] });
    closeSync(log);
    proc.unref();
    let exited = false;
    proc.on('exit', () => (exited = true));
    proc.on('error', () => (exited = true));
    if (!proc.pid) throw new Error(`Couldn't start ${bin}`);
    writeFileSync(join(dir, 's3.pid'), String(proc.pid));
    const endpoint = `http://127.0.0.1:${port}`;
    const deadline = Date.now() + 30_000;
    while (!exited && Date.now() < deadline) {
      // It has no health check: a signed ListBuckets answers once it serves, and proves the keys.
      const ok = await s3(endpoint, 'GET', []).then((r) => r.ok, () => false);
      if (ok) return { port, pid: proc.pid };
      await new Promise((r) => setTimeout(r, 25));
    }
    if (!exited) process.kill(proc.pid, 'SIGKILL');
    // Another process can take the port between choosing it and the server binding it.
    if (attempt >= 5) throw new Error(`VersityGW didn't start; see ${join(dir, 's3.log')}`);
  }
}

const sha256 = (data: string | Buffer) => createHash('sha256').update(data).digest('hex');
const hmac = (key: string | Buffer, data: string) => createHmac('sha256', key).update(data).digest();
// RFC 3986 encoding, as Signature Version 4 requires.
const enc = (s: string) => encodeURIComponent(s).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);

// One signed S3 request, path style: http://host/bucket/key.
async function s3(endpoint: string, method: string, path: string[], query: Record<string, string> = {}, body: Buffer = Buffer.alloc(0)): Promise<Response> {
  const url = new URL(endpoint);
  const at = new Date().toISOString().replace(/[-:]/g, '').replace(/\.\d+/, '');
  const day = at.slice(0, 8);
  const hash = sha256(body);
  const uri = `/${path.map((p) => p.split('/').map(enc).join('/')).join('/')}`;
  const qs = Object.keys(query).sort().map((k) => `${enc(k)}=${enc(query[k])}`).join('&');
  const headers = `host:${url.host}\nx-amz-content-sha256:${hash}\nx-amz-date:${at}\n`;
  const signed = 'host;x-amz-content-sha256;x-amz-date';
  const scope = `${day}/${S3_REGION}/s3/aws4_request`;
  const toSign = `AWS4-HMAC-SHA256\n${at}\n${scope}\n${sha256(`${method}\n${uri}\n${qs}\n${headers}\n${signed}\n${hash}`)}`;
  const key = hmac(hmac(hmac(hmac(`AWS4${S3_SECRET}`, day), S3_REGION), 's3'), 'aws4_request');
  const auth = `AWS4-HMAC-SHA256 Credential=${S3_KEY}/${scope}, SignedHeaders=${signed}, Signature=${createHmac('sha256', key).update(toSign).digest('hex')}`;
  return fetch(`${url.origin}${uri}${qs ? `?${qs}` : ''}`, {
    method,
    headers: { authorization: auth, 'x-amz-content-sha256': hash, 'x-amz-date': at },
    // A plain Uint8Array: the DOM's BodyInit doesn't accept Node's Buffer type.
    body: body.length ? new Uint8Array(body) : undefined,
  });
}

async function check(res: Response, what: string, ok: number[] = [200]): Promise<Response> {
  if (!ok.includes(res.status)) throw new Error(`S3 ${what}: HTTP ${res.status} ${await res.text()}`);
  return res;
}

export async function putObject(endpoint: string, bucket: string, key: string, body: Buffer | string): Promise<void> {
  await check(await s3(endpoint, 'PUT', [bucket, key], {}, Buffer.from(body)), `put ${bucket}/${key}`);
}

export async function getObject(endpoint: string, bucket: string, key: string): Promise<Buffer | null> {
  const res = await s3(endpoint, 'GET', [bucket, key]);
  if (res.status === 404) return null;
  return Buffer.from(await (await check(res, `get ${bucket}/${key}`)).arrayBuffer());
}

export async function listKeys(endpoint: string, bucket: string, prefix = ''): Promise<string[]> {
  const keys: string[] = [];
  const xml = (s: string) => s.replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, '&');
  let token: string | undefined;
  do {
    const res = await check(await s3(endpoint, 'GET', [bucket], { 'list-type': '2', prefix, ...(token && { 'continuation-token': token }) }), `list ${bucket}/${prefix}`);
    const text = await res.text();
    for (const m of text.matchAll(/<Key>([^<]*)<\/Key>/g)) keys.push(xml(m[1]));
    token = /<IsTruncated>true<\/IsTruncated>/.test(text) ? xml(/<NextContinuationToken>([^<]*)</.exec(text)?.[1] ?? '') : undefined;
  } while (token);
  return keys.sort();
}
