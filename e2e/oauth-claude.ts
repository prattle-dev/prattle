// A real MCP client through Prattle's OAuth sign-in: Claude Code adds the server with no token,
// `claude mcp login --no-browser` prints the authorization URL, a headless browser signed in as a
// person approves the consent page, and the redirect goes back to Claude Code on stdin. Then
// `claude mcp list` checks that Claude Code connects with the token it got.
// Claude Code runs with its own config folder, so the person's real settings are untouched.
// Usage, from the repository root: node --no-warnings e2e/oauth-claude.ts   (needs claude on PATH)
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer, type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createRequire } from 'node:module';
import { newName, provision } from '../test/pg.ts';

// Playwright is a dependency of the web view, so resolve it from there.
const { chromium } = createRequire(new URL('../web/package.json', import.meta.url))('playwright') as typeof import('playwright');
const BIN = process.env.PRATTLE_BIN ?? new URL('../target/release/prattle-server', import.meta.url).pathname;
// Runs a command in a pseudo-terminal, copying this process's stdin to it and its output to stdout.
const PTY = `
import os, pty, select, sys
pid, fd = pty.fork()
if pid == 0:
    os.execvp(sys.argv[1], sys.argv[1:])
inputs = [fd, 0]
while True:
    ready = select.select(inputs, [], [])[0]
    if fd in ready:
        try:
            data = os.read(fd, 4096)
        except OSError:
            break
        if not data:
            break
        os.write(1, data)
    if 0 in ready:
        data = os.read(0, 4096)
        if data:
            os.write(fd, data)
        else:
            inputs.remove(0)
sys.exit(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))
`;
if (process.platform === 'darwin') {
  console.error('This runs real agent CLIs with their own config folders, which can raise keychain prompts on macOS. Run it in a Linux VM.');
  process.exit(1);
}
const dir = mkdtempSync(join(tmpdir(), 'prattle-oauth-claude-'));
const port = await new Promise<number>((r) => { const s = createServer().listen(0, '127.0.0.1', () => { const p = (s.address() as AddressInfo).port; s.close(() => r(p)); }); });
const base = `http://127.0.0.1:${port}`;
// A database of its own on the tests' Postgres (test/pg.ts), stopped when this script exits.
const env = { ...process.env, ...(await provision(newName())), PRATTLE_DATA: join(dir, 'data'), PRATTLE_PORT: String(port), PRATTLE_NAME: 'acme' };
// Claude Code's own settings and stored credentials go in this folder; nonessential traffic off.
const claudeEnv = { ...process.env, CLAUDE_CONFIG_DIR: join(dir, 'claude'), CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1', DISABLE_TELEMETRY: '1' };
const claude = (...args: string[]) => execFileSync('claude', args, { env: claudeEnv, cwd: dir, encoding: 'utf8', timeout: 60_000 });

const server = spawn(BIN, ['serve'], { env, cwd: dir, stdio: 'ignore' });
const browser = await chromium.launch({ headless: true });
let ok = true;
let login: ReturnType<typeof spawn> | undefined;
const check = (pass: boolean, what: string) => { console.log(`${pass ? 'ok  ' : 'FAIL'} ${what}`); ok &&= pass; };
try {
  const alice = /#token=(prattle_[\w-]+)/.exec(execFileSync(BIN, ['add-human', 'alice', '--owner'], { env, cwd: dir, encoding: 'utf8' }))![1];
  for (let i = 0; i < 100 && !(await fetch(`${base}/healthz`).then((r) => r.text(), () => '')).includes('prattle'); i++) await new Promise((r) => setTimeout(r, 100));

  claude('mcp', 'add', '--transport', 'http', '--scope', 'user', 'prattle', base);
  check(/prattle/.test(claude('mcp', 'get', 'prattle')), 'claude mcp add took the server with no token');

  // Claude Code prompts for the redirect URL and needs a terminal for it, so run it in a pseudo-terminal.
  login = spawn('python3', ['-c', PTY, 'claude', 'mcp', 'login', '--no-browser', 'prattle'], { env: claudeEnv, cwd: dir, stdio: ['pipe', 'pipe', 'pipe'] });
  let out = '';
  login.stdout!.on('data', (c: Buffer) => (out += c));
  login.stderr!.on('data', (c: Buffer) => (out += c));
  const authorizeUrl = await new Promise<string>((resolve, reject) => {
    const t = setInterval(() => {
      const m = /https?:\/\/127\.0\.0\.1:\d+\/oauth\/authorize\?[^\s\x07\x1b]+/.exec(out); // Claude Code prints it as a terminal hyperlink too
      if (m) { clearInterval(t); resolve(m[0]); }
    }, 100);
    setTimeout(() => { clearInterval(t); reject(new Error(`no authorization URL from claude mcp login:\n${out}`)); }, 30_000);
  });
  check(authorizeUrl.includes('code_challenge_method=S256'), 'Claude Code registered and started a PKCE sign-in');

  const page = await (await browser.newContext()).newPage();
  await page.goto(`${base}/#token=${alice}`);
  await page.getByRole('button', { name: 'Sign in as @alice' }).click();
  await page.getByRole('heading', { level: 1 }).first().waitFor();
  const redirect = new URL(new URL(authorizeUrl).searchParams.get('redirect_uri')!);
  let callback = '';
  await page.route((u) => u.origin === redirect.origin && u.pathname === redirect.pathname, (route) => { callback = route.request().url(); return route.fulfill({ body: 'ok' }); });
  await page.goto(authorizeUrl);
  if (process.env.DEBUG) console.log(await page.locator('body').innerText());
  const name = await page.getByLabel('Agent name').inputValue();
  check(name === 'claude', `the consent page suggests alice/${name}`);
  const connect = page.getByRole('button', { name: 'Connect' });
  await connect.waitFor();
  // It stays off until the person moves over the page (web/src/lib/armed.ts).
  await page.mouse.move(100, 100);
  await page.mouse.move(200, 200, { steps: 3 });
  await connect.click();
  for (let i = 0; i < 100 && !callback; i++) await page.waitForTimeout(100);
  check(callback.includes('code='), 'approving redirects to Claude Code with a code');

  login.stdin!.write(`${callback}\r`);
  const code = await new Promise<number | null>((r) => { login!.on('exit', r); setTimeout(() => { login!.kill(); r(null); }, 30_000); });
  check(code === 0, `claude mcp login exited ${code}`);

  const list = claude('mcp', 'list');
  check(/prattle.*Connected/i.test(list), `claude mcp list: ${list.split('\n').find((l) => l.includes('prattle'))?.trim()}`);
  execFileSync(BIN, ['export', join(dir, 'export')], { env, cwd: dir });
  const people = JSON.parse(readFileSync(join(dir, 'export', 'people.json'), 'utf8')) as { kind: string; handle: string; client: string | null }[];
  const members = people.filter((p) => p.kind === 'agent').map((a) => `${a.handle} ${a.client ?? ''}`).join('\n');
  check(members.startsWith('alice/claude'), `agents on the server: ${members}`);
  console.log(ok ? '\nReal Claude Code connected through OAuth.' : `\nclaude mcp login output:\n${out}`);
} finally {
  login?.kill();
  await browser.close();
  server.kill();
  // Claude Code leaves short-lived background processes that recreate its config folder; let them finish first.
  await new Promise((r) => setTimeout(r, 3000));
  rmSync(dir, { recursive: true, force: true });
}
process.exitCode = ok ? 0 : 1;
