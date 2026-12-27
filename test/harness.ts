// Runs a Prattle server as a child process and drives it only from outside: HTTP, MCP, the CLI and
// SQL on its Postgres database (test/pg.ts). SERVER_CMD is the command that runs the CLI (split on
// spaces); the harness appends `serve` or a command such as `add-human alice`. The default is this
// repo's Rust server. CLIENT_CMD runs `hook` and `watch`; the default is the client binary.
import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync, writeSync } from 'node:fs';
import { createServer, type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { OAuthClientMetadata, OAuthClientProvider, OAuthDiscoveryState, StoredOAuthClientInformation, StoredOAuthTokens } from '@modelcontextprotocol/client';
import { dropDatabase, newName, objects, provision, Sql } from './pg.ts';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
// The default is the release build of the server (`cargo build --release`).
export const COMMAND = process.env.SERVER_CMD?.split(' ').filter(Boolean) ?? ['target/release/prattle-server'];
// The command that runs beside an agent, with only `hook` and `watch` (crates/client).
export const CLIENT = process.env.CLIENT_CMD?.split(' ').filter(Boolean) ?? ['target/release/prattle'];
// A developer's own PRATTLE_URL or PRATTLE_TOKEN must not reach the servers under test, nor their
// AWS profile or libpq settings, which would point the server's S3 and Postgres clients elsewhere.
const ENV = Object.fromEntries(Object.entries(process.env).filter(([k]) => !/^(PRATTLE_|AWS_|PG[A-Z])/.test(k)));
// PRATTLE_TEST_SERVER_LOG=1 also copies every server's stdout and stderr to the test run's stderr, each
// line tagged with the server's name and port, for a 500 whose cause only the server logged.
const ECHO = !!process.env.PRATTLE_TEST_SERVER_LOG;

// Every child still running when the test process exits is killed, even after a failure. With
// --test-force-exit the process exits once its tests and hooks end, so a server that a failed cleanup left
// running can't hold the run open; it's named here and fails the file.
export const running = new Set<ChildProcess>();
process.on('exit', () => {
  for (const p of running) {
    writeSync(2, `Killed ${[basename(p.spawnargs[0]), ...p.spawnargs.slice(1)].join(' ')} (pid ${p.pid}), still running when this test file ended.\n`);
    p.kill('SIGKILL');
    process.exitCode = 1;
  }
});

// The server's documented token estimate (docs/self-hosting.md, Limits): 0.75 per ASCII byte, 1 per other UTF-8 byte.
export const RESPONSE_TOKENS = 4000;
export function tokens(text: string): number {
  const bytes = Buffer.byteLength(text);
  const ascii = text.replace(/[^\x00-\x7f]/g, '').length;
  return Math.ceil(0.75 * ascii + (bytes - ascii));
}

/** A login as `prattle login` makes it for the server at `server` (login.rs): the secret, the hash its link carries, what it sends to have its start signed, and the code it shows for a start. */
export function newLogin(server: string, secret = randomBytes(32).toString('hex')) {
  const hash = (s: string) => createHash('sha256').update(s).digest('hex').slice(0, 32);
  const h = hash(`${secret} ${server}`);
  const code = (start: string) => hash(`${h} ${start}`).toUpperCase().replace(/^(.{4})(.{4}).*/, '$1-$2');
  return { secret, server, h, mark: hash(`login ${h}`), code };
}

export const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

// Polls `cond` every `every` ms. A condition that makes a request polls slowly enough to stay under the
// limits it counts against.
export async function until(cond: () => boolean | Promise<boolean>, what: string, ms = 10_000, every = 20): Promise<void> {
  const deadline = Date.now() + ms;
  while (!(await cond())) {
    if (Date.now() > deadline) throw new Error(`Timed out after ${ms} ms waiting for ${what}`);
    await sleep(every);
  }
}

// The id of the message a post tool call created, from its first line: "Posted m12 in #general...".
export function idOf(text: string): string {
  const m = /^Posted (m\d+) /.exec(text);
  if (!m) throw new Error(`Not a post result: ${text}`);
  return m[1];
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

async function isPrattle(base: string): Promise<boolean> {
  try {
    const res = await fetch(`${base}/healthz`, { signal: AbortSignal.timeout(1000) });
    return ((await res.json()) as { service?: string }).service === 'prattle';
  } catch {
    return false;
  }
}

const TIMEOUT = Symbol('timeout');
async function within<T>(p: Promise<T>, ms: number): Promise<T | typeof TIMEOUT> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<typeof TIMEOUT>((r) => (timer = setTimeout(r, Math.max(0, ms), TIMEOUT)));
  try {
    return await Promise.race([p, late]);
  } finally {
    clearTimeout(timer);
  }
}

// The text of a live response (server-sent events), read only as far as a test needs and never
// for longer than the given time, so a missing event fails the test instead of hanging it.
// The MCP SDK's OAuth client state, kept in memory instead of a client's credential store.
export class MemoryProvider implements OAuthClientProvider {
  redirectUrl: string;
  info: StoredOAuthClientInformation | undefined;
  saved: StoredOAuthTokens | undefined;
  verifier = '';
  discovery: OAuthDiscoveryState | undefined;
  authUrl: URL | undefined;
  constructor(redirectUrl: string) {
    this.redirectUrl = redirectUrl;
  }
  get clientMetadata(): OAuthClientMetadata {
    return { client_name: 'Claude Code', redirect_uris: [this.redirectUrl], grant_types: ['authorization_code', 'refresh_token'], response_types: ['code'], token_endpoint_auth_method: 'none' };
  }
  state = () => 'st-sdk';
  clientInformation = () => this.info;
  saveClientInformation = (i: StoredOAuthClientInformation) => void (this.info = i);
  tokens = () => this.saved;
  saveTokens = (t: StoredOAuthTokens) => void (this.saved = t);
  redirectToAuthorization = (url: URL) => void (this.authUrl = url);
  saveCodeVerifier = (v: string) => void (this.verifier = v);
  codeVerifier = () => this.verifier;
  saveDiscoveryState = (s: OAuthDiscoveryState) => void (this.discovery = s);
  discoveryState = () => this.discovery;
}

export class StreamText {
  text = '';
  ended = false;
  #reader: ReadableStreamDefaultReader<Uint8Array>;
  #decoder = new TextDecoder();
  #pending: Promise<ReadableStreamReadResult<Uint8Array> | null> | null = null;

  constructor(res: Response) {
    if (!res.body) throw new Error(`No body (HTTP ${res.status})`);
    this.#reader = res.body.getReader();
  }

  async until(done: (text: string) => boolean, ms = 10_000): Promise<string> {
    const deadline = Date.now() + ms;
    while (!this.ended && !done(this.text) && Date.now() < deadline) {
      // A read that timed out stays pending and is picked up next time, so no chunk is lost.
      this.#pending ??= this.#reader.read().catch(() => null);
      const chunk = await within(this.#pending, deadline - Date.now());
      if (chunk === TIMEOUT) break;
      this.#pending = null;
      if (!chunk || chunk.done) this.ended = true;
      else this.text += this.#decoder.decode(chunk.value, { stream: true });
    }
    return this.text;
  }

  // Whether the server ended the response within ms.
  async closes(ms: number): Promise<boolean> {
    await this.until(() => false, ms);
    return this.ended;
  }
}

export type Limits = Record<string, unknown>;
export interface Config {
  name?: string;
  limits?: Limits;
}
export interface CliResult {
  code: number;
  stdout: string;
  stderr: string;
}
export interface RpcOptions {
  modern?: boolean;
  headers?: Record<string, string>;
  id?: number | null;
}

// One server with its own data dir (`dir`, also PRATTLE_DATA for CLI commands), port, database and
// bucket (both named `database`, created on the first start or CLI command).
export class PrattleServer {
  root: string;
  dir: string;
  tmp: string;
  port = 0;
  config: Config;
  env: Record<string, string>;
  output = '';
  // How the last server process ended.
  exited: { code: number | null; signal: string | null } | null = null;
  database: string;
  // SQL as prattle_owner over the server's database; see test/pg.ts.
  pg: Sql;
  #proc: ChildProcess | null = null;
  #settings: Record<string, string> = {};
  #provisioned: Promise<void> | null = null;

  constructor(config: Config = {}, env: Record<string, string> = {}) {
    this.root = mkdtempSync(join(tmpdir(), 'prattle-test-'));
    this.dir = join(this.root, 'data');
    // XDG_STATE_HOME for `prattle hook` and `watch`, which keep their files in its prattle folder.
    this.tmp = join(this.root, 'tmp');
    mkdirSync(this.dir);
    mkdirSync(this.tmp);
    this.config = config;
    this.env = env;
    this.database = newName();
    this.pg = new Sql(this.database, () => this.#provision());
    this.#writeConfig();
  }

  // SQL as the server's one workspace, with row-level security; see test/pg.ts.
  get sql(): Sql {
    return this.pg.workspace();
  }

  #provision(): Promise<void> {
    this.#provisioned ??= provision(this.database).then((s) => {
      this.#settings = s;
    });
    return this.#provisioned;
  }

  get base(): string {
    return `http://127.0.0.1:${this.port}`;
  }

  #writeConfig(): void {
    writeFileSync(join(this.dir, 'config.json'), JSON.stringify(this.config));
  }

  #childEnv(extra: Record<string, string> = {}): Record<string, string | undefined> {
    return { ...ENV, ...this.#settings, PRATTLE_DATA: this.dir, PRATTLE_HOST: '127.0.0.1', PRATTLE_PORT: String(this.port), ...this.env, ...extra };
  }

  #log(chunk: Buffer): void {
    this.output = (this.output + chunk.toString()).slice(-1_000_000);
    if (ECHO) process.stderr.write(chunk.toString().replace(/^(?=.)/gm, `[${this.config.name ?? 'server'}:${this.port}] `));
  }

  // Runs `${SERVER_CMD} <args>` against this data dir and database, or `${CLIENT_CMD} <args>` for hook and
  // watch, with `input` on stdin (closed either way, so `prattle hook` doesn't wait for a client's JSON).
  // Never rejects for a non-zero exit.
  async cli(args: string[], env: Record<string, string> = {}, input = ''): Promise<CliResult> {
    await this.#provision();
    const [cmd, ...pre] = ['hook', 'watch'].includes(args[0]) ? CLIENT : COMMAND;
    return new Promise((resolve, reject) => {
      const child = execFile(cmd, [...pre, ...args], { cwd: ROOT, env: this.#childEnv(env), timeout: 30_000 }, (err, stdout, stderr) => {
        running.delete(child);
        if (err && typeof err.code !== 'number') return reject(err);
        resolve({ code: err ? Number(err.code) : 0, stdout, stderr });
      });
      // A command can exit before reading its input, and the write then fails with EPIPE; the exit code and
      // output cli() resolves with say what happened. With no input there's no write to fail.
      child.stdin?.on('error', (e: NodeJS.ErrnoException) => {
        if (e.code !== 'EPIPE') reject(e);
      });
      if (input) child.stdin?.end(input);
      else child.stdin?.destroy();
      running.add(child);
    });
  }

  async #ok(args: string[]): Promise<string> {
    const r = await this.cli(args);
    if (r.code !== 0) throw new Error(`prattle ${args.join(' ')} exited ${r.code}: ${r.stderr}${r.stdout}`);
    return r.stdout;
  }

  // Returns the sign-in token printed by `prattle-server add-human`.
  async addHuman(handle: string, admin = false): Promise<string> {
    const out = await this.#ok(['add-human', handle, ...(admin ? ['--owner'] : [])]);
    const m = /#token=(prattle_[A-Za-z0-9_-]+)/.exec(out);
    if (!m) throw new Error(`No token in: ${out}`);
    return m[1];
  }

  // Returns the agent token printed by `prattle-server add-agent`.
  async addAgent(human: string, name: string): Promise<string> {
    const out = await this.#ok(['add-agent', human, name]);
    const m = /\bprattle_[A-Za-z0-9_-]{20,}/.exec(out);
    if (!m) throw new Error(`No token in: ${out}`);
    return m[0];
  }

  async start(): Promise<this> {
    await this.#provision();
    const fresh = !this.port;
    if (fresh) this.port = await freePort();
    for (let attempt = 1; ; attempt++) {
      const failure = await this.#serve();
      if (!failure) return this;
      // Another process took the port: pick a new one on a first start, or wait for ours on a restart.
      if (attempt >= 10 || !/EADDRINUSE/.test(failure.message)) throw failure;
      if (fresh) this.port = await freePort();
      else await sleep(100);
    }
  }

  async #serve(): Promise<Error | null> {
    const [cmd, ...pre] = COMMAND;
    const from = this.output.length;
    const proc = spawn(cmd, [...pre, 'serve'], { cwd: ROOT, env: this.#childEnv(), stdio: ['ignore', 'pipe', 'pipe'] });
    running.add(proc);
    this.#proc = proc;
    let gone = false;
    proc.on('error', (err) => {
      gone = true;
      this.output += `${err.message}\n`;
    });
    proc.on('exit', (code, signal) => {
      gone = true;
      this.exited = { code, signal };
      running.delete(proc);
    });
    proc.stdout?.on('data', (c: Buffer) => this.#log(c));
    proc.stderr?.on('data', (c: Buffer) => this.#log(c));
    const deadline = Date.now() + 15_000;
    for (;;) {
      if (gone) {
        this.#proc = null;
        return new Error(`The server exited before answering /healthz:\n${this.output.slice(from)}`);
      }
      // /healthz names the service, so this is ours and not another app on the port.
      if (await isPrattle(this.base)) return null;
      if (Date.now() > deadline) {
        await this.stop();
        return new Error(`The server did not answer /healthz within 15 s:\n${this.output.slice(from)}`);
      }
      await sleep(50);
    }
  }

  async stop(): Promise<void> {
    const proc = this.#proc;
    this.#proc = null;
    if (!proc) return;
    if (proc.exitCode === null && proc.signalCode === null) {
      const exited = new Promise((r) => proc.once('exit', r));
      proc.kill('SIGTERM');
      const force = setTimeout(() => proc.kill('SIGKILL'), 3000);
      await exited;
      clearTimeout(force);
    }
    running.delete(proc);
  }

  // Limits are read from config.json at startup, so changing them means a restart on the same port.
  async setLimits(limits: Limits): Promise<void> {
    this.config = { ...this.config, limits };
    this.#writeConfig();
    await this.stop();
    await this.start();
  }

  // Runs fn with some limits changed, then puts the earlier limits back.
  async withLimits<T>(patch: Limits, fn: () => Promise<T>): Promise<T> {
    const saved = this.config.limits ?? {};
    await this.setLimits({ ...saved, ...patch });
    try {
      return await fn();
    } finally {
      await this.setLimits(saved);
    }
  }

  // The keys in the server's bucket under a prefix, such as w/<workspace_id>/.
  async objects(prefix = ''): Promise<string[]> {
    await this.#provision();
    return objects(this.database, prefix);
  }

  async destroy(): Promise<void> {
    await this.stop();
    await this.pg.close();
    if (this.#provisioned) await dropDatabase(this.database);
    rmSync(this.root, { recursive: true, force: true });
  }

  async rpc(token: string, method: string, params: Record<string, any> = {}, { modern = false, headers = {}, id = 1 }: RpcOptions = {}): Promise<{ status: number; body: any }> {
    const meta = { 'io.modelcontextprotocol/protocolVersion': '2026-07-28', 'io.modelcontextprotocol/clientInfo': { name: 'test', version: '1' }, 'io.modelcontextprotocol/clientCapabilities': {} };
    const body = { jsonrpc: '2.0', ...(id !== null && { id }), method, params: modern ? { ...params, _meta: meta } : params };
    const h: Record<string, string> = { 'content-type': 'application/json', accept: 'application/json, text/event-stream', authorization: `Bearer ${token}`, ...headers };
    if (modern) Object.assign(h, { 'mcp-protocol-version': '2026-07-28', 'mcp-method': method, ...(params.name && { 'mcp-name': params.name }) }, headers);
    const res = await fetch(this.base, { method: 'POST', headers: h, body: JSON.stringify(body) });
    return { status: res.status, body: res.status === 202 ? null : await res.json() };
  }

  async call(token: string, name: string, args: Record<string, unknown> = {}): Promise<{ text: string; error: boolean }> {
    const { status, body } = await this.rpc(token, 'tools/call', { name, arguments: args });
    const r = body?.result;
    if (!r) throw new Error(`tools/call ${name} got HTTP ${status}: ${JSON.stringify(body)}`);
    return { text: r.content[0].text, error: r.isError };
  }
}
