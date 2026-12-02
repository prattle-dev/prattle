// The previous release on the new schema. A deploy migrates the
// database before it rolls out, so the copies still running the previous release, and a rollback to
// it, run on the new schema. This builds the latest release tag (v*) and runs that release's own
// black-box tests against its binary, every test database copied from a template that the new
// build's `prattle-server migrate` made (test/pg.ts, PRATTLE_TEST_MIGRATE_BIN).
//
//   node scripts/ci/previous-release.ts --find
//       Prints the latest release tag (in GitHub Actions, also tag=<it> to $GITHUB_OUTPUT), or a
//       notice that there's none yet.
//   node scripts/ci/previous-release.ts --new <binary> [--tag <tag>] [--profile release]
//       Checks out the tag (the latest by default) as a worktree under target/previous-release,
//       builds its web view and server with that cargo profile, runs its tests, then removes the
//       worktree. Skips with a notice when there's no tag. Needs the tags fetched, npm, cargo and the
//       test tools' PRATTLE_TEST_PG_BIN and PRATTLE_TEST_S3_BIN (scripts/test-tools.sh).
import { execFileSync, spawnSync } from 'node:child_process';
import { appendFileSync, existsSync, readdirSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const ROOT = fileURLToPath(new URL('../..', import.meta.url));
const { values: args } = parseArgs({ options: { find: { type: 'boolean' }, new: { type: 'string' }, tag: { type: 'string' }, profile: { type: 'string', default: 'release' } } });

const git = (...a: string[]) => execFileSync('git', a, { cwd: ROOT, encoding: 'utf8' }).trim();
const summary = (text: string) => process.env.GITHUB_STEP_SUMMARY && appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${text}\n`);

function step(what: string, cmd: string, a: string[], cwd: string, env: NodeJS.ProcessEnv = process.env): number {
  console.log(`\n== ${what}: ${cmd} ${a.join(' ')}`);
  const r = spawnSync(cmd, a, { cwd, env, stdio: 'inherit' });
  if (r.error) throw r.error;
  return r.status ?? 1;
}

function must(what: string, cmd: string, a: string[], cwd: string): void {
  if (step(what, cmd, a, cwd) !== 0) throw new Error(`${what} failed.`);
}

// Release tags as the release script makes them; versionsort.suffix sorts v1.2.0-rc.1 before v1.2.0.
const latest = git('-c', 'versionsort.suffix=-', 'tag', '--list', 'v*', '--sort=-v:refname')
  .split('\n')
  .find((t) => /^v\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$/.test(t));
const tag = args.tag ?? latest;

if (!tag) {
  const note = 'No release tag (v*) yet, so there is no previous release to run on the new schema; skipped.';
  console.log(process.env.GITHUB_ACTIONS ? `::notice title=Previous release on the new schema::${note}` : note);
  summary(`### Previous release on the new schema\n\n${note}`);
  process.exit(0);
}
if (args.find) {
  console.log(tag);
  if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `tag=${tag}\n`);
  process.exit(0);
}
if (!args.new) throw new Error('--new <binary>: the new build, whose `prattle-server migrate` makes the schema.');
const newBin = resolve(args.new);
if (!existsSync(newBin)) throw new Error(`${newBin} doesn't exist.`);

const dir = join(ROOT, 'target', 'previous-release', tag);
function removeWorktree(): void {
  try {
    git('worktree', 'remove', '--force', dir);
  } catch {}
  rmSync(dir, { recursive: true, force: true });
  git('worktree', 'prune');
}
removeWorktree();
git('worktree', 'add', '--detach', dir, `refs/tags/${tag}`);
let status = 1;
try {
  must(`${tag}: test dependencies`, 'npm', ['ci', '--no-audit', '--no-fund'], dir);
  must(`${tag}: web view dependencies`, 'npm', ['ci', '--no-audit', '--no-fund'], join(dir, 'web'));
  must(`${tag}: web view`, 'npm', ['run', 'build'], join(dir, 'web'));
  must(`${tag}: server`, 'cargo', ['build', '--locked', '--profile', args.profile], dir);
  const out = join(dir, 'target', args.profile === 'dev' ? 'debug' : args.profile);
  const files = readdirSync(join(dir, 'test'))
    .filter((f) => f.endsWith('.test.ts'))
    .sort()
    .map((f) => join('test', f));
  status = step(`${tag}'s black-box tests on the schema ${newBin} made`, process.execPath, ['--no-warnings', '--test', '--test-timeout=120000', '--test-force-exit', '--test-reporter=spec', ...files], dir, {
    ...process.env,
    SERVER_CMD: join(out, 'prattle-server'),
    // Its hook and watch too.
    CLIENT_CMD: join(out, 'prattle'),
    PRATTLE_TEST_MIGRATE_BIN: newBin,
  });
} finally {
  removeWorktree();
}
const result = status === 0 ? 'passed' : `failed (exit ${status})`;
console.log(`\n${tag}'s black-box tests on a database the new build migrated: ${result}.`);
summary(`### Previous release on the new schema\n\n${tag}'s black-box tests, against ${tag}'s binary on a database this build's \`prattle-server migrate\` made: ${result}.`);
process.exit(status);
