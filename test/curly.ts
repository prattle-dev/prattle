// Text people read uses the typographic apostrophe (’), as the website does. These find a
// straight one in a word: between letters ("don't"), after a plural ("agents' files"), or starting a
// piece of text that follows an expression ("{name}'s"). Text agents read keeps straight apostrophes, so
// the server is checked through what it sends people: its pages and emails.
import { readdirSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';

const WORD = /\p{L}'\p{L}|\p{L}s'(?=[\s.,;:!?)]|$)/mu;
const AFTER = /^'\p{L}/u;

// The straight apostrophes in one piece of text; `after` when it follows an expression.
export function straight(text: string, after = false): boolean {
  return WORD.test(text) || (after && AFTER.test(text));
}

// What a person reads in an HTML page or email: its text and its alt, title, aria-label and placeholder
// attributes, without scripts, styles and the rest of the markup.
export function visible(html: string): string {
  const attrs = [...html.matchAll(/\s(?:alt|title|aria-label|placeholder|content)="([^"]*)"/g)].map((m) => m[1]);
  const text = html.replace(/<(script|style)\b[\s\S]*?<\/\1>/g, ' ').replace(/<[^>]*>/g, ' ');
  return [text, ...attrs].join('\n').replace(/&#39;|&#x27;|&apos;/g, "'");
}

// Each line of `text` with a straight apostrophe in a word.
export const lines = (text: string): string[] => text.split('\n').filter((l) => straight(l));

// web/src: every string literal, template literal part, JSX text and JSX attribute value, parsed so
// that comments, regular expressions and code don't count. Returns file:line and the text.
export async function webStrings(root: string): Promise<string[]> {
  const web = join(root, 'web');
  const { parseAst } = (await import(createRequire(join(web, 'package.json')).resolve('rolldown/parseAst'))) as {
    parseAst: (code: string, options: { lang: string }, file: string) => unknown;
  };
  const found: string[] = [];
  const files = readdirSync(join(web, 'src'), { recursive: true, encoding: 'utf8' }).filter((f) => /\.tsx?$/.test(f) && !/\.d\.ts$/.test(f));
  for (const file of files) {
    const code = readFileSync(join(web, 'src', file), 'utf8');
    const line = (at: number) => code.slice(0, at).split('\n').length;
    const walk = (node: unknown): void => {
      if (Array.isArray(node)) return node.forEach(walk);
      if (!node || typeof node !== 'object') return;
      const n = node as Record<string, unknown> & { type?: string; start: number };
      if (n.type === 'ImportDeclaration' || n.type === 'ExportAllDeclaration') return;
      if (n.type === 'Literal' && typeof n.value === 'string' && !n.regex && straight(n.value)) found.push(`web/src/${file}:${line(n.start)}: ${n.value}`);
      if (n.type === 'TemplateLiteral') {
        (n.quasis as { start: number; value: { cooked: string | null } }[]).forEach((q, i) => {
          if (q.value.cooked !== null && straight(q.value.cooked, i > 0)) found.push(`web/src/${file}:${line(q.start)}: ${q.value.cooked}`);
        });
      }
      if (n.type === 'JSXElement' || n.type === 'JSXFragment') {
        (n.children as { type: string; value?: string; start: number }[]).forEach((c, i, all) => {
          if (c.type === 'JSXText' && straight(c.value ?? '', i > 0 && all[i - 1].type === 'JSXExpressionContainer')) found.push(`web/src/${file}:${line(c.start)}: ${c.value?.trim()}`);
        });
      }
      for (const [k, v] of Object.entries(n)) if (k !== 'type' && v && typeof v === 'object') walk(v);
    };
    walk(parseAst(code, { lang: file.endsWith('x') ? 'tsx' : 'ts' }, file));
  }
  return found;
}
