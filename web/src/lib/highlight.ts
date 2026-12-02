// Syntax colors for the file viewer, as plain tokens the viewer renders as text nodes. A small scanner per
// family of languages (comments, strings, numbers, keywords), plus line rules for diffs, Markdown, JSON
// and logs. It never produces HTML.

type Kind = 'kw' | 'str' | 'num' | 'com' | 'key' | 'fn' | 'lit' | 'tag' | 'add' | 'del' | 'hunk' | 'head' | 'err' | 'warn' | 'dim';
type Token = [kind: Kind | null, text: string];

interface Lang {
  line?: string[];
  block?: [string, string];
  strings: string[];
  /** Triple-quoted or backtick strings may span lines. */
  multi?: string[];
  keywords: string;
}

const C_LIKE = 'if else for while do switch case break continue return function const let var new delete typeof instanceof in of class extends super this import export from as default try catch finally throw async await yield static public private protected interface type enum implements package struct impl trait fn mut pub use mod crate self match where loop move ref go func defer chan select map range val fun object when is null nil true false undefined void int float double char long short bool boolean string any unknown never readonly abstract override sealed namespace using goto sizeof';
const LANGS: Record<string, Lang> = {
  c: { line: ['//'], block: ['/*', '*/'], strings: ['"', "'"], multi: ['`'], keywords: C_LIKE },
  python: { line: ['#'], strings: ['"', "'"], multi: ['"""', "'''"], keywords: 'def class if elif else for while return import from as with try except finally raise pass break continue lambda yield async await global nonlocal assert del in is not and or True False None self' },
  ruby: { line: ['#'], strings: ['"', "'"], keywords: 'def class module if elsif else unless end do while until for return require include extend begin rescue ensure raise yield self nil true false and or not then case when attr_accessor' },
  shell: { line: ['#'], strings: ['"', "'"], keywords: 'if then else elif fi for while do done case esac in function return export local readonly set unset echo exit source alias cd' },
  sql: { line: ['--'], block: ['/*', '*/'], strings: ["'", '"'], keywords: 'select from where and or not insert into values update set delete create table index view drop alter add column primary key foreign references join left right inner outer on group by order having limit offset as distinct union all null is in exists between like case when then else end begin commit rollback returning with default unique constraint' },
  config: { line: ['#', ';'], strings: ['"', "'"], keywords: 'true false null yes no on off' },
  lua: { line: ['--'], strings: ['"', "'"], keywords: 'local function end if then else elseif for while do return nil true false and or not repeat until in' },
  css: { block: ['/*', '*/'], strings: ['"', "'"], keywords: 'important media import from to and not only' },
};
const FAMILY: Record<string, string> = {
  rust: 'c', typescript: 'c', tsx: 'c', javascript: 'c', jsx: 'c', go: 'c', java: 'c', kotlin: 'c', swift: 'c', c: 'c', cpp: 'c', csharp: 'c', php: 'c', hcl: 'c', scss: 'css', css: 'css',
  python: 'python', ruby: 'ruby', bash: 'shell', powershell: 'shell', dockerfile: 'shell', makefile: 'shell', sql: 'sql', yaml: 'config', toml: 'config', ini: 'config', lua: 'lua',
};

/** Splits tokens at newlines into one list per line. */
function lines(tokens: Token[]): Token[][] {
  const out: Token[][] = [[]];
  for (const [kind, text] of tokens) {
    const parts = text.split('\n');
    parts.forEach((p, i) => {
      if (i > 0) out.push([]);
      if (p) out.at(-1)!.push([kind, p]);
    });
  }
  return out;
}

const NUM = /^(?:0x[\da-f]+|\d[\d_]*(?:\.\d+)?(?:e[+-]?\d+)?)/i;
const WORD = /^[A-Za-z_$][\w$]*/;

function scan(text: string, name: string, lang: Lang): Token[] {
  const out: Token[] = [];
  const keywords = new Set(lang.keywords.split(' '));
  const caseless = name === 'sql';
  let plain = '';
  const flush = () => {
    if (plain) out.push([null, plain]);
    plain = '';
  };
  let i = 0;
  while (i < text.length) {
    const line = lang.line?.find((l) => text.startsWith(l, i));
    if (line) {
      const end = text.indexOf('\n', i);
      flush();
      out.push(['com', text.slice(i, end < 0 ? text.length : end)]);
      i = end < 0 ? text.length : end;
      continue;
    }
    if (lang.block && text.startsWith(lang.block[0], i)) {
      const end = text.indexOf(lang.block[1], i + lang.block[0].length);
      const stop = end < 0 ? text.length : end + lang.block[1].length;
      flush();
      out.push(['com', text.slice(i, stop)]);
      i = stop;
      continue;
    }
    const multi = lang.multi?.find((q) => text.startsWith(q, i));
    const quote = multi ?? lang.strings.find((q) => q === text[i]);
    if (quote) {
      let j = i + quote.length;
      while (j < text.length && !text.startsWith(quote, j) && (multi || text[j] !== '\n')) j += text[j] === '\\' ? 2 : 1;
      const stop = Math.min(text.length, j + (text.startsWith(quote, j) ? quote.length : 0));
      flush();
      out.push(['str', text.slice(i, stop)]);
      i = stop;
      continue;
    }
    const ch = text[i]!;
    const prev = text[i - 1] ?? ' ';
    if (/\d/.test(ch) && !/[\w$]/.test(prev)) {
      const n = NUM.exec(text.slice(i, i + 40))?.[0] ?? ch;
      flush();
      out.push(['num', n]);
      i += n.length;
      continue;
    }
    if (/[A-Za-z_$]/.test(ch) && !/[\w$]/.test(prev)) {
      const w = WORD.exec(text.slice(i, i + 80))![0];
      flush();
      const next = text.slice(i + w.length).match(/^\s*(.)/)?.[1];
      if (keywords.has(caseless ? w.toLowerCase() : w)) out.push([/^(true|false|null|nil|None|True|False|undefined)$/i.test(w) ? 'lit' : 'kw', w]);
      else if (next === '(') out.push(['fn', w]);
      else if ((name === 'config' || name === 'shell') && (next === '=' || next === ':') && /^\s*$/.test(text.slice(text.lastIndexOf('\n', i) + 1, i))) out.push(['key', w]);
      else out.push([null, w]);
      i += w.length;
      continue;
    }
    plain += ch;
    i++;
  }
  flush();
  return out;
}

const JSON_TOKEN = /("(?:[^"\\\n]|\\.)*")(\s*:)?|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|\b(true|false|null)\b/g;
function json(line: string): Token[] {
  const out: Token[] = [];
  let at = 0;
  for (const m of line.matchAll(JSON_TOKEN)) {
    if (m.index > at) out.push([null, line.slice(at, m.index)]);
    if (m[1]) {
      out.push([m[2] ? 'key' : 'str', m[1]]);
      if (m[2]) out.push([null, m[2]]);
    } else out.push([m[3] ? 'num' : 'lit', m[0]]);
    at = m.index + m[0].length;
  }
  if (at < line.length) out.push([null, line.slice(at)]);
  return out;
}

const MD_INLINE = /(`[^`]+`)|(\*\*[^*]+\*\*)|(\[[^\]]+\]\([^)]+\))/g;
function markdown(line: string, fenced: boolean): Token[] {
  if (fenced || line.startsWith('```')) return [['str', line]];
  if (/^#{1,6}\s/.test(line)) return [['head', line]];
  if (/^\s*>/.test(line)) return [['dim', line]];
  const out: Token[] = [];
  const marker = /^(\s*(?:[-*+]|\d+\.)\s)/.exec(line)?.[1];
  let rest = line;
  if (marker) {
    out.push(['kw', marker]);
    rest = line.slice(marker.length);
  }
  let at = 0;
  for (const m of rest.matchAll(MD_INLINE)) {
    if (m.index > at) out.push([null, rest.slice(at, m.index)]);
    out.push([m[1] ? 'str' : m[2] ? 'head' : 'fn', m[0]]);
    at = m.index + m[0].length;
  }
  if (at < rest.length) out.push([null, rest.slice(at)]);
  return out;
}

const LEVEL = /\b(FATAL|ERROR|ERR|PANIC|FAIL(?:ED)?|WARN(?:ING)?|INFO|DEBUG|TRACE)\b/;
const STAMP = /^(\[?\d{4}-\d{2}-\d{2}[T ][\d:.,]+Z?\]?|\d{2}:\d{2}:\d{2}(?:\.\d+)?)/;
function log(line: string): Token[] {
  const level = LEVEL.exec(line)?.[1] ?? '';
  const tone: Kind | null = /FATAL|ERR|PANIC|FAIL/.test(level) ? 'err' : /WARN/.test(level) ? 'warn' : null;
  const stamp = STAMP.exec(line)?.[0];
  const body = stamp ? line.slice(stamp.length) : line;
  return [...(stamp ? [['dim', stamp] as Token] : []), [tone, body]];
}

const HTML_TOKEN = /(<!--[\s\S]*?-->)|(<\/?[\w:-]+)|([\w:-]+)(?==)|("[^"]*"|'[^']*')|(\/?>)/g;
function markup(text: string): Token[] {
  const out: Token[] = [];
  let at = 0;
  for (const m of text.matchAll(HTML_TOKEN)) {
    if (m.index > at) out.push([null, text.slice(at, m.index)]);
    out.push([m[1] ? 'com' : m[2] || m[5] ? 'tag' : m[3] ? 'key' : 'str', m[0]]);
    at = m.index + m[0].length;
  }
  if (at < text.length) out.push([null, text.slice(at)]);
  return out;
}

/** Whether the file reads as a log, by its name or its first lines' levels. */
export const isLog = (text: string, fileName: string) => /\.(log|out)$/i.test(fileName) || LEVEL.test(text.slice(0, 4000));

/** The file's lines, each a list of colored tokens. `language` is the server's name for it, or null for plain text. */
export function highlight(text: string, language: string | null, fileName: string): Token[][] {
  const raw = text.replace(/\r\n?/g, '\n');
  if (language === 'diff') {
    return raw.split('\n').map((l) => [[l.startsWith('+++') || l.startsWith('---') || l.startsWith('diff ') || l.startsWith('index ') ? 'head' : l.startsWith('+') ? 'add' : l.startsWith('-') ? 'del' : l.startsWith('@@') ? 'hunk' : null, l]]);
  }
  if (language === 'json') return raw.split('\n').map(json);
  if (language === 'markdown') {
    let fenced = false;
    return raw.split('\n').map((l) => {
      const fence = l.startsWith('```');
      const t = markdown(l, fenced);
      if (fence) fenced = !fenced;
      return t;
    });
  }
  if (language === 'xml' || language === 'html') return lines(markup(raw));
  const family = language ? FAMILY[language] : undefined;
  if (family) return lines(scan(raw, family, LANGS[family]!));
  if (isLog(raw, fileName)) return raw.split('\n').map(log);
  return raw.split('\n').map((l) => [[null, l]]);
}

/** Tailwind classes per token kind, with the colors in styles.css for light and dark. */
export const TOKEN_CLASS: Record<Kind, string> = {
  kw: 'text-syn-kw',
  str: 'text-syn-str',
  num: 'text-syn-num',
  com: 'text-syn-com italic',
  key: 'text-syn-key',
  fn: 'text-syn-fn',
  lit: 'text-syn-num',
  tag: 'text-syn-kw',
  add: 'text-ok',
  del: 'text-danger',
  hunk: 'text-syn-fn',
  head: 'font-semibold',
  err: 'text-danger',
  warn: 'text-warn',
  dim: 'text-faint',
};
