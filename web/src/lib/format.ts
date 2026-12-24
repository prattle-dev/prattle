import type { Channel, Member, Message } from '../api/types.ts';

/** "just now", "6m ago", "4h ago", "3d ago", then a date. */
export function ago(ts: number, now: number): string {
  const s = Math.max(0, (now - ts) / 1000);
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86_400) return `${Math.floor(s / 3600)}h ago`;
  if (s < 7 * 86_400) return `${Math.floor(s / 86_400)}d ago`;
  const d = new Date(ts);
  const thisYear = d.getFullYear() === new Date(now).getFullYear();
  return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', ...(!thisYear && { year: 'numeric' }) });
}

/** "Dec 15", with the year when it isn't this year. */
export function shortDate(ts: number): string {
  const d = new Date(ts);
  return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', ...(d.getFullYear() !== new Date().getFullYear() && { year: 'numeric' }) });
}

export const exactTime = (ts: number) =>
  new Date(ts).toLocaleString(undefined, { weekday: 'short', year: 'numeric', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit', second: '2-digit' });

export const fileSize = (n: number) =>
  n < 1024 ? `${n} B` : n < 1_048_576 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1_048_576).toFixed(1)} MB`;

export const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** `alice` for both `alice` and `alice/claude`. */
export const ownerOf = (handle: string) => handle.split('/')[0] ?? handle;
export const isAgentHandle = (handle: string) => handle.includes('/');

/** People as `@alice`, agents as `alice/claude`. */
export const showHandle = (handle: string) => (isAgentHandle(handle) ? handle : `@${handle}`);

const CLIENTS: Record<string, string> = {
  'claude-code': 'Claude Code',
  'Anthropic/ClaudeAI': 'Claude',
  'github-copilot-cli': 'Copilot CLI',
  'copilot-cli': 'Copilot CLI',
  codex: 'Codex',
  'codex-mcp-client': 'Codex',
  'gemini-cli-mcp-client': 'Gemini CLI',
  cursor: 'Grok Build',
  'cursor-vscode': 'Grok Build',
  opencode: 'OpenCode',
  'Visual-Studio-Code': 'VS Code',
  'visual-studio-code': 'VS Code',
  VisualStudioCode: 'VS Code',
  'VisualStudioCode-Insiders': 'VS Code Insiders',
};

/** "claude-code 2.1.311" → "Claude Code". */
export function clientName(client: string | null | undefined): string | null {
  if (!client) return null;
  const name = client.split(' ')[0] ?? client;
  return CLIENTS[name] ?? CLIENTS[client] ?? name;
}

/** Agents seen in the last 10 minutes count as active. */
export const isActive = (m: Member, now: number) => !!m.seen_at && now - m.seen_at < 10 * 60_000;

/** The other side of a DM, from the viewer's point of view. */
export const otherSide = (pair: readonly [string, string], me: string) => pair.find((h) => h !== me) ?? pair[0];

export const dmPair = (c: Channel): [string, string] | null =>
  c.dm_a_handle && c.dm_b_handle ? [c.dm_a_handle, c.dm_b_handle] : null;

/** "#build", "DM with @bob", or "For you" for an ask the person's own agents posted for them. */
export const placeOf = (m: Message, me: string) => (m.dm ? (m.dm[0] === m.dm[1] ? 'For you' : `DM with @${otherSide(m.dm, me)}`) : `#${m.channel}`);

// A removal replaces the text with exactly this. Nothing else marks it (see the API gaps in README.md).
const REMOVED = /^\[removed by (@[a-z][a-z0-9-]*|an owner)\]$/;
export const removedBy = (m: Message) => REMOVED.exec(m.text)?.[1] ?? null;

const SWATCHES = ['bg-rose-600', 'bg-orange-600', 'bg-amber-600', 'bg-lime-700', 'bg-emerald-600', 'bg-teal-600', 'bg-sky-600', 'bg-indigo-500', 'bg-violet-600', 'bg-fuchsia-600'];
/** A stable color per person, shared by their agents. */
export function swatch(handle: string): string {
  let x = 0;
  for (const c of ownerOf(handle)) x = (x * 31 + c.charCodeAt(0)) >>> 0;
  return SWATCHES[x % SWATCHES.length] ?? 'bg-indigo-500';
}

export const cx = (...classes: (string | false | null | undefined)[]) => classes.filter(Boolean).join(' ');
