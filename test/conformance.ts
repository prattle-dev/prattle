// Runs the official MCP conformance suite against a fresh Prattle server, through a local proxy
// that adds an agent token (the suite has no option for one). Usage, from the repository root:
//   node --no-warnings test/conformance.ts 2025-11-25        SCENARIO=dns-rebinding-protection to run one
// Scenarios that call the suite's own fixture tools, prompts, resources, logging or completions
// fail by design: Prattle has six tools of its own. The ones that apply are server-initialize,
// ping, tools-list and dns-rebinding-protection.
import { execFileSync, spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, request } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { newName, provision } from './pg.ts';

const BIN = process.env.PRATTLE_BIN ?? new URL('../target/release/prattle-server', import.meta.url).pathname;
const dir = mkdtempSync(join(tmpdir(), 'prattle-conformance-'));
const port = await new Promise<number>((r) => { const s = createServer().listen(0, '127.0.0.1', () => { const p = (s.address() as AddressInfo).port; s.close(() => r(p)); }); });
// Its own database and bucket on Postgres and the S3 stand-in, which stop when this script exits.
const env = { ...process.env, ...(await provision(newName())), PRATTLE_DATA: join(dir, 'w'), PRATTLE_PORT: String(port) };
// The full suite makes more calls a minute than the default per-agent limit allows.
mkdirSync(join(dir, 'w'));
writeFileSync(join(dir, 'w', 'config.json'), JSON.stringify({ limits: { perAgentMinute: { requests: 1e4 }, perHumanMinute: { requests: 1e4 } } }));
const server = spawn(BIN, ['serve'], { env, cwd: dir, stdio: 'ignore' });
process.on('SIGTERM', () => { server.kill(); rmSync(dir, { recursive: true, force: true }); process.exit(143); });
const proxy = createServer((req, res) => {
  const up = request({ host: '127.0.0.1', port, path: req.url, method: req.method, headers: { ...req.headers, host: req.headers.host === `127.0.0.1:${(proxy.address() as AddressInfo).port}` ? `127.0.0.1:${port}` : req.headers.host, authorization: `Bearer ${token}`, ...(req.headers.origin === `http://127.0.0.1:${(proxy.address() as AddressInfo).port}` ? { origin: `http://127.0.0.1:${port}` } : {}) } }, (r) => { res.writeHead(r.statusCode ?? 502, r.headers); r.pipe(res); });
  up.on('error', () => { res.writeHead(502); res.end(); });
  req.pipe(up);
});
let token = '';
try {
  for (let i = 0; i < 100; i++) {
    if ((await fetch(`http://127.0.0.1:${port}/healthz`).then((r) => r.text(), () => '')).includes('prattle')) break;
    await new Promise((r) => setTimeout(r, 100));
  }
  execFileSync(BIN, ['add-human', 'conf', '--owner'], { env, cwd: dir });
  token = /prattle_[\w-]+/.exec(execFileSync(BIN, ['add-agent', 'conf', 'suite'], { env, cwd: dir, encoding: 'utf8' }))![0];
  await new Promise<void>((r) => proxy.listen(0, '127.0.0.1', () => r()));
  const url = `http://127.0.0.1:${(proxy.address() as AddressInfo).port}`;
  for (const v of process.argv.slice(2)) {
    console.log(`\n===== spec version ${v} =====`);
    // Not execFileSync: the proxy runs in this process and must keep answering while the suite runs.
    const suite = spawn('npx', ['-y', '@modelcontextprotocol/conformance@0.1.16', 'server', '--url', url, ...(process.env.SCENARIO ? ['--scenario', process.env.SCENARIO] : ['--spec-version', v]), '-o', join(dir, `out-${v}`)], { stdio: 'inherit' });
    await new Promise((r) => suite.on('exit', r));
  }
} finally {
  proxy.close();
  server.kill();
  rmSync(dir, { recursive: true, force: true });
}
