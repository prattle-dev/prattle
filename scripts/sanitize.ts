// Builds the server and the prattle client twice, with AddressSanitizer and with ThreadSanitizer (they
// can't share a build), runs the unit tests (without doc tests, which rustdoc would build unsanitized), the
// black-box tests (SERVER_CMD and CLIENT_CMD naming the sanitized builds) and a short load test against each, runs the
// unit tests Miri can run under Miri, checks the dependencies that ship against published security advisories, and exits
// non-zero on any sanitizer or Miri report, failed test, failed call or advisory (NPM_AUDIT, below).
//
//   npm run sanitize                         both builds, Miri and the advisory check, every part
//   npm run sanitize -- --only thread        one build (address or thread) with Miri and the advisory check,
//                                            or --only audit for the advisory check alone, in a few seconds
//   npm run sanitize -- --skip bench,miri    leave out parts: build, unit, suite, bench, miri, audit
//   npm run sanitize -- --baseline           also run the load test against the release build
//   npm run sanitize -- --keep               keep the builds, for a later run with --skip build
//   npm run sanitize -- --plan <file.json>   check another crate built on this server's library, as PLAN's
//                                            fields say; a plan with "record" records a full pass
//   npm run sanitize -- --names              only check that every test the plan names for Miri exists, as
//                                            every run does first; a test runs it per commit
//
// What it checks is PLAN: this workspace's prattle-server by default. Both builds use the nightly Rust
// pinned in NIGHTLY with -Zbuild-std, so the standard library is instrumented too (ThreadSanitizer reports
// false races without it), with debug assertions and overflow checks on, and go to
// target/sanitize/<plan>/<address|thread>/, apart from the normal builds. Each is 5 to 30 GB, so once a
// run writes its summary it deletes them and Miri's build (target/sanitize/<plan>/miri/), keeping the logs,
// unless --keep; the next run rebuilds them in minutes.
// AddressSanitizer includes LeakSanitizer on Linux; macOS on Arm has no leak checking, so there it runs
// with detect_leaks=0. The C code in dependencies (aws-lc) isn't instrumented, and the server keeps the
// system allocator under a sanitizer instead of mimalloc (build.rs).
//
// Every sanitized process writes its reports to target/sanitize/<plan>/<build>/logs/<part>.<pid>
// (log_path), so a report from a server the tests started isn't lost in their output; each part's own
// output goes to target/sanitize/<plan>/<build>/<part>.log. The summary, with each report's first
// stack, goes to target/sanitize/<plan>/summary.md. Suppressions go in scripts/sanitize/ (asan.supp,
// lsan.supp, tsan.supp): one entry for each report from a dependency that's a known false positive, or a known
// bug with no fixed release, as narrow as the report, with its reason and a link (tsan.supp's header has how).
//
// Needs rustup, cargo-audit (`cargo install cargo-audit --locked`), `npm ci`, openssl, and Postgres 17 and
// VersityGW as test/pg.ts finds them (on another machine, eval "$(scripts/test-tools.sh fetch
// ~/.cache/prattle-test-tools)" first). The advisory check needs the network, for RustSec's database and npm's.
// Installs the pinned nightly with rust-src (and miri) if missing, and builds web/dist from this checkout.
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import { closeSync, existsSync, mkdirSync, openSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { cpus } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

// The last nightly before https://github.com/rust-lang/rust/issues/166163, with which every program built
// with ThreadSanitizer crashes at start on Linux arm64. Move it forward once that's fixed.
const NIGHTLY = 'nightly-2026-10-15';
// The load test: messages, seconds per call type, clients.
const BENCH = [20_000, 3, 16];
// The unit tests Miri runs (a plan's "miri"), slowest first: every one that needs no Postgres, S3 store,
// tokio I/O driver or C code (aws-lc's hashes and HMACs) and finishes under Miri within a minute. Run in
// MIRI_SHARDS groups at once, in the plan's crate.
const MIRI_SHARDS = 4;
// The advisory check, the audit part. cargo audit fails on any RustSec vulnerability in the plan's
// Cargo.lock files and lists unmaintained and yanked crates without failing; an advisory to accept goes in
// .cargo/audit.toml's [advisories] ignore beside the lockfile, with a comment saying why. npm audit covers
// the npm packages that ship, without devDependencies: web/'s, which the server embeds, and the plan's.
// The root package holds only test tools. It fails on high and critical advisories, apart from NPM_IGNORE.
const NPM_AUDIT = ['web'];
// An npm advisory with no fixed version that doesn't affect Prattle: its GHSA id, and why. Keep each one narrow.
const NPM_IGNORE: Record<string, string> = {};
// A server built with ThreadSanitizer on Linux never runs its SIGTERM handler (still running 30 s after the
// signal): the runtime holds an asynchronous signal until the thread it landed on calls a function the
// runtime intercepts, and the server's main thread, which Linux prefers for a process's signals, sleeps in
// a futex system call, which isn't one. So these tests of a graceful stop are left out there; macOS runs
// them under ThreadSanitizer, and the AddressSanitizer build runs them on Linux.
// A plan's "skipOnLinuxTsan" adds its own.
const SKIP_ON_LINUX_TSAN = [
  'a request that never finishes holds the stop for PRATTLE_DRAIN_SECONDS and no longer',
  'prattle watch reconnects after the wait the server gives when it is stopping',
  'on SIGTERM the server takes no new connections',
];
const ROOT = fileURLToPath(new URL('..', import.meta.url));

// What a run builds and checks. Folders are relative to the repository.
interface Plan {
  name: string;
  /** The cargo folder that builds `bin`. */
  crate: string;
  bin: string;
  /** Cargo folders whose unit tests run (test/unit.ts), and whose Cargo.lock cargo audit reads. */
  units: string[];
  /** Folders of black-box tests, and their environment (test/pg.ts's settings). */
  tests: string[];
  env: Record<string, string>;
  /** The web view's build: its environment (vite.config.ts), and what the crate embeds. */
  web: Record<string, string>;
  /** The load test, if the plan has one. */
  bench?: string;
  /** Miri's tests in each cargo folder. */
  miri: { crate: string; tests: string[] }[];
  /** Cargo features a cargo folder's unit tests and Miri run turn on, such as "some-crate/some-feature". */
  features?: Record<string, string>;
  skipOnLinuxTsan?: string[];
  /** npm folders that ship, besides web/. */
  npm?: string[];
  /** Whether a full run that passes records the pass for its commit. */
  record?: boolean;
  /** A folder of Python tests (*_test.py) the plan's deploy runs, and refuses a commit that fails: run first, in the
   *  same bare environment, and a failure ends the run at once. */
  python?: string;
}
const PUBLIC: Plan = {
  name: 'server',
  crate: '.',
  bin: 'prattle-server',
  units: ['.'],
  tests: ['test'],
  env: {},
  web: {},
  record: true,
  miri: [{ crate: '.', tests: [
    'secrets::tests::small_rules',
    'guard::tests::clean_text_drops_hidden_characters',
    'search::tests::typed_filters',
    'search::tests::snippets',
    'events::tests::notices_round_trip_and_stay_small',
    'search::tests::web_queries',
    'core::tests::head_and_tail_lines',
    'client::tests::watch_skips_reads_its_person_and_builds_the_notification',
    'client::tests::watch_waits_for_a_running_session_and_leaves_one_it_cannot_resume',
    'client::tests::the_hook_learns_which_threads_a_session_started_from_each_clients_input',
    'core::tests::mentions_and_ids',
    'core::tests::notices',
    'core::tests::reactions_count_people',
    'files::tests::view_kinds',
    'guard::tests::shares_per_task',
    'guard::tests::waits_in_words',
    'http::tests::urls',
    'http::tests::trusted_proxies',
    'http::tests::client_address_behind_proxies',
    'http::tests::retry_after_on_rate_limits',
    'js::tests::lone_surrogates',
    'js::tests::dates_and_numbers',
    'oauth::tests::redirect_uris',
    'request_log::tests::refused_lines_once_a_minute_per_network',
    'search::tests::stems',
    'search::tests::code_span_windows',
    'search::tests::file_parts',
    'setup::tests::named_servers_for_people_in_several_workspaces',
    'setup::tests::the_workspace_snippet_names_its_address_after_the_first_paragraph',
    'stats::tests::windows_are_whole_days_in_the_zone_ending_on_the_day',
    'tools::tests::text_helpers',
    'tools::tests::near_names',
    'tools::tests::which_calls_write',
    'tools::tests::sign_in_window',
    'tools::tests::who_was_asked',
    'secrets::tests::entropy_as_gitleaks',
  ] }],
};
const args = process.argv.slice(2);
const value = (flag: string) => {
  const i = args.indexOf(flag);
  return i >= 0 ? args[i + 1] : undefined;
};
const PLAN: Plan = value('--plan') ? JSON.parse(readFileSync(join(ROOT, value('--plan')!), 'utf8')) : PUBLIC;
const SERVER = join(ROOT, PLAN.crate);
const OUT = join(ROOT, 'target', 'sanitize', PLAN.name);
const MIRI_TESTS = PLAN.miri.flatMap((m) => m.tests);
/** The --features a cargo folder's tests build with, from the plan. */
const features = (crate: string) => (PLAN.features?.[crate] ? ['--features', PLAN.features[crate]] : []);
SKIP_ON_LINUX_TSAN.push(...(PLAN.skipOnLinuxTsan ?? []));
NPM_AUDIT.push(...(PLAN.npm ?? []));
const SUPPRESSIONS = join(ROOT, 'scripts', 'sanitize');
const LEAKS = process.platform === 'linux';
const BUILDS = ['address', 'thread'] as const;
const PARTS = ['build', 'unit', 'suite', 'bench', 'miri', 'audit'] as const;
type Build = (typeof BUILDS)[number];
type Part = (typeof PARTS)[number];

const only = value('--only');
const skip = new Set((value('--skip') ?? '').split(',').filter(Boolean));
const known = new Set(['--only', '--skip', '--baseline', '--keep', '--plan', '--names', only, value('--skip'), value('--plan')]);
if ((only && only !== 'audit' && !BUILDS.includes(only as Build)) || [...skip].some((p) => !PARTS.includes(p as Part)) || args.some((a) => !known.has(a))) {
  console.error('Usage: npm run sanitize -- [--only address|thread|audit] [--skip build,unit,suite,bench,miri,audit] [--baseline] [--keep] [--plan <file.json>] [--names]');
  process.exit(2);
}
// Each Miri test, as `module::tests::name`, is a `fn name(` in its module's file (module.rs, or the file a
// `#[path]` gives it): one the plan names that no longer exists would otherwise surface only when Miri runs, minutes in.
{
  const sources = execFileSync('git', ['ls-files', '*.rs'], { cwd: ROOT, encoding: 'utf8' }).split('\n').filter(Boolean);
  const text = new Map(sources.map((f) => [f, readFileSync(join(ROOT, f), 'utf8')]));
  const pathed = [...text].flatMap(([f, s]) => [...s.matchAll(/#\[path = "([^"]+)"\]\s*(?:pub(?:\([^)]*\))? )?mod (\w+)/g)].map((m) => [m[2], join(f, '..', m[1])]));
  const missing = MIRI_TESTS.filter((test) => {
    const parts = test.split('::');
    const module = parts[parts.lastIndexOf('tests') - 1];
    const files = [...sources.filter((f) => f.endsWith(`/${module}.rs`) || f.endsWith(`/${module}/mod.rs`)), ...pathed.filter(([m]) => m === module).map(([, f]) => f)];
    return !files.some((f) => text.get(f)?.includes(`fn ${parts.at(-1)}(`));
  });
  if (missing.length) {
    console.error(`${PLAN.name}: no test for ${missing.join(', ')}. Take it out of the plan's Miri tests, or fix its name.`);
    process.exit(1);
  }
  if (args.includes('--names')) {
    console.log(`${PLAN.name}: all ${MIRI_TESTS.length} Miri tests exist.`);
    process.exit(0);
  }
}
const builds = BUILDS.filter((b) => !only || b === only);
const baseline = args.includes('--baseline');
const miri = !skip.has('miri') && only !== 'audit' && MIRI_TESTS.length > 0;
const audit = !skip.has('audit');
// Called once the summary is written, on a pass or a failure.
function removeBuilds() {
  if (args.includes('--keep')) return;
  rmSync(join(OUT, 'miri'), { recursive: true, force: true });
  for (const build of BUILDS) {
    const dir = join(OUT, build);
    for (const entry of existsSync(dir) ? readdirSync(dir) : []) if (entry !== 'logs' && !entry.endsWith('.log')) rmSync(join(dir, entry), { recursive: true, force: true });
  }
}

// The children running now, so a stop reaches them and their own cleanup (Postgres, VersityGW, servers) runs.
const children = new Set<ChildProcess>();
let stopping = false;
for (const signal of ['SIGINT', 'SIGTERM'] as const) {
  process.on(signal, () => {
    stopping = true;
    for (const c of children) c.kill(signal);
    if (!children.size) process.exit(130);
  });
}

interface Ran { code: number; seconds: number; output: string; log: string; late: boolean }
// Runs a command with its output in a log file, which the caller reads afterward. After `limit` seconds
// it's interrupted, as Ctrl-C would, and killed a minute later.
async function run(cmd: string, argv: string[], cwd: string, env: NodeJS.ProcessEnv, log: string, limit = Infinity): Promise<Ran> {
  if (stopping) process.exit(130);
  const started = performance.now();
  const fd = openSync(log, 'w');
  const proc = spawn(cmd, argv, { cwd, env, stdio: ['ignore', fd, fd] });
  closeSync(fd);
  children.add(proc);
  let late = false;
  const timers = Number.isFinite(limit) ? [setTimeout(() => ((late = true), proc.kill('SIGINT')), limit * 1000), setTimeout(() => proc.kill('SIGKILL'), (limit + 60) * 1000)] : [];
  const code = await new Promise<number>((resolve) => {
    proc.on('exit', (c, signal) => resolve(c ?? (signal ? 128 : 1)));
    proc.on('error', (e) => {
      writeFileSync(log, `Couldn't run ${cmd}: ${e.message}\n`, { flag: 'a' });
      resolve(1);
    });
  });
  for (const t of timers) clearTimeout(t);
  children.delete(proc);
  if (stopping && !children.size) process.exit(130);
  return { code, seconds: Math.round((performance.now() - started) / 1000), output: readFileSync(log, 'utf8'), log, late };
}

const tail = (text: string, n = 30) => text.trimEnd().split('\n').slice(-n).join('\n');
const say = (line: string) => console.log(`${new Date().toTimeString().slice(0, 8)} ${line}`);

function cargoEnv(build: Build, target: string): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    RUSTUP_TOOLCHAIN: NIGHTLY,
    CARGO_TARGET_DIR: join(OUT, build),
    // An explicit target keeps the sanitizer off build scripts and proc macros.
    CARGO_BUILD_TARGET: target,
    CARGO_UNSTABLE_BUILD_STD: 'std',
    CARGO_PROFILE_FAST_DEBUG: 'line-tables-only',
    // Legacy mangling, so atos and llvm-symbolizer print readable Rust names in the stacks.
    RUSTFLAGS: [`-Zsanitizer=${build}`, '-Cdebug-assertions', '-Coverflow-checks=on', '-Cforce-frame-pointers=yes', '-Csymbol-mangling-version=legacy', '-Zunstable-options'].join(' '),
  };
  delete env.CARGO_ENCODED_RUSTFLAGS;
  return env;
}

// The runtime's options: reports to files named for the part, and the suppressions file if there is one.
function sanitizerEnv(build: Build, part: string): Record<string, string> {
  const logPath = `"${join(OUT, build, 'logs', part)}"`;
  const supp = (name: string) => (existsSync(join(SUPPRESSIONS, name)) ? [`suppressions="${join(SUPPRESSIONS, name)}"`] : []);
  if (build === 'address') {
    // verbosity=1 writes a few lines to the log file as each process starts, so the summary can count
    // the processes that ran sanitized.
    const asan = [`log_path=${logPath}`, 'verbosity=1', 'abort_on_error=0', `detect_leaks=${LEAKS ? 1 : 0}`, 'check_initialization_order=1', 'strict_string_checks=1', ...supp('asan.supp')];
    return { ASAN_OPTIONS: asan.join(':'), ...(LEAKS && { LSAN_OPTIONS: supp('lsan.supp').join(':') }) };
  }
  // halt_on_error=0: a server keeps running after a race, so one run finds every race it reaches.
  // atexit_sleep_ms=0: no extra second at exit, which the timed stop and flag tests would count.
  const tsan = [`log_path=${logPath}`, 'abort_on_error=0', 'halt_on_error=0', 'atexit_sleep_ms=0', 'history_size=7', 'second_deadlock_stack=1', ...supp('tsan.supp')];
  return { TSAN_OPTIONS: tsan.join(':') };
}

interface Report { title: string; stack: string[]; file: string; count: number }
const HEADER = /\b(?:ERROR|WARNING|FATAL): (?:AddressSanitizer|LeakSanitizer|ThreadSanitizer)\b|Sanitizer: CHECK failed|Sanitizer CHECK failed/;
// The reports in a build's log files, one entry per distinct report with how many processes had it,
// and for AddressSanitizer how many processes of each part ran under it and how many checked for leaks
// as they exited (a killed process doesn't).
function collect(build: Build): { reports: Report[]; processes: Record<string, number>; leakChecks: Record<string, number> } {
  const dir = join(OUT, build, 'logs');
  const found = new Map<string, Report>();
  const processes: Record<string, number> = {};
  const leakChecks: Record<string, number> = {};
  for (const file of existsSync(dir) ? readdirSync(dir).sort() : []) {
    const lines = readFileSync(join(dir, file), 'utf8').split('\n');
    const part = file.split('.')[0];
    if (lines.some((l) => l.includes('AddressSanitizer Init done'))) processes[part] = (processes[part] ?? 0) + 1;
    if (lines.some((l) => l.includes('LeakSanitizer: checking for leaks'))) leakChecks[part] = (leakChecks[part] ?? 0) + 1;
    lines.forEach((line, i) => {
      if (!HEADER.test(line)) return;
      // The report's SUMMARY line names the kind and the function; the header line only the kind.
      const end = lines.findIndex((l, j) => j > i && HEADER.test(l));
      const summary = lines.slice(i, end > 0 ? end : undefined).find((l) => l.startsWith('SUMMARY: '));
      const title = (summary ?? line).replace(/^==\d+==/, '').replace(/ \(pid=\d+\)/, '').replace(/\/\S+\/(\S+\/\S+:)/g, '…/$1').replace(/0x[0-9a-f]+/g, '0x…').trim();
      const start = lines.findIndex((l, j) => j > i && /^\s*#0 /.test(l));
      const stack: string[] = [];
      for (let j = start; start > 0 && j < lines.length && /^\s*#\d+ /.test(lines[j]) && stack.length < 12; j++) stack.push(lines[j].trim());
      // The same report from another process: the same kind and top frames, whatever the addresses.
      const frames = stack.slice(0, 4).map((f) => f.replace(/0x[0-9a-f]+/g, '').replace(/::h[0-9a-f]{16}/g, '').replace(/\(\S+\+\)/, ''));
      const key = [title.replace(/ (on address|at pc|bp|sp) 0x…/g, ''), ...frames].join('\n');
      const seen = found.get(key);
      if (seen) seen.count++;
      else found.set(key, { title, stack, file, count: 1 });
    });
  }
  return { reports: [...found.values()], processes, leakChecks };
}

interface BenchRow { name: string; rps: number; p50_ms: number; p95_ms: number; p99_ms: number; errors: number }
function benchRows(output: string): { rows: BenchRow[]; rss?: string } {
  const rows: BenchRow[] = [];
  for (const m of output.matchAll(/^(\w+)\s+(\{"rps".*\})$/gm)) rows.push({ name: m[1], ...JSON.parse(m[2]) });
  return { rows, rss: /^server: peak resident memory (\d+ MB)/m.exec(output)?.[1] };
}

mkdirSync(OUT, { recursive: true });
let python = '';
if (PLAN.python) {
  const log = join(OUT, 'python.log');
  say(`Python tests in ${PLAN.python}, as the deploy runs them (${log})`);
  const bare = { PATH: process.env.PATH, HOME: process.env.HOME, TMPDIR: process.env.TMPDIR ?? '/tmp', LANG: process.env.LANG ?? 'en_US.UTF-8', PYTHONDONTWRITEBYTECODE: '1' };
  const r = await run('python3', ['-m', 'unittest', 'discover', '-p', '*_test.py'], join(ROOT, PLAN.python), bare, log);
  if (r.code !== 0) {
    const failed = `Python tests in ${PLAN.python} exited ${r.code}, so the deploy would refuse this commit (${log})`;
    writeFileSync(join(OUT, 'summary.md'), `# Sanitizer run: FAILED\n\n## Failures\n\n- ${failed}\n`);
    removeBuilds();
    console.error(`${tail(r.output)}\n\n${failed}`);
    process.exit(1);
  }
  python = `## Python tests\n\n${PLAN.python}: ${/^Ran (\d+) tests?/m.exec(r.output)?.[1] ?? '?'} passed, ${r.seconds} s.`;
}
// The pinned nightly builds the sanitized servers and runs Miri; --only audit needs neither.
const nightly = builds.length > 0 || miri;
const components = ['rust-src', ...(miri ? ['miri'] : [])];
if (nightly) {
  say(`Installing ${NIGHTLY} with ${components.join(' and ')} if missing`);
  const installed = await run('rustup', ['toolchain', 'install', NIGHTLY, '--profile', 'minimal', ...components.flatMap((c) => ['--component', c])], ROOT, process.env, join(OUT, 'rustup.log'));
  if (installed.code !== 0) {
    console.error(tail(installed.output));
    process.exit(1);
  }
}
const target = /^host: (\S+)$/m.exec(execFileSync('rustc', ['-vV'], { env: nightly ? { ...process.env, RUSTUP_TOOLCHAIN: NIGHTLY } : process.env, encoding: 'utf8' }))?.[1];
if (!target) throw new Error("Couldn't read this machine's target from rustc -vV.");
// A pass is recorded only for a full run (no --only or --skip) of a plan with "record" on a checkout with nothing
// uncommitted, under git's common directory, which every worktree shares.
const git = (...argv: string[]) => execFileSync('git', argv, { cwd: ROOT, encoding: 'utf8' }).trim();
let head = '';
let unrecorded = '';
try {
  head = git('rev-parse', 'HEAD');
  if (!PLAN.record) unrecorded = `the ${PLAN.name} plan records no passes`;
  else if (only || skip.size) unrecorded = '--only and --skip runs are partial';
  else if (git('status', '--porcelain')) unrecorded = 'the checkout has uncommitted changes';
} catch {
  unrecorded = "git couldn't name the commit";
}
const commit = head.slice(0, 12) || 'unknown';
// Always rebuilt from this checkout: an existing web/dist can be from an older commit, and the server embeds it, so
// the tests would check a web view the deploy won't ship.
if (nightly && !skip.has('build')) {
  say('Building the web view, which the server embeds');
  const web = join(ROOT, 'web');
  const deps = existsSync(join(web, 'node_modules')) ? null : await run('npm', ['ci'], web, process.env, join(OUT, 'web-ci.log'));
  const built = deps && deps.code !== 0 ? deps : await run('npm', ['run', 'build'], web, { ...process.env, ...PLAN.web }, join(OUT, 'web.log'));
  if (built.code !== 0) {
    console.error(tail(built.output));
    process.exit(1);
  }
}

const failures: string[] = [];
const sections: string[] = python ? [python] : [];

if (audit) {
  say(`Dependency advisories: cargo audit in ${PLAN.units.join(' and ')}, npm audit in ${NPM_AUDIT.join('/ and ')}/ (${join(OUT, 'audit-*.log')})`);
  // Both print one JSON report on stdout, after progress lines on stderr.
  const report = (r: Ran) => {
    try {
      return JSON.parse(r.output.slice(r.output.search(/^\{/m), r.output.lastIndexOf('}') + 1));
    } catch {
      return null;
    }
  };
  const rows: string[] = [];
  for (const crate of PLAN.units) {
    const lock = join(crate, 'Cargo.lock').replace(/^\.\//, '');
    const cargo = await run('cargo', ['audit', '--json'], join(ROOT, crate), process.env, join(OUT, `audit-cargo-${crate.replace(/\W/g, '') || 'root'}.log`), 300);
    const c = report(cargo);
    if (!c?.vulnerabilities) {
      rows.push(`| ${lock} | cargo audit exited ${cargo.code} with no report | ${cargo.seconds} s |`);
      failures.push(`cargo audit exited ${cargo.code} with no report; it needs the network, and cargo install cargo-audit --locked (${cargo.log})`);
      console.error(tail(cargo.output));
    } else {
      const ids: string[] = c.vulnerabilities.list.map((v: any) => v.advisory.id);
      const warned = Object.entries<any[]>(c.warnings ?? {}).filter(([, list]) => list.length).map(([kind, list]) => `${kind}: ${list.map((w) => w.advisory?.id ?? `${w.package.name} ${w.package.version}`).join(', ')}`);
      rows.push(`| ${lock}, RustSec | ${c.lockfile['dependency-count']} crates: ${ids.length} ${ids.length === 1 ? 'vulnerability' : 'vulnerabilities'}${ids.length ? ` (${ids.join(', ')})` : ''}${warned.length ? `; warnings, which don't fail the run: ${warned.join('; ')}` : ''} | ${cargo.seconds} s |`);
      if (ids.length || cargo.code !== 0) failures.push(`cargo audit in ${crate}: ${ids.join(', ') || `exited ${cargo.code}`} (${cargo.log})`);
    }
  }
  for (const dir of NPM_AUDIT.filter((d) => existsSync(join(ROOT, d, 'package-lock.json')))) {
    const r = await run('npm', ['audit', '--omit=dev', '--audit-level=high', '--json'], join(ROOT, dir), process.env, join(OUT, `audit-${dir}.log`), 300);
    const npm = report(r);
    if (!npm?.metadata) {
      rows.push(`| ${dir}/package-lock.json | npm audit exited ${r.code} with no report | ${r.seconds} s |`);
      failures.push(`npm audit in ${dir}/ exited ${r.code} with no report (${r.log})`);
      console.error(tail(r.output));
      continue;
    }
    // Each advisory once, though npm lists it under every package that depends on the affected one.
    const advisories = new Map<string, string>();
    for (const v of Object.values<any>(npm.vulnerabilities ?? {})) for (const via of v.via) if (typeof via === 'object') advisories.set(via.url.split('/').pop(), via.severity);
    const serious = [...advisories].filter(([, severity]) => severity === 'high' || severity === 'critical').map(([id]) => id);
    const failing = serious.filter((id) => !NPM_IGNORE[id]);
    const ignored = serious.filter((id) => NPM_IGNORE[id]);
    rows.push(`| ${dir}/package-lock.json, runtime packages | ${npm.metadata.dependencies.prod} packages: ${failing.length} high or critical ${failing.length === 1 ? 'advisory' : 'advisories'}${failing.length ? ` (${failing.join(', ')})` : ''}${ignored.length ? `, ${ignored.length} ignored in NPM_IGNORE (${ignored.join(', ')})` : ''}, ${advisories.size - serious.length} of lower severity | ${r.seconds} s |`);
    if (failing.length) failures.push(`npm audit in ${dir}/: ${failing.join(', ')} (${r.log})`);
  }
  sections.push(`## Dependency advisories\n\n| Lockfile | Result | Time |\n|---|---|---|\n${rows.join('\n')}`);
}

let normal: (ReturnType<typeof benchRows> & { seconds: number }) | null = null;
if (baseline && !skip.has('bench') && PLAN.bench) {
  const bin = join(ROOT, 'target', 'release', PLAN.bin);
  if (!existsSync(bin)) throw new Error(`--baseline needs the release build at ${bin}`);
  say(`Load test against the normal build, ${bin} (${join(OUT, 'bench-normal.log')})`);
  const r = await run(process.execPath, ['--no-warnings', PLAN.bench, ...BENCH.map(String)], ROOT, { ...process.env, ...PLAN.env, SERVER_CMD: bin, SAVE: '0', LABEL: 'normal' }, join(OUT, 'bench-normal.log'));
  if (r.code !== 0) failures.push(`the normal build's load test exited ${r.code} (${r.log})`);
  normal = { ...benchRows(r.output), seconds: r.seconds };
}

for (const build of builds) {
  const name = build === 'address' ? (LEAKS ? 'AddressSanitizer with LeakSanitizer' : 'AddressSanitizer (no LeakSanitizer on macOS)') : 'ThreadSanitizer';
  const dir = join(OUT, build);
  const bin = join(dir, target, 'fast', PLAN.bin);
  // The client the black-box tests run for hook and watch: this workspace's prattle, under the same sanitizer.
  const client = join(dir, target, 'fast', 'prattle');
  rmSync(join(dir, 'logs'), { recursive: true, force: true });
  mkdirSync(join(dir, 'logs'), { recursive: true });
  const env = cargoEnv(build, target);
  const rows: string[] = [];
  let bench: ReturnType<typeof benchRows> | null = null;
  const fail = (what: string, r: Ran) => {
    failures.push(`${name}: ${what} (${r.log})`);
    console.error(tail(r.output));
  };

  if (!skip.has('build')) {
    say(`${name}: building (${join(dir, 'build.log')})`);
    let r = await run('cargo', ['build', '--profile', 'fast', '--locked'], SERVER, env, join(dir, 'build.log'));
    if (r.code === 0) {
      const built = await run('cargo', ['build', '--profile', 'fast', '--locked', '-p', 'prattle'], ROOT, env, join(dir, 'build-client.log'));
      r = { ...built, seconds: r.seconds + built.seconds };
    }
    // The unit tests' binaries too, so the unit part's time is the tests'.
    for (const crate of skip.has('unit') ? [] : PLAN.units) {
      if (r.code !== 0) break;
      const tests = await run('cargo', ['test', '--profile', 'fast', '--locked', '--tests', ...features(crate), '--no-run'], join(ROOT, crate), env, join(dir, `build-tests-${crate.replace(/\W/g, '') || 'root'}.log`));
      r = { ...tests, seconds: r.seconds + tests.seconds };
    }
    rows.push(`| Build | ${r.code === 0 ? 'ok' : 'FAILED'} | ${r.seconds} s |`);
    if (r.code !== 0) {
      fail('the build failed', r);
      sections.push(`## ${name}\n\n| Part | Result | Time |\n|---|---|---|\n${rows.join('\n')}`);
      continue;
    }
  }
  if (!existsSync(bin)) throw new Error(`No sanitized server at ${bin}; run without --skip build, or keep a run's builds with --keep.`);
  if (!existsSync(client)) throw new Error(`No sanitized client at ${client}; run without --skip build, or keep a run's builds with --keep.`);

  if (!skip.has('unit')) {
    for (const crate of PLAN.units) {
      const log = join(dir, `unit-${crate.replace(/\W/g, '') || 'root'}.log`);
      say(`${name}: unit tests in ${crate} (${log})`);
      // --tests: the library's, binaries' and integration tests, without doc tests (there are none), whose
      // harness rustdoc would build without the sanitizer, which -Zsanitizer=thread refuses as an ABI mismatch.
      const r = await run(process.execPath, ['--no-warnings', 'test/unit.ts', '--locked', '--tests', ...features(crate)], ROOT, { ...env, PRATTLE_UNIT_DIR: join('..', crate), ...sanitizerEnv(build, 'unit') }, log);
      const sum = (i: number) => [...r.output.matchAll(/^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored/gm)].reduce((n, m) => n + Number(m[i]), 0);
      rows.push(`| Unit tests, ${crate} | ${sum(1)} passed, ${sum(2)} failed, ${sum(3)} ignored | ${r.seconds} s |`);
      if (r.code !== 0 || !sum(1)) fail(`unit tests in ${crate} exited ${r.code}`, r);
    }
  }

  if (!skip.has('suite')) {
    say(`${name}: black-box tests (${join(dir, 'suite.log')})`);
    const files = PLAN.tests.flatMap((t) => readdirSync(join(ROOT, t)).filter((f) => f.endsWith('.test.ts')).sort().map((f) => join(t, f)));
    // A sanitized server is slower and larger: 5 minutes a test rather than 1 or 2, and half the files at
    // once. --test-force-exit ends each file's process once its tests and hooks finish, even if a failed
    // cleanup left a server running, and the whole suite stops after 30 minutes in case a hook never returns.
    const skipped = build === 'thread' && process.platform === 'linux' ? SKIP_ON_LINUX_TSAN : [];
    const argv = ['--no-warnings', '--test', '--test-timeout=300000', '--test-force-exit', `--test-concurrency=${Math.max(2, Math.floor(cpus().length / 2))}`, '--test-reporter=spec',
      ...skipped.map((t) => `--test-skip-pattern=^${t.replace(/[.*+?^${}()|[\]\\/]/g, '\\$&')}`), ...files];
    const r = await run(process.execPath, argv, ROOT, { ...process.env, ...PLAN.env, SERVER_CMD: bin, CLIENT_CMD: client, ...sanitizerEnv(build, 'suite') }, join(dir, 'suite.log'), 30 * 60);
    const count = (what: string) => Number(new RegExp(`^ℹ ${what} (\\d+)$`, 'm').exec(r.output)?.[1] ?? 0);
    const failed = [...new Set([...r.output.matchAll(/^✖ (.+?)(?: \(\d[\d.]*m?s\))?$/gm)].map((m) => m[1]))].filter((t) => t !== 'failing tests:');
    rows.push(`| Black-box tests | ${count('pass')} of ${count('tests')} passed, ${count('fail')} failed, ${count('cancelled')} cancelled${skipped.length ? `; ${skipped.length} left out, since they need SIGTERM handled (SKIP_ON_LINUX_TSAN)` : ''}${r.late ? ', stopped at 30 minutes' : ''} | ${r.seconds} s |`);
    if (r.late || r.code !== 0 || count('fail') || count('cancelled') || !count('pass')) fail(`black-box tests ${r.late ? 'stopped at 30 minutes' : `exited ${r.code}`}: ${failed.slice(0, 5).join('; ')}`, r);
  }

  if (!skip.has('bench') && PLAN.bench) {
    say(`${name}: load test (${join(dir, 'bench.log')})`);
    const r = await run(process.execPath, ['--no-warnings', PLAN.bench, ...BENCH.map(String)], ROOT, { ...process.env, ...PLAN.env, SERVER_CMD: bin, SAVE: '0', LABEL: build, ...sanitizerEnv(build, 'bench') }, join(dir, 'bench.log'));
    bench = benchRows(r.output);
    const errors = bench.rows.reduce((n, row) => n + row.errors, 0);
    rows.push(`| Load test | ${r.code === 0 ? `${bench.rows.length} call types, ${errors} failed calls` : `exited ${r.code}`} | ${r.seconds} s |`);
    if (r.code !== 0 || !bench.rows.length) fail(`the load test exited ${r.code}`, r);
    else if (errors) failures.push(`${name}: ${errors} calls failed in the load test (${r.log})`);
  }

  const { reports, processes, leakChecks } = collect(build);
  const counts = (by: Record<string, number>) => Object.entries(by).map(([part, n]) => `${part} ${n}`).join(', ') || 'none';
  for (const rep of reports) failures.push(`${name}: ${rep.title} (seen ${rep.count} times, as in ${join(dir, 'logs', rep.file)})`);
  let text = `## ${name}\n\n| Part | Result | Time |\n|---|---|---|\n${rows.join('\n')}\n\n`;
  if (build === 'address') text += `Processes that ran under the sanitizer: ${counts(processes)}.${LEAKS ? ` Leak checks as they exited: ${counts(leakChecks)}.` : ''}\n\n`;
  text += reports.length ? `**${reports.length} distinct reports.**\n\n` : 'Sanitizer reports: none.\n\n';
  for (const rep of reports) text += `### ${rep.title}\n\nSeen ${rep.count} time${rep.count === 1 ? '' : 's'}, as in \`logs/${rep.file}\`:\n\n\`\`\`\n${rep.stack.join('\n')}\n\`\`\`\n\n`;
  if (bench?.rows.length) {
    const base = new Map(normal?.rows.map((row) => [row.name, row]));
    text += `Load test, ${BENCH[0].toLocaleString('en-US')} messages, ${BENCH[1]} s per call type, ${BENCH[2]} clients${bench.rss ? `; server peak memory ${bench.rss}` : ''}${normal?.rss ? ` (normal build ${normal.rss})` : ''}:\n\n`;
    text += `| Call | Calls a second | p50 ms | p95 ms | p99 ms | Failed calls |${base.size ? ' Normal build: calls a second, p95 ms |' : ''}\n|---|---|---|---|---|---|${base.size ? '---|' : ''}\n`;
    for (const row of bench.rows) {
      const b = base.get(row.name);
      text += `| ${row.name} | ${row.rps} | ${row.p50_ms} | ${row.p95_ms} | ${row.p99_ms} | ${row.errors} |${base.size ? ` ${b ? `${b.rps}, ${b.p95_ms}` : '-'} |` : ''}\n`;
    }
  }
  sections.push(text.trimEnd());
}

if (miri) {
  say(`Miri: ${MIRI_TESTS.length} unit tests (${join(OUT, 'miri-*.log')})`);
  // Isolation off: some tests read the clock.
  const env = { ...process.env, RUSTUP_TOOLCHAIN: NIGHTLY, CARGO_TARGET_DIR: join(OUT, 'miri'), MIRIFLAGS: '-Zmiri-disable-isolation' };
  const shards: Ran[] = [];
  let seconds = 0;
  for (const [k, m] of PLAN.miri.entries()) {
    const cwd = join(ROOT, m.crate);
    const built = await run('cargo', ['miri', 'test', '--locked', ...features(m.crate), '--no-run'], cwd, env, join(OUT, `miri-build-${k + 1}.log`));
    const ran = built.code === 0 ? await Promise.all(Array.from({ length: MIRI_SHARDS }, (_, i) => m.tests.filter((_, j) => j % MIRI_SHARDS === i)).filter((names) => names.length)
      .map((names, i) => run('cargo', ['miri', 'test', '--locked', ...features(m.crate), '--', '--exact', ...names], cwd, env, join(OUT, `miri-${k + 1}-${i + 1}.log`)))) : [built];
    shards.push(...ran);
    seconds += built.seconds + Math.max(0, ...ran.map((r) => (r === built ? 0 : r.seconds)));
  }
  const sum = (i: number) => shards.reduce((n, r) => n + Number(/^test result: \w+\. (\d+) passed; (\d+) failed/m.exec(r.output)?.[i] ?? 0), 0);
  sections.push(`## Miri\n\n${MIRI_TESTS.length} unit tests: ${sum(1)} passed, ${sum(2)} failed, in ${seconds} s.`);
  for (const r of shards.filter((r) => r.code !== 0)) {
    failures.push(`Miri exited ${r.code} (${r.log})`);
    console.error(tail(r.output));
  }
  if (sum(1) + sum(2) !== MIRI_TESTS.length) failures.push(`Miri ran ${sum(1) + sum(2)} of ${MIRI_TESTS.length} tests; a name in MIRI_TESTS matches no test`);
}

const summary = [
  `# Sanitizer run: ${failures.length ? 'FAILED' : 'passed'}`,
  `Commit ${commit}, ${target}, ${NIGHTLY}, ${new Date().toISOString()}.`,
  ...sections,
  ...(failures.length ? [`## Failures\n\n${failures.map((f) => `- ${f}`).join('\n')}`] : []),
].join('\n\n');
writeFileSync(join(OUT, 'summary.md'), `${summary}\n`);
removeBuilds();
console.log(`\n${summary}\n\nSummary: ${join(OUT, 'summary.md')}`);
if (!failures.length) {
  if (!unrecorded && (git('rev-parse', 'HEAD') !== head || git('status', '--porcelain'))) unrecorded = 'the checkout changed during the run';
  if (unrecorded) console.log(`Not recorded as a pass: ${unrecorded}.`);
  else {
    const passes = join(git('rev-parse', '--path-format=absolute', '--git-common-dir'), PLAN.name === 'server' ? 'prattle-sanitize-server' : 'prattle-sanitize');
    mkdirSync(passes, { recursive: true });
    writeFileSync(join(passes, head), `passed ${new Date().toISOString()} on ${target} with ${NIGHTLY}\n`);
    console.log(`Recorded the pass: ${join(passes, head)}`);
  }
}
process.exitCode = failures.length ? 1 : 0;
