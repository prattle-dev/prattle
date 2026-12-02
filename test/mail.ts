// A stand-in for the server's SMTP server, on its own free port: TLS from the start ('tls', smtps://),
// STARTTLS ('starttls', smtp://), or neither ('plain'), to check the server sends nothing without it. It
// keeps the emails it takes in `sent`, and env() gives the settings that point a server at it.
//
// The SMTP certificate in test/fixtures is for 127.0.0.1, signed by smtp-ca.pem, which the server trusts
// through SSL_CERT_FILE. They're test-only and valid until 2126. To make new ones with openssl: a P-256
// CA with basicConstraints=critical,CA:TRUE, and a P-256 leaf it signs with
// subjectAltName=IP:127.0.0.1,DNS:localhost and extendedKeyUsage=serverAuth.
import { readFileSync } from 'node:fs';
import { createServer as createNetServer, type AddressInfo, type Server as NetServer, type Socket } from 'node:net';
import { createSecureContext, createServer as createTlsServer, TLSSocket } from 'node:tls';
import { fileURLToPath } from 'node:url';

export interface Mail {
  to: string;
  subject: string;
  text: string;
  // The HTML version, when the email has one beside its text.
  html?: string;
  // Headers beyond the usual ones, such as List-Unsubscribe; absent when none.
  headers?: Record<string, string>;
}

/** The one button in an email's HTML version (mail.rs's template): its label and where it goes, or null. */
export function button(m: Mail): { label: string; href: string } | null {
  const b = /<td style="background:#3e45d1;border-radius:999px"><a href="([^"]+)"[^>]*>([^<]+)<\/a>/.exec(m.html ?? '');
  return b ? { label: b[2], href: b[1].replaceAll('&amp;', '&') } : null;
}

// Why an email isn't mail.rs's template (Email), or null when it is. Its HTML part has the logo linked to
// `home` (by default where the logo links), an <h1> heading, and under the rule one line that starts with a
// link to `home`; its plain-text part starts with the same heading and has `home` on a line of its own.
export function untemplated(m: Mail, home?: string): string | null {
  if (!m.html) return 'no HTML part';
  const logo = /<a href="([^"]*)"[^>]*><img /.exec(m.html)?.[1];
  home ??= logo?.replace(/\/$/, '');
  if (!home || logo !== `${home}/`) return 'the logo does not link home';
  const heading = /<h1 [^>]*>([^<]*)<\/h1>/.exec(m.html)?.[1];
  if (!heading) return 'no heading';
  if (/border-top:[^>]*><p [^>]*><a href="([^"]*)"(?:(?!<p ).)*<\/p><\/div>/.exec(m.html)?.[1] !== `${home}/`) return 'the footer is not one line that starts with the link home';
  const text = m.text.split('\n');
  const plain = heading.replaceAll('&quot;', '"').replaceAll('&lt;', '<').replaceAll('&gt;', '>').replaceAll('&amp;', '&');
  if (text[0] !== plain) return 'the plain text does not start with the heading';
  if (!text.includes(home)) return 'the plain text has no line with the link home';
  return null;
}

// Each email in `sent` that isn't the template, with why.
export const offTemplate = (sent: Mail[], home?: string): string[] => sent.flatMap((m) => {
  const why = untemplated(m, home);
  return why ? [`${m.subject}: ${why}`] : [];
});

// An email as an SMTP server got it, with who sent it and the user that signed in with AUTH first.
export interface SmtpMail extends Mail {
  from: string;
  replyTo?: string;
  user: string;
}

const fixture = (name: string) => fileURLToPath(new URL(`fixtures/${name}`, import.meta.url));
export const SMTP_CA = fixture('smtp-ca.pem');
const TLS = { cert: readFileSync(fixture('smtp-cert.pem')), key: readFileSync(fixture('smtp-key.pem')) };

/** The last email in `sent` to `to`. */
export function last<T extends Mail>(sent: T[], to: string): T {
  const m = sent.filter((s) => s.to === to).at(-1);
  if (!m) throw new Error(`No email to ${to}`);
  return m;
}

// Quoted-printable's =XX escapes as bytes; the rest of the latin1 string is bytes already.
function qp(s: string): Buffer {
  const out: number[] = [];
  for (let i = 0; i < s.length; i++) {
    if (s[i] === '=' && /^[0-9A-Fa-f]{2}$/.test(s.slice(i + 1, i + 3))) {
      out.push(parseInt(s.slice(i + 1, i + 3), 16));
      i += 2;
    } else out.push(s.charCodeAt(i) & 0xff);
  }
  return Buffer.from(out);
}

/** A header with RFC 2047 encoded words (=?UTF-8?B?...?=) as text. Adjacent words join without the space between them. */
export function words(s: string): string {
  const word = /=\?[^?]+\?([BbQq])\?([^?]*)\?=/g;
  return s.replace(/(=\?[^?]+\?[BbQq]\?[^?]*\?=)\s+(?==\?)/g, '$1').replace(/(?:=\?[^?]+\?[BbQq]\?[^?]*\?=)+/g, (run) =>
    Buffer.concat([...run.matchAll(word)].map(([, enc, data]) => (enc.toUpperCase() === 'B' ? Buffer.from(data, 'base64') : qp(data.replace(/_/g, ' '))))).toString('utf8'),
  );
}

const USUAL = new Set(['from', 'to', 'reply-to', 'subject', 'date', 'message-id', 'mime-version', 'content-type', 'content-transfer-encoding']);

// A header block's fields, folded lines joined, by lowercase name.
function fieldsOf(lines: string[]): Map<string, [string, string]> {
  const fields: string[] = [];
  for (const l of lines) {
    if (/^[ \t]/.test(l) && fields.length) fields[fields.length - 1] += l;
    else fields.push(l);
  }
  const headers = new Map<string, [string, string]>();
  for (const f of fields) {
    const i = f.indexOf(':');
    headers.set(f.slice(0, i).toLowerCase(), [f.slice(0, i), words(f.slice(i + 1).trim())]);
  }
  return headers;
}

// A body in its transfer encoding, as UTF-8 text with LF lines.
function decode(body: string, encoding = '7bit'): string {
  const e = encoding.toLowerCase();
  const bytes = e === 'base64' ? Buffer.from(body, 'base64') : e === 'quoted-printable' ? qp(body.replace(/=\r\n/g, '')) : Buffer.from(body, 'latin1');
  return bytes.toString('utf8').replace(/\r\n/g, '\n');
}

// One email as it arrived after DATA: dot-stuffed, CRLF lines, headers then the body in its transfer encoding,
// or, for multipart/alternative, a text/plain and a text/html part, each in its own.
function parse(raw: string): Omit<SmtpMail, 'user'> {
  const lines = raw.split('\r\n').map((l) => (l.startsWith('.') ? l.slice(1) : l));
  const blank = lines.indexOf('');
  const headers = fieldsOf(lines.slice(0, blank));
  const get = (name: string) => headers.get(name)?.[1];
  const body = lines.slice(blank + 1).join('\r\n');
  let text = decode(body, get('content-transfer-encoding'));
  let html: string | undefined;
  const boundary = /^multipart\/[^;]+;.*boundary="?([^";]+)"?/i.exec(get('content-type') ?? '')?.[1];
  if (boundary) {
    for (const part of body.split(`--${boundary}`).slice(1, -1)) {
      const plines = part.replace(/^\r\n/, '').split('\r\n');
      const pblank = plines.indexOf('');
      const ph = fieldsOf(plines.slice(0, pblank));
      const content = decode(plines.slice(pblank + 1).join('\r\n').replace(/\r\n$/, ''), ph.get('content-transfer-encoding')?.[1]);
      const type = ph.get('content-type')?.[1] ?? '';
      if (type.startsWith('text/plain')) text = content;
      else if (type.startsWith('text/html')) html = content;
    }
  }
  const extra = [...headers.entries()].filter(([k]) => !USUAL.has(k)).map(([, v]) => v);
  return {
    to: get('to') ?? '',
    from: get('from') ?? '',
    ...(get('reply-to') && { replyTo: get('reply-to') }),
    subject: get('subject') ?? '',
    text,
    ...(html && { html }),
    ...(extra.length && { headers: Object.fromEntries(extra) }),
  };
}

export class SmtpStub {
  sent: SmtpMail[] = [];
  // The reply to the end of DATA instead of 250, to test a failure.
  status = 250;
  // Every command, AUTH's with its credentials left out, and whether TLS was on for it.
  commands: { line: string; tls: boolean }[] = [];
  url = '';
  mode: 'tls' | 'starttls' | 'plain';
  user: string;
  password: string;
  #server: NetServer | null = null;
  #sockets = new Set<Socket>();
  #context = createSecureContext(TLS);

  constructor(mode: 'tls' | 'starttls' | 'plain' = 'starttls', user = 'prattle', password = 'p@ss:w/rd%1') {
    [this.mode, this.user, this.password] = [mode, user, password];
  }

  env(): Record<string, string> {
    return { PRATTLE_EMAIL_SMTP_URL: this.url, SSL_CERT_FILE: SMTP_CA };
  }

  async start(): Promise<this> {
    const track = (socket: Socket) => {
      this.#sockets.add(socket);
      socket.on('close', () => this.#sockets.delete(socket));
      socket.on('error', () => {});
    };
    const server =
      this.mode === 'tls'
        ? createTlsServer(TLS, (s) => {
            track(s);
            this.#session(s, true, true);
          }).on('tlsClientError', () => {})
        : createNetServer((s) => {
            track(s);
            this.#session(s, false, true);
          });
    this.#server = server;
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
    const scheme = this.mode === 'tls' ? 'smtps' : 'smtp';
    this.url = `${scheme}://${encodeURIComponent(this.user)}:${encodeURIComponent(this.password)}@127.0.0.1:${(server.address() as AddressInfo).port}`;
    return this;
  }

  #session(socket: Socket, tls: boolean, greet: boolean): void {
    let buf = '';
    let inData = false;
    let user = '';
    const say = (line: string) => socket.write(`${line}\r\n`);
    if (greet) say('220 127.0.0.1 ESMTP stand-in');
    const onData = (chunk: Buffer) => {
      buf += chunk.toString('latin1');
      for (;;) {
        if (inData) {
          // The CRLF before the final dot ends the last line; the transport adds it when the email lacks it.
          const end = buf.indexOf('\r\n.\r\n');
          if (end < 0) return;
          const raw = buf.slice(0, end);
          buf = buf.slice(end + 5);
          inData = false;
          if (this.status !== 250) say(`${this.status} 5.7.1 Rejected for the test`);
          else {
            this.sent.push({ ...parse(raw), user });
            say('250 2.0.0 OK');
          }
          continue;
        }
        const nl = buf.indexOf('\r\n');
        if (nl < 0) return;
        const line = buf.slice(0, nl);
        buf = buf.slice(nl + 2);
        const verb = line.split(' ')[0].toUpperCase();
        this.commands.push({ line: verb === 'AUTH' ? line.split(' ').slice(0, 2).join(' ') : line, tls });
        if (verb === 'EHLO') {
          const lines = ['127.0.0.1', ...(tls ? ['AUTH PLAIN'] : []), ...(!tls && this.mode === 'starttls' ? ['STARTTLS'] : [])];
          lines.forEach((l, i) => say(`250${i === lines.length - 1 ? ' ' : '-'}${l}`));
        } else if (verb === 'HELO') say('250 127.0.0.1');
        else if (verb === 'STARTTLS' && !tls && this.mode === 'starttls') {
          say('220 2.0.0 Ready to start TLS');
          socket.removeListener('data', onData);
          const secure = new TLSSocket(socket, { isServer: true, secureContext: this.#context });
          secure.on('error', () => {});
          this.#sockets.add(secure);
          this.#session(secure, true, false);
          return;
        } else if (verb === 'AUTH') {
          const [, mech, initial] = line.split(' ');
          const [, u, p] = Buffer.from(initial ?? '', 'base64').toString('utf8').split('\0');
          if (!tls) say('538 5.7.11 Encryption required');
          else if (mech?.toUpperCase() !== 'PLAIN' || u !== this.user || p !== this.password) say('535 5.7.8 Bad credentials');
          else {
            user = u;
            say('235 2.7.0 OK');
          }
        } else if (verb === 'MAIL') say(user ? '250 2.1.0 OK' : '530 5.7.0 Authentication required');
        else if (verb === 'RCPT') say('250 2.1.5 OK');
        else if (verb === 'DATA') {
          inData = true;
          say('354 End data with <CR><LF>.<CR><LF>');
        } else if (verb === 'RSET' || verb === 'NOOP') say('250 2.0.0 OK');
        else if (verb === 'QUIT') {
          say('221 2.0.0 Bye');
          socket.end();
          return;
        } else say('502 5.5.1 Unknown command');
      }
    };
    socket.on('data', onData);
  }

  last(to: string): SmtpMail {
    return last(this.sent, to);
  }

  stop(): void {
    for (const s of this.#sockets) s.destroy();
    this.#server?.close();
  }
}
