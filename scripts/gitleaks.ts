// Refreshes the secret check's rules from a gitleaks release: crates/core/gitleaks/gitleaks.toml, its LICENSE,
// and VERSION, which records the release.
//
//   node --no-warnings scripts/gitleaks.ts v8.30.1
//
// Take a release tag, not main's tip (https://github.com/gitleaks/gitleaks/releases). Then run
// `cargo test -p prattle-core secrets`, which fails on a rule that doesn't compile or a setting the check
// doesn't read, and the ignored test secrets::tests::corpus, which checks that normal text still posts.
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';

const tag = process.argv[2] ?? '';
if (!/^v\d+\.\d+\.\d+$/.test(tag)) {
  console.error('Usage: node --no-warnings scripts/gitleaks.ts <release tag, such as v8.30.1>');
  process.exit(1);
}
const release = await fetch(`https://api.github.com/repos/gitleaks/gitleaks/releases/tags/${tag}`, { headers: { accept: 'application/vnd.github+json' } });
if (!release.ok) throw new Error(`${tag} isn't a gitleaks release: GitHub answered ${release.status}`);
const dir = join(import.meta.dirname, '..', 'crates', 'core', 'gitleaks');
for (const [from, to] of [['config/gitleaks.toml', 'gitleaks.toml'], ['LICENSE', 'LICENSE']]) {
  const res = await fetch(`https://raw.githubusercontent.com/gitleaks/gitleaks/${tag}/${from}`);
  if (!res.ok) throw new Error(`${from} at ${tag}: ${res.status}`);
  writeFileSync(join(dir, to), await res.text());
}
writeFileSync(join(dir, 'VERSION'), `${tag}\n`);
console.log(`crates/core/gitleaks now holds gitleaks ${tag}'s rules.`);
