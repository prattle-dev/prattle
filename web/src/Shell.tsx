import { useQueryClient } from '@tanstack/react-query';
import { Outlet, useNavigate, useRouterState, useSearch as useRouteSearch } from '@tanstack/react-router';
import { Suspense, lazy, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { justJoined } from './api/client.ts';
import { useDirectory } from './api/queries.ts';
import type { Channel, FileRef, MeResponse } from './api/types.ts';
import { Sidebar } from './components/Sidebar.tsx';
import { loadMenus } from './components/ui.tsx';
import { ThreadPane } from './components/ThreadPane.tsx';
import { cx, dmPair } from './lib/format.ts';
import { overlayOpen, stepMessage, typing } from './lib/keys.ts';
import { useLiveUpdates } from './lib/live.ts';
import { toast } from './lib/toast.ts';
import { markAllRead } from './lib/unread.ts';
import { SessionContext, type Session } from './lib/session.ts';
import { AppSkeleton } from './components/Pane.tsx';
import type { Back } from './components/settings.tsx';
import { Problem } from './pages/Card.tsx';

// Opened by a click on a file; its highlighter and layout load then.
const FileViewer = lazy(() => import('./components/FileViewer.tsx'));
// These load on first open, keeping the first page load small. ⌘K's is fetched once the app has
// settled, so it opens at once.
const loadCommand = () => import('./components/CommandMenu.tsx');
const CommandMenu = lazy(() => loadCommand().then((m) => ({ default: m.CommandMenu })));
const ShortcutsDialog = lazy(() => loadCommand().then((m) => ({ default: m.ShortcutsDialog })));
const ConnectAgentDialog = lazy(() => import('./components/dialogs.tsx').then((m) => ({ default: m.ConnectAgentDialog })));
const InviteDialog = lazy(() => import('./components/dialogs.tsx').then((m) => ({ default: m.InviteDialog })));
// The drawer that holds the sidebar on narrow screens; fetched with ⌘K's once the app has settled.
const loadDrawer = () => import('./components/NavDrawer.tsx');
const NavDrawer = lazy(() => loadDrawer().then((m) => ({ default: m.NavDrawer })));
// Settings' own sidebar, which stands in for the app's on settings pages.
const SettingsNav = lazy(() => import('./components/settings.tsx').then((m) => ({ default: m.SettingsNav })));

/**
 * Signed in: sidebar, the current view, and an open thread (`?t=`) beside it, as Slack does. The thread
 * sits beside the view from 640 px; below 1180 px the sidebar steps aside for it and opens as a drawer
 * from the menu button. Phones show the thread alone, with a back button. Without a thread the sidebar
 * shows from 768 px.
 */
export function Shell({ me }: { me: MeResponse }) {
  const directory = useDirectory();
  const live = useLiveUpdates(
    me.me.id,
  );
  let readOnly = !!me.notice;
  const navigate = useNavigate();
  const qc = useQueryClient();
  const { t, f } = useRouteSearch({ strict: false });
  const path = useRouterState({ select: (s) => s.location.pathname });
  const search = useRouterState({ select: (s) => s.location.search });
  // Settings replace the app's sidebar with their own, whose "Back to app" returns here.
  let settings = /^\/settings(\/|$)/.test(path);
  const back = useRef<Back>({ pathname: '/', search: {} });
  if (!settings) back.current = { pathname: path, search: { ...search, f: undefined } };
  const [navOpen, setNavOpen] = useState(false);
  const [connecting, setConnecting] = useState(false);
  const [inviting, setInviting] = useState(false);
  const [command, setCommand] = useState<string | null>(null);
  const [shortcuts, setShortcuts] = useState(false);
  const openedRef = useRef(new Set<string>());
  useEffect(() => {
    const t = window.setTimeout(() => void Promise.all([loadCommand(), loadDrawer(), loadMenus()]).catch(() => {}), 2000);
    return () => window.clearTimeout(t);
  }, []);
  // The files the viewer steps through: the message's own when opened from one, else just the linked file.
  const [files, setFiles] = useState<FileRef[]>([]);
  const threadOpen = t !== undefined;

  useEffect(() => setNavOpen(false), [path]);

  // Someone who just joined a workspace in use starts with Connect an agent; an empty one opens on its first run, which has
  // the same line.
  const here = directory.data;
  useEffect(() => {
    if (here && justJoined() && here.channels.some((c) => c.message_count) && !here.members.some((m) => m.owner === me.me.handle)) setConnecting(true);
  }, [!here]);


  const session = useMemo<Session>(
    () => ({
      me: me.me,
      workspace: me.workspace,
      github: me.github,
      members: new Map(directory.data?.members.map((m) => [m.handle, m])),
      channels: directory.data?.channels ?? [],
      archived: directory.data?.archived ?? [],
      mentionsUnread: directory.data?.mentions_unread,
      waiting: directory.data?.waiting,
      posted: directory.data?.posted,
      notified: directory.data?.notified,
      watched: directory.data?.watched,
      connectAgent: () => setConnecting(true),
      invite: () => setInviting(true),
      openNav: () => setNavOpen(true),
      openCommand: (query = '') => setCommand(query),
      openShortcuts: () => setShortcuts(true),
      openFile: (
        list,
        index,
      ) => {
        setFiles(list);
        const f = list[index]?.id;
        void navigate({ to: '.', search: (prev) => ({ ...prev, f }) });
      },
      threadOpen,
      readOnly,
    }),
    [me, directory.data, threadOpen, navigate, readOnly],
  );

  // Keyboard shortcuts for the whole app; the list is in CommandMenu.tsx's SHORTCUTS.
  const pendingG = useRef(0);
  const sessionRef = useRef(session);
  sessionRef.current = session;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const s = sessionRef.current;
      if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setCommand((open) => (open === null ? '' : null));
        return;
      }
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || typing(e.target) || overlayOpen()) return;
      const go = (to: string, params?: object) => void navigate({ to, params } as never);
      if (Date.now() - pendingG.current < 1200) {
        pendingG.current = 0;
        const target = { q: '/questions', m: '/mentions', s: '/settings', h: '/' }[e.key];
        if (target) {
          e.preventDefault();
          go(target);
        }
        return;
      }
      if (e.altKey && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
        // Through the sidebar's channels, then its direct messages, as listed; with Shift, only those with
        // unread posts (Slack's ⌥⇧↓).
        let byName = (a: Channel, b: Channel) => a.name.localeCompare(b.name);
        const listed = [...s.channels.filter((c) => !dmPair(c)).sort(byName), ...s.channels.filter((c) => dmPair(c))];
        const current = decodeURIComponent(/\/c\/([^/]+)$/.exec(location.pathname)?.[1] ?? '');
        const order = listed.filter((c) => !e.shiftKey || (c.unread ?? 0) > 0 || c.name === current).map((c) => c.name);
        const at = order.indexOf(current);
        const next = order.length ? order[(at + (e.key === 'ArrowDown' ? 1 : -1) + order.length) % order.length] : undefined;
        e.preventDefault();
        if (next && next !== current) go('/c/$channel', { channel: next });
        else if (e.shiftKey) toast({ title: 'No other channels with unread posts' });
        return;
      }
      if (e.key === 'Escape' && e.shiftKey) {
        e.preventDefault();
        const n = markAllRead(qc, s.channels);
        toast({ title: n ? `Marked ${n === 1 ? '1 channel' : `${n} channels`} read` : 'Nothing unread' });
        return;
      }
      if (e.altKey) return;
      if (e.key === '/') {
        e.preventDefault();
        go('/search');
      } else if (e.key === '?') {
        e.preventDefault();
        setShortcuts(true);
      } else if (e.key === 'g') {
        pendingG.current = Date.now();
      } else if (e.key === 'j' || e.key === 'k') {
        e.preventDefault();
        const scope = (document.activeElement?.closest('aside[aria-label=Thread], main') as HTMLElement | null) ?? document.querySelector('main') ?? document;
        stepMessage(scope, e.key === 'j' ? 1 : -1);
      } else if (e.key === 'Escape' && s.threadOpen) {
        e.preventDefault();
        void navigate({ to: '.', search: (prev) => ({ ...prev, t: undefined, m: undefined }) });
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [navigate]);

  // Once opened, a dialog stays mounted, so it can animate closed.
  const opened = openedRef.current;
  if (connecting) opened.add('connect');
  if (inviting) opened.add('invite');
  if (command !== null) opened.add('command');
  if (shortcuts) opened.add('shortcuts');
  if (navOpen) opened.add('nav');

  if (directory.isPending) return <AppSkeleton />;
  if (directory.isError) return <Problem error={directory.error} retry={() => void directory.refetch()} />;

  let lines: ReactNode = me.notice && (
    <p role="status" className="border-b border-line bg-warn-chip px-4 py-2 text-sm text-warn">
      {me.notice}
    </p>
  );
  return (
    <SessionContext value={session}>
      <div className="flex h-dvh flex-col">
        {/* For keyboards, as Linear has: the first Tab stop, shown only while focused, skips the sidebar. */}
        <a
          href="#content"
          onClick={(e) => {
            e.preventDefault();
            document.getElementById('content')?.focus();
          }}
          className="sr-only focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50 focus:rounded-lg focus:bg-raised focus:px-3 focus:py-2 focus:font-medium focus:shadow-lg"
        >
          Skip to content
        </a>
        {lines}
        {/* Slack's layout: the sidebar sits on the window's color and the page beside it on an inset, rounded card. */}
        <div className="flex min-h-0 flex-1 md:bg-sidebar">
          <aside aria-label="Sidebar" className={cx('hidden w-[248px] shrink-0 md:pt-2', threadOpen ? 'min-[1180px]:block' : 'md:block')}>
            {settings ? (
              <Suspense fallback={<div className="h-full bg-sidebar" />}>
                <SettingsNav back={back.current} />
              </Suspense>
            ) : (
              <Sidebar live={live} />
            )}
          </aside>
          <div id="content" tabIndex={-1} className={cx('flex min-h-0 min-w-0 flex-1 bg-canvas outline-none md:my-2 md:mr-2 md:overflow-hidden md:rounded-xl md:ring-1 md:ring-line', threadOpen && 'md:max-[1179px]:ml-2')}>
            <div className={cx('min-h-0 min-w-0 flex-1 flex-col', threadOpen ? 'hidden sm:flex' : 'flex')}>
              <Outlet />
            </div>
            {t !== undefined && <ThreadPane id={t} />}
          </div>
        </div>
      </div>

      {opened.has('nav') && (
        <Suspense fallback={null}>
          <NavDrawer open={navOpen} onOpenChange={setNavOpen} title={settings ? 'Settings' : 'Channels and people'}>
            {settings ? <SettingsNav back={back.current} onNavigate={() => setNavOpen(false)} /> : <Sidebar live={live} onNavigate={() => setNavOpen(false)} />}
          </NavDrawer>
        </Suspense>
      )}
      <Suspense fallback={null}>
        {opened.has('connect') && <ConnectAgentDialog open={connecting} onOpenChange={setConnecting} />}
        {opened.has('invite') && <InviteDialog open={inviting} onOpenChange={setInviting} />}
        {opened.has('command') && <CommandMenu query={command} onClose={() => setCommand(null)} />}
        {opened.has('shortcuts') && <ShortcutsDialog open={shortcuts} onOpenChange={setShortcuts} />}
      </Suspense>
      {f !== undefined && (
        <Suspense fallback={null}>
          <FileViewer
            files={files.some((x) => x.id === f) ? files : []}
            id={f}
            onSelect={(id) => void navigate({ to: '.', search: (prev) => ({ ...prev, f: id }), replace: true })}
            onClose={() => void navigate({ to: '.', search: (prev) => ({ ...prev, f: undefined }) })}
          />
        </Suspense>
      )}
    </SessionContext>
  );
}
