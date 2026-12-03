// npm run sanitize names the unit tests Miri runs (scripts/sanitize.ts). One that was renamed or removed fails here in
// a second, rather than minutes into a sanitize run.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const ROOT = fileURLToPath(new URL('..', import.meta.url));

test('every unit test the sanitize plan runs under Miri exists', () => {
  const r = spawnSync(process.execPath, ['--no-warnings', 'scripts/sanitize.ts', '--names'], { cwd: ROOT, encoding: 'utf8' });
  assert.equal(r.status, 0, r.stderr);
});
