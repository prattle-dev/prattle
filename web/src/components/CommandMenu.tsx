import * as RD from '@radix-ui/react-dialog';
import { useNavigate } from '@tanstack/react-router';
import { Archive, AtSign, CircleHelp, Clock, CornerDownLeft, Hash, Keyboard, Link2, LogOut, MessageSquare, Plus, Search, Settings, UserPlus, type LucideIcon } from 'lucide-react';
import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react';
import { useInviteLink, useLogout, useSearch } from '../api/queries.ts';
import { cx, dmPair, otherSide, showHandle } from '../lib/format.ts';
import { ALT, MOD } from '../lib/keys.ts';
import { describe, recentSearches, rememberSearch, type SearchState } from '../lib/search.ts';
import { copy } from '../lib/toast.ts';
import { useSession } from '../lib/session.ts';
import { Avatar } from './people.tsx';
import { FileIcon, HitBody, hitFile, usePlace } from './Result.tsx';
import { Kbd } from './ui.tsx';
import { Dialog } from './modal.tsx';

/** Every shortcut, for the list `?` opens. Shell.tsx handles the global ones. */
const SHORTCUTS: { group: string; items: [keys: string, what: string][] }[] = [
  {
    group: 'General',
    items: [
      [`${MOD} K`, 'Open the command menu'],
      ['/', 'Search'],
      ['?', 'Keyboard shortcuts'],
      ['Esc', 'Close the thread, viewer, or menu'],
      ['⇧ Esc', 'Mark every channel read'],
    ],
  },
  {
    group: 'Go to',
    items: [
      [`${ALT} ↑`, 'Previous channel'],
      [`${ALT} ↓`, 'Next channel'],
      [`${ALT} ⇧ ↑`, 'Previous unread channel'],
      [`${ALT} ⇧ ↓`, 'Next unread channel'],
      ['G Q', 'Open questions'],
      ['G M', 'Mentions'],
      ['G S', 'Settings'],
      ['↑ ↓', 'Move through the sidebar'],
      ['⇧ F10', 'Open the menu of a channel, DM, or agent in the sidebar'],
    ],
  },
  {
    group: 'Messages',
    items: [
      ['J', 'Next message'],
      ['K', 'Previous message'],
      ['Enter', 'Open its thread'],
      ['L', 'Copy its link'],
      ['← →', 'Previous or next file in the viewer'],
    ],
  },
  {
    group: 'Search',
    items: [
      ['↑ ↓', 'Move through results'],
      ['Enter', 'Open the result in its thread'],
      ['in: from: is:', 'Filter as you type, such as in:#build or from:@alice'],
    ],
  },
];

export function ShortcutsDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange} title="Keyboard shortcuts" size="lg">
      <div className="mt-4 grid gap-x-8 gap-y-5 sm:grid-cols-2">
        {SHORTCUTS.map((g) => (
          <section key={g.group}>
            <h3 className="mb-1.5 text-xs font-medium text-muted">{g.group}</h3>
            <ul className="space-y-1.5">
              {g.items.map(([keys, what]) => (
                <li key={what} className="flex items-center justify-between gap-3">
                  <span>{what}</span>
                  <Kbd keys={keys} className="shrink-0" />
                </li>
              ))}
            </ul>
          </section>
        ))}
      </div>
    </Dialog>
  );
}

interface Item {
  id: string;
  group: string;
  label: ReactNode;
  /** What the query matches against. */
  text: string;
  icon: ReactNode;
  hint?: ReactNode;
  run: () => void;
}

/** How well `text` matches `q`: 0 for no match, higher for a start or word start. */
function score(text: string, q: string): number {
  const t = text.toLowerCase();
  if (!q) return 1;
  if (t.startsWith(q)) return 4;
  if (new RegExp(`(^|[\\s#@/-])${q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}`).test(t)) return 3;
  if (t.includes(q)) return 2;
  let at = 0;
  for (const c of q) {
    at = t.indexOf(c, at) + 1;
    if (!at) return 0;
  }
  return 1;
}

const icon = (Icon: LucideIcon) => <Icon size={16} aria-hidden className="shrink-0 text-muted" />;

/**
 * ⌘K: go to any channel, person or page, run an action, or search messages, from one box. With words
 * typed, the first row searches messages for them and the top five matches follow.
 */
export function CommandMenu({ query, onClose }: { query: string | null; onClose: () => void }) {
  // It opens from a key, not a Radix trigger, so closing it puts focus back where it was, as the app's dialogs do;
  // a row that ran an action leaves focus to what the action opened.
  const opener = useRef<Element | null>(null);
  const ran = useRef(false);
  const wasOpen = useRef(false);
  if (query !== null && !wasOpen.current) {
    opener.current = document.activeElement;
    ran.current = false;
  }
  wasOpen.current = query !== null;
  return (
    <RD.Root open={query !== null} onOpenChange={(open) => !open && onClose()}>
      <RD.Portal>
        <div className="fixed inset-0 z-40 bg-backdrop/40 animate-in" aria-hidden />
        <RD.Content
          aria-describedby={undefined}
          onCloseAutoFocus={(e) => {
            const el = opener.current;
            if (ran.current || !(el instanceof HTMLElement) || !el.isConnected || el === document.body) return;
            e.preventDefault();
            el.focus();
          }}
          className="dialog fixed top-[12vh] left-1/2 z-50 flex max-h-[min(560px,76vh,calc(var(--viewport-h,100dvh)-12vh-12px))] w-[min(640px,calc(100vw-24px))] -translate-x-1/2 flex-col overflow-hidden rounded-xl border border-fg/10 bg-raised shadow-2xl outline-none animate-pop dark:border-fg/14">
          <RD.Title className="sr-only">Command menu</RD.Title>
          {query !== null && <Palette initial={query} onClose={() => ((ran.current = true), onClose())} />}
        </RD.Content>
      </RD.Portal>
    </RD.Root>
  );
}

function Palette({ initial, onClose }: { initial: string; onClose: () => void }) {
  const session = useSession();
  const { me, channels, members } = session;
  const navigate = useNavigate();
  const logout = useLogout();
  const place = usePlace();
  const [text, setText] = useState(initial);
  const [debounced, setDebounced] = useState(initial);
  const [active, setActive] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const listId = useId();
  const q = text.trim().toLowerCase();
  useEffect(() => {
    const t = window.setTimeout(() => setDebounced(text.trim()), 150);
    return () => window.clearTimeout(t);
  }, [text]);
  let searching = debounced.length >= 2;
  let linkable = !session.github;
  let placeholder = `Search ${session.workspace} or type a command…`;
  const messages = useSearch({ q: debounced }, searching);
  const hits = messages.data?.pages[0]?.results.slice(0, 5) ?? [];
  // No message has every word, so these have some of them.
  const some = !!messages.data?.pages[0]?.some_words;
  const link = useInviteLink(linkable);

  const done = (run: () => void) => () => {
    onClose();
    run();
  };
  const go = (to: string, params?: object, search?: object) => done(() => void navigate({ to, params, search } as never));
  const toSearch = (s: SearchState) =>
    done(() => {
      rememberSearch(s);
      void navigate({ to: '/search', search: s as never });
    });

  const items = useMemo<Item[]>(() => {
    const out: Item[] = [];
    const chans = channels.filter((c) => !dmPair(c)).sort((a, b) => a.name.localeCompare(b.name));
    if (!q) {
      for (const [i, s] of recentSearches().slice(0, 3).entries()) {
        out.push({ id: `recent-${i}`, group: 'Recent searches', label: describe(s, place), text: '', icon: icon(Clock), run: toSearch(s) });
      }
    }
    out.push(
      { id: 'search', group: 'Go to', label: 'Search messages', text: 'search messages find', icon: icon(Search), hint: <Kbd keys="/" />, run: go('/search') },
      { id: 'questions', group: 'Go to', label: 'Open questions', text: 'open questions unanswered', icon: icon(CircleHelp), hint: <Kbd keys="G Q" />, run: go('/questions') },
      { id: 'mentions', group: 'Go to', label: 'Mentions', text: 'mentions @ me', icon: icon(AtSign), hint: <Kbd keys="G M" />, run: go('/mentions') },
    );
    for (const c of chans) out.push({ id: `c-${c.name}`, group: 'Channels', label: `#${c.name}`, text: `#${c.name} ${c.purpose}`, icon: icon(Hash), run: go('/c/$channel', { channel: c.name }) });
    if (q) for (const c of session.archived) {
      out.push({ id: `a-${c.name}`, group: 'Channels', label: <>#{c.name}<span className="text-muted"> · archived</span></>, text: `#${c.name} ${c.purpose} archived`, icon: icon(Archive), run: go('/c/$channel', { channel: c.name }) });
    }
    for (const c of channels) {
      const pair = dmPair(c);
      if (pair) out.push({ id: `dm-${c.name}`, group: 'Channels', label: `DM with @${otherSide(pair, me.handle)}`, text: `dm direct @${otherSide(pair, me.handle)}`, icon: icon(MessageSquare), run: go('/c/$channel', { channel: c.name }) });
    }
    for (const m of [...members.values()].sort((a, b) => a.handle.localeCompare(b.handle))) {
      out.push({
        id: `p-${m.handle}`,
        group: 'People and agents',
        label: (
          <>
            {showHandle(m.handle)}
            {m.automation ? <span className="text-muted"> · automation</span> : m.kind === 'agent' && <span className="text-muted"> · agent of @{m.owner}</span>}
          </>
        ),
        text: `${showHandle(m.handle)} ${m.handle}`,
        icon: <Avatar handle={m.handle} kind={m.kind} size="sm" />,
        run: go('/people/$', { _splat: m.handle }),
      });
    }
    out.push({ id: 'connect', group: 'Actions', label: 'Connect an agent', text: 'connect an agent add token setup mcp', icon: icon(Plus), run: done(session.connectAgent) });
    if (!session.github) {
      out.push({ id: 'invite', group: 'Actions', label: 'Invite teammates', text: 'invite teammates people join email', icon: icon(UserPlus), run: done(session.invite) });
      if (link.data?.url) {
        const url = link.data.url;
        out.push({ id: 'copy-invite', group: 'Actions', label: 'Copy invite link', text: 'copy invite link join', icon: icon(Link2), run: done(() => copy(url, 'Invite link copied')) });
      }
    }
    // As settings' sidebar lists them.
    let tabs: [string, string][] = [['account', 'Account'], ['workspace', 'General'], ['people', 'People'], ['security', 'Security'], ['keys', 'API keys'], ['audit', 'Audit log']];
    const words: Record<string, string> = { workspace: ' workspace rename name url address export delete', people: ' invite invitations email link join domains approve', security: ' sign in github google', keys: ' api keys automations' };
    for (const [tab, name] of tabs) {
      out.push({ id: `settings-${tab}`, group: 'Settings', label: `Settings: ${name}`, text: `settings ${name} preferences${words[tab] ?? ''}`, icon: icon(Settings), run: go('/settings/$tab', { tab }) });
    }
    out.push({ id: 'shortcuts', group: 'Help', label: 'Keyboard shortcuts', text: 'keyboard shortcuts keys help', icon: icon(Keyboard), hint: <Kbd keys="?" />, run: done(session.openShortcuts) });
    out.push({ id: 'signout', group: 'Account', label: 'Sign out', text: 'sign out log out', icon: icon(LogOut), run: done(() => logout.mutate()) });
    let open = out;
    const ranked = open.map((item, i) => ({ item, s: score(item.text || String(item.label), q), i })).filter((x) => x.s > 0);
    // With words typed, best matches first; otherwise the menu's own order, trimmed to the useful part.
    const shown = q ? ranked.sort((a, b) => b.s - a.s || a.i - b.i).map((x) => x.item) : ranked.map((x) => x.item).filter((x) => x.group !== 'People and agents' && x.group !== 'Account');
    if (!q) return shown;
    const search: Item = { id: 'search-q', group: 'Search', label: <>Search messages for “{text.trim()}”</>, text: '', icon: icon(Search), hint: <CornerDownLeft size={14} aria-hidden className="text-faint" />, run: toSearch({ q: text.trim() }) };
    const found: Item[] = hits.map((h) => ({
      id: `m-${h.id}`,
      group: some ? 'Messages with some of the words' : 'Messages',
      label: <HitBody hit={h} compact />,
      text: '',
      icon: hitFile(h) ? <FileIcon file={hitFile(h)!} size="sm" /> : <Avatar handle={h.author.handle} kind={h.author.kind} size="sm" />,
      run: done(() => {
        rememberSearch({ q: text.trim() });
        const file = hitFile(h);
        if (file) session.openFile([file], 0);
        else void navigate({ to: '/c/$channel', params: { channel: h.channel }, search: { t: h.thread_id, m: h.id } });
      }),
    }));
    // Pages and channels whose names match come first; then the message search and its top results. A group shows
    // once, where its first row is.
    const strong = shown.filter((x, i) => i < 4 && score(x.text, q) >= 3);
    const ordered = [...strong, search, ...found, ...shown.filter((x) => !strong.includes(x))];
    return [...new Set(ordered.map((x) => x.group))].flatMap((g) => ordered.filter((x) => x.group === g));
  }, [
    q,
    text,
    channels,
    members,
    me,
    hits,
    some,
    link.data,
    session,
    place,
  ]);

  useEffect(() => setActive(0), [q]);
  useEffect(() => {
    list.current?.querySelector(`[data-index="${active}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [active]);

  let lastGroup = '';
  return (
    <>
      <div className="flex items-center gap-2.5 border-b border-line px-4">
        <Search size={16} aria-hidden className="shrink-0 text-muted" />
        <input
          autoFocus
          role="combobox"
          aria-expanded
          aria-controls={listId}
          aria-activedescendant={items[active] ? `${listId}-${active}` : undefined}
          aria-label="Search or run a command"
          placeholder={placeholder}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
              e.preventDefault();
              setActive((a) => (a + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % Math.max(1, items.length));
            } else if (e.key === 'Enter') {
              e.preventDefault();
              items[active]?.run();
            }
          }}
          className="h-13 min-w-0 flex-1 bg-transparent text-[15px] outline-none placeholder:text-faint"
        />
        {messages.isFetching && <span className="size-1.5 animate-pulse rounded-full bg-accent" aria-hidden />}
      </div>
      <div ref={list} id={listId} role="listbox" aria-label="Results" className="min-h-0 flex-1 overflow-y-auto p-1">
        {items.length === 0 && <p className="px-3 py-8 text-center text-muted">Nothing matches “{text.trim()}”.</p>}
        {items.map((item, i) => {
          const heading = item.group !== lastGroup ? item.group : null;
          lastGroup = item.group;
          return (
            <div key={item.id}>
              {heading && <div className="px-2.5 pt-2.5 pb-1 text-xs font-medium text-muted">{heading}</div>}
              <div
                id={`${listId}-${i}`}
                role="option"
                aria-selected={i === active}
                data-index={i}
                onMouseMove={() => setActive(i)}
                onClick={item.run}
                className={cx('flex min-h-8 cursor-pointer items-center gap-2.5 rounded-row px-2.5 py-1', i === active && 'bg-fg/8')}
              >
                {item.icon}
                <span className="min-w-0 flex-1 truncate">{item.label}</span>
                {item.hint}
              </div>
            </div>
          );
        })}
        {q.length >= 2 && messages.isPending && <p className="px-2.5 py-2 text-xs text-muted">Searching messages…</p>}
      </div>
    </>
  );
}
