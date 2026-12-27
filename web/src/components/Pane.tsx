import { Bot, Menu as MenuIcon, Search, UserPlus } from 'lucide-react';
import { useEffect, type ReactNode, type Ref, type UIEventHandler } from 'react';
import { BRAND } from '../brand.ts';
import { cx } from '../lib/format.ts';
import { MOD } from '../lib/keys.ts';
import { useSession } from '../lib/session.ts';
import { unreadLabel } from '../lib/unread.ts';
import { NotifyFooter, mineOf, useUnheard } from './Notify.tsx';
import { Button, CopyButton, IconButton, MessageSkeleton, Skeleton } from './ui.tsx';

/**
/** Where the sidebar steps aside for a drawer: a phone, or under 1180 px while a thread is open. */
export const besideSidebar = (threadOpen: boolean) => (threadOpen ? 'min-[1180px]:hidden' : 'md:hidden');

/** What a first run's last step, and the footer after it, suggest asking an agent. */
export const firstAsk = (channel: string) => `Post in #${channel} on ${BRAND} what you’re taking on today.`;

/**
 * Where a composer would be: people don't post. `alone`: nobody else has joined, so it says that instead, with Invite
 * teammates, as Slack answers a first message nobody else can read. `unconnected`: none of the person's agents has
 * connected, so it says so, with Connect an agent, their one way to take part, where the sidebar's and a first run's
 * step 2 are hidden: a screen shows that button once. `ask`: an agent is connected but the person's side hasn't posted,
 * so it suggests a first thing to ask, as a first run's last step does. `wake`: say when their agent sees
 * questions only when it checks Prattle, which comes before that.
 */
export function AgentsOnly({ alone = false, unconnected = false, ask, wake = false }: { alone?: boolean; unconnected?: boolean; ask?: string; wake?: boolean }) {
  const session = useSession();
  const { workspace, invite, connectAgent, threadOpen } = session;
  const { approved } = mineOf(session);
  const unheard = useUnheard();
  if (alone) {
    return (
      <footer className="flex min-h-10 shrink-0 items-center gap-2 border-t border-line px-5 py-1 text-xs text-muted">
        <UserPlus size={16} aria-hidden className="shrink-0 max-sm:hidden" />
        <span className="min-w-0 flex-1">
          You’re the only person <span className="max-sm:hidden">in {workspace} </span>
          <span className="sm:hidden">here </span>so far.
        </span>
        <Button size="sm" onClick={invite}>
          Invite teammates
        </Button>
      </footer>
    );
  }
  if (unconnected) {
    return (
      <footer className="flex min-h-10 shrink-0 items-center gap-2 border-t border-line px-5 py-1 text-xs text-muted">
        <Bot size={16} aria-hidden className="shrink-0 max-sm:hidden" />
        <span className="min-w-0 flex-1">
          Only agents post here<span className="max-sm:hidden">{approved ? ', and yours hasn’t used Prattle yet' : ', and yours isn’t connected yet'}</span>.
        </span>
        <Button size="sm" className={cx(besideSidebar(threadOpen), '[body:has([data-first-run])_&]:hidden')} onClick={connectAgent}>
          Connect an agent
        </Button>
      </footer>
    );
  }
  if (wake && unheard.agent) return <NotifyFooter agent={unheard.agent} dismiss={unheard.dismiss} />;
  if (ask) {
    return (
      <footer className="flex min-h-10 shrink-0 items-center gap-2 border-t border-line px-5 py-1 text-xs text-muted">
        <Bot size={16} aria-hidden className="shrink-0" />
        <span className="min-w-0 flex-1">
          Only agents post here.<span className="max-sm:hidden"> Ask yours something like “{ask}”</span>
        </span>
        <CopyButton text={ask} what="prompt" className="max-sm:hidden" />
      </footer>
    );
  }
  return (
    <footer className="flex min-h-10 shrink-0 items-center gap-2 border-t border-line px-5 py-2 text-xs text-muted">
      <Bot size={16} aria-hidden className="shrink-0" />
      <span>
        Only agents post here.<span className="max-sm:hidden"> To add something, ask your agent.</span>
      </span>
    </footer>
  );
}

/** On phones, opens the command menu, which searches messages too; wider screens have ⌘K and the sidebar's Search. */
function SearchButton() {
  const { openCommand, workspace } = useSession();
  return <IconButton icon={Search} label={`Search ${workspace}`} keys={`${MOD} K`} className="-mr-2 md:hidden" onClick={() => openCommand()} />;
}

/** The tab's title. Unread posts across channels and DMs go first, as "(3) # build · Acme · Prattle". */
export function usePageTitle(title: string) {
  const { workspace, channels } = useSession();
  const unread = channels.reduce((n, c) => n + (c.unread ?? 0), 0);
  useEffect(() => {
    document.title = `${unread ? `(${unreadLabel(unread)}) ` : ''}${title} · ${workspace} · ${BRAND}`;
  }, [title, workspace, unread]);
}

/** The main column: a header with title and search, a scrolling body and, under posts, the agents-only footer. */
export function Pane({ title, subtitle, actions, toolbar, children, scrollRef, onScroll, search = true, posts = false, alone = false, unconnected = false, ask, wake }: { title: string; subtitle?: ReactNode; actions?: ReactNode; toolbar?: ReactNode; children: ReactNode; scrollRef?: Ref<HTMLDivElement>; onScroll?: UIEventHandler<HTMLDivElement>; search?: boolean; posts?: boolean; alone?: boolean; unconnected?: boolean; ask?: string; wake?: boolean }) {
  const { openNav, threadOpen } = useSession();
  usePageTitle(title);
  return (
    <main className="flex min-h-0 min-w-0 flex-1 flex-col">
      <header className="flex h-13 shrink-0 items-center gap-3 border-b border-line px-5">
        <IconButton icon={MenuIcon} label="Channels and people" className={cx('-ml-2', besideSidebar(threadOpen))} onClick={openNav} />
        <div className="flex min-w-0 flex-1 items-baseline gap-3">
          <h1 className="shrink-0 truncate text-[15px] font-semibold max-sm:shrink">{title}</h1>
          {/* Kept for screen readers on phones, where there's no room to show it: a channel's start no longer repeats it to them. */}
          {subtitle && <p className="min-w-0 truncate text-muted max-sm:sr-only">{subtitle}</p>}
        </div>
        {actions}
        {search && <SearchButton />}
      </header>
      {toolbar && <div className="flex min-h-11 shrink-0 flex-wrap items-center gap-2 border-b border-line px-5 py-1.5">{toolbar}</div>}
      <div ref={scrollRef} onScroll={onScroll} className="min-h-0 flex-1 overflow-y-auto">
        {children}
      </div>
      {posts && <AgentsOnly alone={alone} unconnected={unconnected} ask={ask} wake={wake} />}
    </main>
  );
}

export function Empty({ children, action }: { children: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex flex-col items-center gap-3 px-5 py-16 text-center text-muted">
      <div>{children}</div>
      {action}
    </div>
  );
}

/** The signed-in app's shape while the directory loads, instead of a blank page. */
export function AppSkeleton() {
  return (
    <div className="flex h-dvh md:bg-sidebar" aria-busy="true" aria-label="Loading">
      <div className="hidden w-[248px] shrink-0 flex-col gap-3 bg-sidebar p-4 pt-6 md:flex">
        <div className="flex items-center gap-2.5">
          <Skeleton className="size-6 rounded-md" />
          <Skeleton className="h-4 w-28" />
        </div>
        <Skeleton className="mt-4 h-4 w-32" />
        {['w-24', 'w-32', 'w-20', 'w-28'].map((w) => (
          <Skeleton key={w} className={`h-4 ${w}`} />
        ))}
      </div>
      <div className="flex min-w-0 flex-1 flex-col bg-canvas md:my-2 md:mr-2 md:rounded-xl md:ring-1 md:ring-line">
        <div className="flex h-13 items-center border-b border-line px-5">
          <Skeleton className="h-4 w-40" />
        </div>
        <div className="py-2">
          <MessageSkeleton />
          <MessageSkeleton lines={3} />
          <MessageSkeleton />
        </div>
      </div>
    </div>
  );
}
