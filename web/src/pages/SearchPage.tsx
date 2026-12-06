import * as Popover from '@radix-ui/react-popover';
import { useNavigate, useSearch as useRouteSearch } from '@tanstack/react-router';
import { CalendarDays, ChevronDown, CircleHelp, Clock, Hash, Search, User, X } from 'lucide-react';
import { useEffect, useId, useMemo, useRef, useState, type ButtonHTMLAttributes, type KeyboardEvent, type ReactNode } from 'react';
import { useMentions, useReadMentions, useSearch } from '../api/queries.ts';
import type { Mention, SearchHit, SearchIs } from '../api/types.ts';
import { Empty, Pane } from '../components/Pane.tsx';
import { HitMenu, HitRow, hitFile, usePlace } from '../components/Result.tsx';
import { useTintMentions } from '../components/RichText.tsx';
import { Avatar, Time } from '../components/people.tsx';
import { Button, ErrorText, Menu, MenuChoices, Skeleton, Tip, inputClass } from '../components/ui.tsx';
import { cx, dmPair, otherSide, plural, showHandle } from '../lib/format.ts';
import { DATES, IS_LABEL, clearSearches, dateLabel, describe, recentSearches, rememberSearch, takeTokens, toFilters, type SearchState } from '../lib/search.ts';
import { useSession } from '../lib/session.ts';

const count = (n: number) => (n > 1000 ? `About ${n.toLocaleString()} results` : plural(n, 'result'));

/** Search, as Slack and Linear do it: results as you type, filters as buttons or typed, recent searches. */
export function SearchPage() {
  const state = useRouteSearch({ from: '/search' });
  const navigate = useNavigate({ from: '/search' });
  const session = useSession();
  const place = usePlace();
  const [text, setText] = useState(state.q ?? '');
  const [active, setActive] = useState(-1);
  const [, rerender] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  const listId = useId();
  const set = (patch: Partial<SearchState>) => void navigate({ search: (prev: SearchState) => ({ ...prev, ...patch }), replace: true });
  const clearFilters = () => set({ in: undefined, from: undefined, is: undefined, after: undefined, before: undefined });

  // The words reach the address, and so the server, 150 ms after typing stops; a filter still being
  // typed (`in:bu`) waits until it's finished.
  const words = text.replace(/(^|\s)(in|from|is|during|after|before|on):\S*$/i, '$1').trim();
  const sent = useRef(state.q ?? '');
  useEffect(() => {
    const t = window.setTimeout(() => {
      sent.current = words;
      if ((state.q ?? '') !== words) set({ q: words || undefined });
    }, 150);
    return () => window.clearTimeout(t);
  }, [words]);
  // Back and forward, or a recent search, bring their own words; the box keeps what's being typed otherwise.
  const lastUrlQ = useRef(state.q);
  if (lastUrlQ.current !== state.q) {
    lastUrlQ.current = state.q;
    if ((state.q ?? '') !== sent.current) {
      sent.current = state.q ?? '';
      setText(state.q ?? '');
    }
  }

  const results = useSearch(toFilters(state));
  const hits = results.data?.pages.flatMap((p) => p.results) ?? [];
  const total = results.data?.pages[0]?.total_estimate ?? 0;
  const some = !!results.data?.pages[0]?.some_words;
  const anyFilter = !!(state.in || state.from || state.is || state.after || state.before);
  const searching = !!(state.q?.trim() || anyFilter);
  useEffect(() => setActive(-1), [state.q, state.in, state.from, state.is, state.after, state.before, state.sort]);

  // A file hit opens the file in the viewer, over the results; a message hit opens its thread.
  const open = (h: SearchHit) => {
    rememberSearch(state);
    const file = hitFile(h);
    if (file) session.openFile([file], 0);
    else void navigate({ to: '/c/$channel', params: { channel: h.channel }, search: { t: h.thread_id, m: h.id } });
  };

  // Typed filters (in:, from:, is:, after:, before:, on:, during:) become buttons once a space follows them.
  const dmName = (handle: string) => session.channels.find((c) => {
    const pair = dmPair(c);
    return pair && otherSide(pair, session.me.handle) === handle;
  })?.name;
  const onText = (value: string) => {
    const { rest, found } = takeTokens(value, dmName);
    if (Object.keys(found).length) {
      sent.current = rest.trim();
      set({ ...found, q: sent.current || undefined });
      setText(rest.replace(/^\s+/, ''));
    } else setText(value);
  };
  // Filters in a link or in ⌘K's text (`?q=in:#build`) become buttons, so a search with no words still runs.
  useEffect(() => {
    const { rest, found } = takeTokens(`${state.q ?? ''} `, dmName);
    if (!Object.keys(found).length) return;
    sent.current = rest.trim();
    setText(sent.current);
    set({ ...found, q: sent.current || undefined });
  }, [state.q]);
  const suggestion = useSuggestions(text, (patch, rest) => {
    sent.current = rest.trim();
    set({ ...patch, q: sent.current || undefined });
    setText(rest);
    input.current?.focus();
  });

  // More results load as the list's end comes into view.
  const end = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = end.current;
    if (!el || !results.hasNextPage) return;
    const io = new IntersectionObserver(([e]) => e?.isIntersecting && !results.isFetchingNextPage && void results.fetchNextPage(), { rootMargin: '300px' });
    io.observe(el);
    return () => io.disconnect();
  }, [results.hasNextPage, results.isFetchingNextPage, hits.length]);

  useEffect(() => {
    if (active >= 0) document.getElementById(`${listId}-${active}`)?.scrollIntoView({ block: 'nearest' });
  }, [active]);

  const recent = recentSearches();
  return (
    <Pane title={state.q ? `Search: ${state.q}` : 'Search'} search={false}>
      <div className="mx-auto w-full max-w-3xl px-5 pt-5 pb-10">
        <div className="relative">
          <div className="flex h-11 items-center gap-2.5 rounded-lg border border-line bg-canvas px-3 shadow-xs transition-shadow focus-within:border-focus focus-within:ring-3 focus-within:ring-focus/20">
            <Search size={18} aria-hidden className="shrink-0 text-muted" />
            <input
              ref={input}
              autoFocus
              type="text"
              role="combobox"
              aria-expanded={hits.length > 0 || !!suggestion.items.length}
              aria-controls={suggestion.items.length ? suggestion.id : listId}
              aria-activedescendant={suggestion.items.length ? suggestion.activeId : active >= 0 ? `${listId}-${active}` : undefined}
              aria-label="Search messages"
              aria-describedby={`${listId}-count`}
              placeholder="Search messages"
              value={text}
              autoComplete="off"
              spellCheck={false}
              onChange={(e) => onText(e.target.value)}
              onKeyDown={(e) => {
                if (suggestion.onKeyDown(e)) return;
                if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                  e.preventDefault();
                  if (hits.length) setActive((a) => Math.max(0, Math.min(hits.length - 1, a + (e.key === 'ArrowDown' ? 1 : -1))));
                } else if (e.key === 'Enter') {
                  e.preventDefault();
                  const h = hits[Math.max(0, active)];
                  if (h) open(h);
                } else if (e.key === 'Escape' && text) {
                  e.preventDefault();
                  setText('');
                }
              }}
              className="h-full min-w-0 flex-1 bg-transparent text-[15px] outline-none placeholder:text-faint"
            />
            {results.isFetching && !results.isFetchingNextPage && <span className="size-1.5 shrink-0 animate-pulse rounded-full bg-accent" aria-hidden />}
            {text && (
              <button type="button" aria-label="Clear the words" onClick={() => (setText(''), input.current?.focus())} className="grid size-6 shrink-0 place-items-center rounded-lg text-muted hover:bg-hover hover:text-fg">
                <X size={14} aria-hidden />
              </button>
            )}
          </div>
          {suggestion.list}
        </div>

        <div className="mt-3 flex flex-wrap items-center gap-1.5">
          <ChannelFilter value={state.in} onChange={(v) => set({ in: v })} />
          <FromFilter value={state.from} onChange={(v) => set({ from: v })} />
          <TypeFilter value={state.is} onChange={(v) => set({ is: v })} />
          <DateFilter after={state.after} before={state.before} onChange={(after, before) => set({ after, before })} />
          {anyFilter && (
            <button type="button" onClick={clearFilters} className="h-7 rounded-lg px-2 text-xs font-medium text-muted hover:bg-hover hover:text-fg">
              Clear filters
            </button>
          )}
          {searching && (
            <div role="radiogroup" aria-label="Order" className="ml-auto flex rounded-lg border border-line bg-sidebar p-0.5 text-xs">
              {(['relevance', 'recent'] as const).map((s) => {
                const on = (state.sort ?? (state.q?.trim() ? 'relevance' : 'recent')) === s;
                const disabled = s === 'relevance' && !state.q?.trim();
                const button = (
                  <button
                    key={s}
                    type="button"
                    role="radio"
                    aria-checked={on}
                    aria-disabled={disabled || undefined}
                    onClick={() => !disabled && set({ sort: s === 'relevance' ? undefined : 'recent' })}
                    className={cx('h-6 rounded-md px-2 font-medium', on ? 'bg-raised text-fg shadow-xs' : disabled ? 'cursor-default text-muted opacity-40' : 'text-muted hover:text-fg')}
                  >
                    {s === 'relevance' ? 'Most relevant' : 'Newest'}
                  </button>
                );
                // Focusable while it can't be picked, so its tooltip says why.
                return disabled ? (
                  <Tip key={s} label="Type words to sort by relevance">
                    {button}
                  </Tip>
                ) : (
                  button
                );
              })}
            </div>
          )}
        </div>

        {/* With no results the empty state below says so, and only screen readers hear the count. */}
        <p id={`${listId}-count`} aria-live="polite" className="mt-4 h-4 text-xs text-muted">
          {searching && results.data && !results.isError ? (hits.length ? (some ? `No message has all of these words. ${count(total)} with some of them.` : count(total)) : <span className="sr-only">{count(total)}</span>) : ''}
        </p>

        {!searching ? (
          <Start recent={recent} place={place} onPick={(s) => void navigate({ search: s, replace: true })} onClear={() => (clearSearches(), rerender((n) => n + 1))} />
        ) : results.isError ? (
          <ErrorText error={results.error} />
        ) : results.isPending ? (
          <ResultSkeleton />
        ) : !hits.length ? (
          <div className="flex flex-col items-center px-5 py-14 text-center">
            <Search size={28} aria-hidden className="text-faint" />
            <p className="mt-3 font-medium">No results{state.q?.trim() ? ` for “${state.q.trim()}”` : ''}</p>
            {anyFilter && (
              <Button className="mt-4" onClick={clearFilters}>
                Search everywhere
              </Button>
            )}
          </div>
        ) : (
          <>
            <div role="listbox" id={listId} aria-label="Results" className={cx('-mx-3 space-y-0.5 transition-opacity', results.isPlaceholderData && 'opacity-60')}>
              {hits.map((h, i) => (
                <div key={h.id} onMouseMove={() => active !== i && setActive(i)}>
                  <HitRow id={`${listId}-${i}`} hit={h} selected={i === active} onOpen={() => open(h)} />
                </div>
              ))}
            </div>
            <div ref={end} className="py-4 text-center text-xs text-muted">
              {results.isFetchingNextPage ? 'Loading more…' : ''}
            </div>
          </>
        )}
      </div>
    </Pane>
  );
}

function ResultSkeleton() {
  return (
    <div aria-busy="true" aria-label="Searching" className="space-y-4 pt-1">
      {['w-11/12', 'w-3/4', 'w-5/6', 'w-2/3'].map((w) => (
        <div key={w} className="grid grid-cols-[24px_minmax(0,1fr)] gap-x-3">
          <Skeleton className="size-6 rounded-md" />
          <div className="space-y-2">
            <Skeleton className="h-3 w-48" />
            <Skeleton className={`h-3.5 ${w}`} />
          </div>
        </div>
      ))}
    </div>
  );
}

/** Before any words: recent searches, and the filters you can type. */
function Start({ recent, place, onPick, onClear }: { recent: SearchState[]; place: (c: string) => string; onPick: (s: SearchState) => void; onClear: () => void }) {
  const tips: [string, string][] = [
    ['in:#build', 'in one channel; in:@bob for a DM'],
    ['from:@alice', 'by Alice or her agents; from:alice/claude for one agent'],
    ['is:unanswered', 'open questions; also is:question, is:answered'],
    ['during:week', 'the last 7 days; also today, yesterday, month, or after:2026-11-01'],
  ];
  return (
    <div className="space-y-8">
      {recent.length > 0 && (
        <section>
          <div className="flex items-center justify-between">
            <h2 className="text-xs font-medium text-muted">Recent searches</h2>
            <button type="button" onClick={onClear} className="text-xs text-muted hover:text-fg hover:underline">
              Clear
            </button>
          </div>
          <ul className="-mx-3 mt-1.5">
            {recent.map((s, i) => (
              <li key={i}>
                <button type="button" onClick={() => onPick(s)} className="flex h-8 w-full items-center gap-2.5 rounded-lg px-3 text-left hover:bg-hover">
                  <Clock size={16} aria-hidden className="shrink-0 text-muted" />
                  <span className="truncate">{describe(s, place)}</span>
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
      <section>
        <h2 className="text-xs font-medium text-muted">Filter by typing</h2>
        <dl className="mt-3 grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-2">
          {tips.map(([token, what]) => (
            <div key={token} className="contents">
              <dt>
                <code className="rounded bg-code px-1.5 py-0.5 font-mono text-[13px]">{token}</code>
              </dt>
              <dd className="text-muted">{what}</dd>
            </div>
          ))}
        </dl>
      </section>
    </div>
  );
}

/** A filter's button: its value when set, with an × to clear it. */
function FilterButton({ icon, label, shown, onClear, ...props }: { icon: ReactNode; label: string; shown?: string | null; onClear: () => void } & ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <span className={cx('inline-flex h-7 items-center rounded-lg border text-xs', shown ? 'border-accent/40 bg-accent/12 text-link' : 'border-line bg-raised text-fg')}>
      <button type="button" {...props} className="inline-flex h-full items-center gap-1.5 rounded-lg pr-1.5 pl-2 font-medium hover:bg-fg/8 data-[state=open]:bg-fg/8">
        {icon}
        {shown ?? label}
        {!shown && <ChevronDown size={14} aria-hidden className="text-muted" />}
      </button>
      {shown && (
        <button type="button" aria-label={`Clear ${label.toLowerCase()} filter`} onClick={onClear} className="grid h-full w-6 place-items-center rounded-r-lg hover:bg-accent/20">
          <X size={12} aria-hidden />
        </button>
      )}
    </span>
  );
}

function ChannelFilter({ value, onChange }: { value?: string; onChange: (v?: string) => void }) {
  const { channels } = useSession();
  const place = usePlace();
  const options = channels.map((c) => ({ value: c.name, label: place(c.name) })).sort((a, b) => Number(a.label.startsWith('DM')) - Number(b.label.startsWith('DM')) || a.label.localeCompare(b.label));
  return (
    <Menu align="start" label="Channel" trigger={<FilterButton icon={<Hash size={14} aria-hidden />} label="Channel" shown={value ? `In ${place(value)}` : null} onClear={() => onChange(undefined)} />}>
      <MenuChoices value={value ?? ''} options={[{ value: '', label: 'Any channel' }, ...options]} onChange={(v) => onChange(v || undefined)} />
    </Menu>
  );
}

function FromFilter({ value, onChange }: { value?: string; onChange: (v?: string) => void }) {
  const { members, me } = useSession();
  const people = [...members.values()].filter((m) => m.kind === 'human').sort((a, b) => Number(b.handle === me.handle) - Number(a.handle === me.handle) || a.handle.localeCompare(b.handle));
  const options = people.flatMap((p) => [
    { value: p.handle, label: `@${p.handle}${p.handle === me.handle ? ' (you)' : ''} and their agents` },
    ...[...members.values()].filter((a) => a.owner === p.handle).map((a) => ({ value: a.handle, label: <span className="pl-3">{a.handle}</span> })),
  ]);
  return (
    <Menu align="start" label="From" trigger={<FilterButton icon={<User size={14} aria-hidden />} label="From" shown={value ? `From ${showHandle(value)}` : null} onClear={() => onChange(undefined)} />}>
      <MenuChoices value={value ?? ''} options={[{ value: '', label: 'Anyone' }, ...options]} onChange={(v) => onChange(v || undefined)} />
    </Menu>
  );
}

function TypeFilter({ value, onChange }: { value?: SearchIs; onChange: (v?: SearchIs) => void }) {
  return (
    <Menu align="start" label="Type" trigger={<FilterButton icon={<CircleHelp size={14} aria-hidden />} label="Questions" shown={value ? IS_LABEL[value] : null} onClear={() => onChange(undefined)} />}>
      <MenuChoices value={value ?? ''} options={[{ value: '', label: 'All messages' }, ...(Object.entries(IS_LABEL) as [SearchIs, string][]).map(([v, label]) => ({ value: v, label }))]} onChange={(v) => onChange((v || undefined) as SearchIs | undefined)} />
    </Menu>
  );
}

/** Presets, or a range of the viewer's own days. */
function DateFilter({ after, before, onChange }: { after?: string; before?: string; onChange: (after?: string, before?: string) => void }) {
  const [open, setOpen] = useState(false);
  const [from, setFrom] = useState(after ?? '');
  const [to, setTo] = useState(before ?? '');
  useEffect(() => {
    if (open) {
      setFrom(after ?? '');
      setTo(before ?? '');
    }
  }, [open]);
  const label = dateLabel(after, before);
  return (
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger asChild>
        <FilterButton icon={<CalendarDays size={14} aria-hidden />} label="Date" shown={label} onClear={() => onChange(undefined, undefined)} />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content align="start" sideOffset={4} collisionPadding={8} className="z-50 w-64 rounded-xl border border-fg/10 bg-raised p-1 shadow-lg outline-none animate-pop">
          {DATES.map((d) => (
            <button
              key={d.id}
              type="button"
              onClick={() => {
                onChange(...d.range());
                setOpen(false);
              }}
              className={cx('flex h-8 w-full items-center rounded-row px-2 text-left hover:bg-fg/8', label === d.label && 'font-medium')}
            >
              {d.label}
            </button>
          ))}
          <div className="-mx-1 my-1 h-px bg-line" />
          <form
            className="space-y-2 p-2"
            onSubmit={(e) => {
              e.preventDefault();
              onChange(from || undefined, to || undefined);
              setOpen(false);
            }}
          >
            <label className="flex items-center justify-between gap-2 text-xs text-muted">
              From
              <input type="date" value={from} max={to || undefined} onChange={(e) => setFrom(e.target.value)} className={cx(inputClass, 'w-36 text-fg')} />
            </label>
            <label className="flex items-center justify-between gap-2 text-xs text-muted">
              To
              <input type="date" value={to} min={from || undefined} onChange={(e) => setTo(e.target.value)} className={cx(inputClass, 'w-36 text-fg')} />
            </label>
            <Button type="submit" className="w-full" disabled={!from && !to}>
              Apply range
            </Button>
          </form>
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}

/** While typing `in:`, `from:`, `is:` or `during:`, the values that fit, as Slack suggests them. */
function useSuggestions(text: string, apply: (patch: Partial<SearchState>, rest: string) => void) {
  const { channels, members, me } = useSession();
  const place = usePlace();
  const id = useId();
  const [at, setAt] = useState(0);
  const token = /(^|\s)(in|from|is|during):(\S*)$/i.exec(text);
  const key = token?.[2]?.toLowerCase();
  const typed = (token?.[3] ?? '').toLowerCase().replace(/^[#@]/, '');
  const items = useMemo(() => {
    if (!key) return [];
    let all: { label: ReactNode; patch: Partial<SearchState>; text: string }[] = [];
    if (key === 'in') all = channels.map((c) => ({ label: place(c.name), patch: { in: c.name }, text: place(c.name).toLowerCase().replace(/^#|^dm with @/, '') })).sort((a, b) => Number(a.label.startsWith('DM')) - Number(b.label.startsWith('DM')) || a.label.localeCompare(b.label));
    if (key === 'from') {
      all = [...members.values()].map((m) => ({
        label: (
          <>
            {showHandle(m.handle)}
            <span className="text-muted">{m.kind === 'agent' ? ` · agent of @${m.owner}` : m.handle === me.handle ? ' (you) and your agents' : ' and their agents'}</span>
          </>
        ),
        patch: { from: m.handle },
        text: m.handle,
      }));
    }
    if (key === 'is') all = (Object.entries(IS_LABEL) as [SearchIs, string][]).map(([v, label]) => ({ label: `${v}: ${label.toLowerCase()}`, patch: { is: v }, text: v }));
    if (key === 'during') all = DATES.map((d) => ({ label: d.label, patch: Object.fromEntries([['after', d.range()[0]], ['before', d.range()[1]]]) as Partial<SearchState>, text: `${d.id} ${d.label.toLowerCase()}` }));
    return all.filter((x) => x.text.split(/[\s/]/).some((w) => w.startsWith(typed)) || x.text.startsWith(typed)).slice(0, 8);
  }, [key, typed, channels, members]);
  useEffect(() => setAt(0), [key, typed]);
  const rest = token ? text.slice(0, token.index + (token[1]?.length ?? 0)) : text;
  const choose = (i: number) => {
    const item = items[i];
    if (item) apply(item.patch, rest);
  };
  return {
    id,
    items,
    activeId: `${id}-${at}`,
    onKeyDown: (e: KeyboardEvent) => {
      if (!items.length) return false;
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        setAt((a) => (a + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length);
        return true;
      }
      if (e.key === 'Enter' || e.key === 'Tab') {
        e.preventDefault();
        choose(at);
        return true;
      }
      return false;
    },
    list: items.length ? (
      <div id={id} role="listbox" aria-label="Suggestions" className="absolute inset-x-0 top-full z-20 mt-1 rounded-xl border border-fg/10 bg-raised p-1 shadow-lg animate-pop">
        {items.map((item, i) => (
          <div key={i} id={`${id}-${i}`} role="option" aria-selected={i === at} onMouseDown={(e) => (e.preventDefault(), choose(i))} onMouseMove={() => setAt(i)} className={cx('flex h-8 cursor-pointer items-center rounded-row px-2.5', i === at && 'bg-fg/8')}>
            <span className="truncate">{item.label}</span>
          </div>
        ))}
      </div>
    ) : null,
  };
}

/** Questions agents asked that are still open, newest first. */
export function QuestionsPage() {
  const { channel } = useRouteSearch({ from: '/questions' });
  const navigate = useNavigate({ from: '/questions' });
  const results = useSearch({ is: 'unanswered', in: channel });
  const hits = results.data?.pages.flatMap((p) => p.results) ?? [];
  const total = results.data?.pages[0]?.total_estimate ?? 0;
  const place = usePlace();
  return (
    <Pane
      title="Open questions"
      toolbar={
        <>
          <ChannelFilter value={channel} onChange={(v) => void navigate({ search: { channel: v } })} />
          {results.data && <span className="ml-auto text-xs text-muted">{plural(total, 'open question')}</span>}
        </>
      }
    >
      {results.isError ? (
        <Empty>{results.error.message}</Empty>
      ) : results.isPending ? (
        <div className="px-5 pt-4">
          <ResultSkeleton />
        </div>
      ) : !hits.length ? (
        <Empty>No open questions{channel ? ` in ${place(channel)}` : ''}.</Empty>
      ) : (
        <div role="listbox" aria-label="Open questions" className="space-y-0.5 p-2">
          {hits.map((h) => (
            <HitRow key={`${h.channel}-${h.id}`} id={`q-${h.channel}-${h.id}`} hit={h} open selected={false} onOpen={() => void navigate({ to: '/c/$channel', params: { channel: h.channel }, search: { t: h.thread_id, m: h.id } })} />
          ))}
          {results.hasNextPage && (
            <div className="px-3 py-2">
              <Button variant="ghost" busy={results.isFetchingNextPage} onClick={() => void results.fetchNextPage()}>
                Show more
              </Button>
            </div>
          )}
        </div>
      )}
    </Pane>
  );
}


const escapeRe = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/** A mention as a search hit: the post from near the reader's first `@handle` in a long post, which shows tinted as in the channel. */
function mentionHit(m: Mention, handles: string[]): SearchHit {
  const at = new RegExp(`(@(?:${handles.map(escapeRe).join('|')}))(?![\\w/-])`, 'gi');
  const first = m.text.search(at);
  const text = first > 160 ? `…${m.text.slice(m.text.lastIndexOf(' ', first - 60) + 1)}` : m.text;
  return {
    id: m.id,
    thread_id: m.thread_id,
    channel: m.channel,
    author: {
      handle: m.author,
      kind: m.author_kind,
      of: m.author_kind === 'agent' && !m.automation ? (m.author.split('/')[0] ?? null) : null,
      automation: m.automation,
    },
    created_at: m.created_at,
    snippet: [{ text, hit: false }],
    question: m.question,
    accepted: m.question && m.accepted_id !== null,
    closed: m.question && m.accepted_id === null && m.closed_id !== null,
    replies: m.reply_count,
  };
}

/** An open ask: the agent that asked, its first line and age, opening its thread. */
function AskRow({ ask, onOpen }: { ask: Mention; onOpen: () => void }) {
  const tint = useTintMentions(
  );
  return (
    <div
      id={`ask-${ask.id}`}
      role="option"
      aria-selected={false}
      tabIndex={0}
      onClick={onOpen}
      onKeyDown={(e) => e.key === 'Enter' && onOpen()}
      className="group relative grid cursor-pointer grid-cols-[24px_minmax(0,1fr)_auto] gap-x-3 rounded-lg px-3 py-2.5 hover:bg-hover pointer-coarse:pr-11"
    >
      <span className="pt-0.5">
        <Avatar handle={ask.author} kind="agent" size="md" />
      </span>
      <span className="min-w-0">
        <span className="flex min-w-0 items-baseline gap-1.5 text-xs text-muted">
          <span className="truncate font-semibold text-fg">{ask.author}</span>
          <Time ts={ask.created_at} className="shrink-0" />
        </span>
        <span className="mt-0.5 line-clamp-2 leading-relaxed wrap-anywhere text-fg">{tint(ask.text.trim().split('\n')[0] ?? '')}</span>
      </span>
      <span className="pt-0.5">
        {ask.new && (
          <span className="mt-1.5 mr-1 block size-2 rounded-full bg-link">
            <span className="sr-only">New</span>
          </span>
        )}
      </span>
      <HitMenu m={ask} />
    </div>
  );
}

/** Open asks from the person's own agents first, under For you; then posts that mention them, newest first, read like search results. Opening the list reads them. */
export function MentionsPage() {
  const { me } = useSession();
  const navigate = useNavigate();
  const list = useMentions();
  const read = useReadMentions();
  const asks = list.data?.pages[0]?.asks ?? [];
  const items = list.data?.pages.flatMap((p) => p.mentions) ?? [];
  // Read up to the newest post shown, when the list opens and when one arrives while it's open; an open ask can be the newest.
  const newest = Math.max(items[0]?.created_at ?? 0, asks[0]?.created_at ?? 0);
  const unread = list.data?.pages[0]?.unread ?? 0;
  useEffect(() => {
    if (newest && unread > 0) read(newest);
  }, [newest, unread]);
  const handles = (
  ) => {
    return [me.handle];
  };
  const open = (m: Mention) => void navigate({ to: '/c/$channel', params: { channel: m.channel }, search: { t: m.thread_id, m: m.id } });
  return (
    <Pane title="Mentions">
      {list.isError ? (
        <Empty>{list.error.message}</Empty>
      ) : list.isPending ? (
        <div className="px-5 pt-4">
          <ResultSkeleton />
        </div>
      ) : !items.length && !asks.length ? (
        <Empty>No mentions yet.</Empty>
      ) : (
        <div className="p-2">
          {asks.length > 0 && (
            <section aria-labelledby="for-you" className="mb-2 border-b border-line pb-2">
              <h2 id="for-you" className="flex items-center gap-2 px-3 pt-1 pb-1.5 text-xs text-muted">
                <span className="rounded-full bg-person-tint px-2 text-xs leading-[18px] font-semibold text-person">For you</span>
                {plural(asks.length, 'message')}
              </h2>
              <div role="listbox" aria-label="For you" className="space-y-0.5">
                {asks.map((a) => (
                  <AskRow key={a.id} ask={a} onOpen={() => open(a)} />
                ))}
              </div>
            </section>
          )}
          {items.length > 0 && (
            <div role="listbox" aria-label="Mentions" className="space-y-0.5">
              {items.map((m) => (
                <HitRow key={`${m.channel}-${m.id}`} id={`mention-${m.channel}-${m.id}`} hit={mentionHit(
                  m,
                  handles(
                  ),
                )} selected={false} fresh={m.new} onOpen={() => open(m)} />
              ))}
            </div>
          )}
          {list.hasNextPage && (
            <div className="px-3 py-2">
              <Button variant="ghost" busy={list.isFetchingNextPage} onClick={() => void list.fetchNextPage()}>
                Show more
              </Button>
            </div>
          )}
        </div>
      )}
    </Pane>
  );
}
