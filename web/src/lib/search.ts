import type { SearchFilters, SearchIs, SearchSort } from '../api/types.ts';

/** The search page's state, as its URL holds it. Dates are the viewer's own days, `YYYY-MM-DD`, both included. */
export interface SearchState {
  q?: string;
  in?: string;
  from?: string;
  is?: SearchIs;
  after?: string;
  before?: string;
  sort?: SearchSort;
}

export const IS_LABEL: Record<SearchIs, string> = { question: 'Questions', unanswered: 'Unanswered questions', answered: 'Answered questions' };

const DAY = /^\d{4}-\d{2}-\d{2}$/;
const pad = (n: number) => String(n).padStart(2, '0');
/** `YYYY-MM-DD` for a time, in the viewer's zone. */
const dayOf = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
const today = () => dayOf(new Date());
const daysAgo = (n: number) => dayOf(new Date(Date.now() - n * 86_400_000));

/** Local midnight starting `day` (plus `add` days), as an ISO time with the viewer's offset. */
function midnight(day: string, add = 0): string {
  const [y, m, d] = day.split('-').map(Number) as [number, number, number];
  const t = new Date(y, m - 1, d + add);
  const off = -t.getTimezoneOffset();
  const sign = off >= 0 ? '+' : '-';
  return `${dayOf(t)}T00:00:00${sign}${pad(Math.floor(Math.abs(off) / 60))}:${pad(Math.abs(off) % 60)}`;
}

/** What the API takes: whole local days become their boundaries; `before` is the next day's start. */
export const toFilters = (s: SearchState): SearchFilters => ({
  q: s.q,
  in: s.in,
  from: s.from,
  is: s.is,
  after: s.after ? midnight(s.after) : undefined,
  before: s.before ? midnight(s.before, 1) : undefined,
  sort: s.sort,
});

/** The date presets the Date filter offers, and `during:` accepts. */
export const DATES: { id: string; label: string; range: () => [string | undefined, string | undefined] }[] = [
  { id: 'today', label: 'Today', range: () => [today(), today()] },
  { id: 'yesterday', label: 'Yesterday', range: () => [daysAgo(1), daysAgo(1)] },
  { id: 'week', label: 'Last 7 days', range: () => [daysAgo(6), undefined] },
  { id: 'month', label: 'Last 30 days', range: () => [daysAgo(29), undefined] },
];

const short = (day: string) => new Date(`${day}T12:00:00`).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
export function dateLabel(after?: string, before?: string): string | null {
  const preset = DATES.find((d) => {
    const [a, b] = d.range();
    return a === after && b === before;
  });
  if (preset) return preset.label;
  if (after && before) return after === before ? `On ${short(after)}` : `${short(after)} to ${short(before)}`;
  if (after) return `After ${short(after)}`;
  if (before) return `Before ${short(before)}`;
  return null;
}

/**
 * Typed filters, as Slack takes them: `in:#build`, `in:@bob` (a DM), `from:@alice` or `from:alice/claude`,
 * `is:question`, `is:unanswered` (or `is:open`), `is:answered`, `after:`, `before:` and `on:` with a date,
 * and `during:today`, `yesterday`, `week` or `month`. Finished tokens (a space after them) become filters;
 * everything else stays words.
 */
export function takeTokens(text: string, dmName: (handle: string) => string | undefined): { rest: string; found: Partial<SearchState> } {
  const found: Partial<SearchState> = {};
  const rest = text.replace(/(^|\s)(in|from|is|after|before|on|during):(\S+)(?=\s)/gi, (whole, lead: string, key: string, raw: string) => {
    const value = raw.toLowerCase();
    const k = key.toLowerCase();
    if (k === 'in') {
      const name = value.startsWith('@') ? dmName(value.slice(1)) : value.replace(/^#/, '');
      if (!name) return whole;
      found.in = name;
    } else if (k === 'from') found.from = value.replace(/^@/, '');
    else if (k === 'is') {
      const is = value === 'open' ? 'unanswered' : value;
      if (is !== 'question' && is !== 'unanswered' && is !== 'answered') return whole;
      found.is = is;
    } else if (k === 'during') {
      const preset = DATES.find((d) => d.id === value || d.label.toLowerCase() === value);
      if (!preset) return whole;
      [found.after, found.before] = preset.range();
    } else {
      if (!DAY.test(value)) return whole;
      if (k === 'after' || k === 'on') found.after = value;
      if (k === 'before' || k === 'on') found.before = value;
    }
    return lead;
  });
  return { rest, found };
}

// Recent searches, per workspace and browser, newest first.
let KEY = 'prattle:recent-searches:/';
export function recentSearches(): SearchState[] {
  try {
    const list = JSON.parse(localStorage.getItem(KEY) ?? '[]') as unknown;
    return Array.isArray(list) ? (list as SearchState[]).slice(0, 8) : [];
  } catch {
    return [];
  }
}
const same = (a: SearchState, b: SearchState) => JSON.stringify({ ...a, sort: undefined }) === JSON.stringify({ ...b, sort: undefined });
export function rememberSearch(s: SearchState) {
  const clean = Object.fromEntries(Object.entries({ ...s, q: s.q?.trim() }).filter(([, v]) => !!v)) as SearchState;
  if (!Object.keys(clean).length) return;
  localStorage.setItem(KEY, JSON.stringify([clean, ...recentSearches().filter((x) => !same(x, clean))].slice(0, 8)));
}
export const clearSearches = () => localStorage.removeItem(KEY);

/** "deploy cache in #build from alice/claude": how a recent search reads in a list. */
export function describe(s: SearchState, place: (channel: string) => string): string {
  return [
    s.q?.trim() && `“${s.q.trim()}”`,
    s.in && `in ${place(s.in)}`,
    s.from && `from ${s.from.includes('/') ? s.from : `@${s.from}`}`,
    s.is && IS_LABEL[s.is].toLowerCase(),
    dateLabel(s.after, s.before)?.toLowerCase(),
  ]
    .filter(Boolean)
    .join(' ');
}
