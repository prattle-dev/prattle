// The email sender's SMTP server (test/mail.ts), which never gets an email or the password without TLS,
// and the settings the server refuses at start.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { PrattleServer } from './harness.ts';
import { SmtpStub } from './mail.ts';

const FROM = 'Prattle <signin@acme.example>';
const start = (srv: PrattleServer, email: string) =>
  fetch(`${srv.base}/api/email/start`, { method: 'POST', headers: { 'content-type': 'application/json', origin: srv.base }, body: JSON.stringify({ email }) }).then((r) => r.status);

// A server whose owner Ana has the address ana@acme.example, at an allowed domain, so a code can go to her.
async function withAna(name: string, env: Record<string, string>): Promise<PrattleServer> {
  const srv = new PrattleServer({ name }, env);
  await srv.addHuman('ana', true);
  await srv.sql.exec("UPDATE members SET email = 'ana@acme.example' WHERE handle = 'ana'");
  await srv.sql.exec("INSERT INTO domains (domain, created_at) VALUES ('acme.example', $1)", Date.now());
  return srv.start();
}

test('the server refuses SMTP without a sender, and a bad SMTP URL, without printing its password', async () => {
  const cases: [Record<string, string>, RegExp][] = [
    [{ PRATTLE_EMAIL_SMTP_URL: 'smtps://u:p@smtp.example.com' }, /PRATTLE_EMAIL_SMTP_URL is set, so also set PRATTLE_EMAIL_FROM/],
    [{ PRATTLE_EMAIL_SMTP_URL: 'http://u:hunter2secret@smtp.example.com', PRATTLE_EMAIL_FROM: FROM }, /PRATTLE_EMAIL_SMTP_URL must look like smtps:\/\/user:password@smtp\.example\.com:465 for TLS, or smtp:\/\/user:password@smtp\.example\.com:587 for STARTTLS\./],
  ];
  for (const [env, message] of cases) {
    const srv = new PrattleServer({ name: 'acme' }, env);
    try {
      const err: Error = await srv.start().then(() => assert.fail('started'), (e: Error) => e);
      assert.match(err.message, message);
      assert.doesNotMatch(srv.output, /hunter2secret/);
    } finally {
      await srv.destroy();
    }
  }
});

test('SMTP: smtp:// sends nothing, not even the password, to a server that offers no STARTTLS', async () => {
  const smtp = await new SmtpStub('plain').start();
  const srv = await withAna('acme', { ...smtp.env(), PRATTLE_EMAIL_FROM: FROM });
  try {
    assert.equal(await start(srv, 'ana@acme.example'), 502);
    assert.deepEqual([smtp.sent.length, smtp.commands.filter((c) => !['EHLO', 'QUIT'].includes(c.line.split(' ')[0]))], [0, []]);
    assert.ok(smtp.commands.some((c) => c.line.startsWith('EHLO')), 'it connected');
  } finally {
    await srv.destroy();
    smtp.stop();
  }
});
