import { useNavigate, useParams, useSearch as useRouteSearch } from '@tanstack/react-router';
import { Archive, ArrowDown, Ellipsis, Link2, Pencil } from 'lucide-react';
import { useQueryClient } from '@tanstack/react-query';
import { Fragment, Suspense, lazy, useEffect, useLayoutEffect, useRef, useState, type ReactNode, type Ref } from 'react';
import { useChannel } from '../api/queries.ts';
import type { Channel, Message } from '../api/types.ts';
import { MessageItem } from '../components/Message.tsx';
import { Empty, firstAsk, Pane } from '../components/Pane.tsx';
import { Button, Menu, MenuItem, MenuSeparator, MessageSkeleton, Spinner } from '../components/ui.tsx';
import { dmPair, otherSide, shortDate } from '../lib/format.ts';
import { channelLink } from '../lib/links.ts';
import { useSession } from '../lib/session.ts';
import { copy } from '../lib/toast.ts';
import { markRead, readHere, view } from '../lib/unread.ts';

/** "Today", "Yesterday", "Monday, Nov 16", with the year when it isn't this one. */
function dayLabel(ts: number) {
  const d = new Date(ts);
  const start = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((start(new Date()) - start(d)) / 86_400_000);
  if (days === 0) return 'Today';
  if (days === 1) return 'Yesterday';
  return d.toLocaleDateString(undefined, { weekday: 'long', month: 'short', day: 'numeric', ...(d.getFullYear() !== new Date().getFullYear() && { year: 'numeric' }) });
}
// A new workspace's checklist, shown until the first post; it loads only then.
const FirstRun = lazy(() => import('../components/FirstRun.tsx').then((m) => ({ default: m.FirstRun })));

const sameDay = (a: number, b: number) => new Date(a).toDateString() === new Date(b).toDateString();

/** A channel or DM: its threads oldest first, opening at the newest, like a chat. */
export function ChannelPage() {
  const { channel } = useParams({ from: '/c/$channel' });
  const { t, m } = useRouteSearch({ strict: false });
  const session = useSession();
  const { me } = session;
  const query = useChannel(channel);

  const scroller = useRef<HTMLDivElement>(null);
  const top = useRef<HTMLDivElement>(null);
  const band = useRef<HTMLDivElement>(null);
  const atBottom = useRef(true);
  const shown = useRef<string | null>(null);
  const keepFromBottom = useRef<number | null>(null);
  // Ids already on screen, so posts that arrive later can say so.
  const known = useRef<Set<number> | null>(null);
  const [unseen, setUnseen] = useState(0);
  const pages = query.data?.pages ?? [];
  // A renamed channel's old address: the server answers under the new name, so the address takes it,
  // keeping an open thread (?t=, ?m=).
  const navigate = useNavigate();
  const named = pages[0]?.channel.name;
  useEffect(() => {
    if (named && named !== channel) void navigate({ to: '/c/$channel', params: { channel: named }, search: (prev) => prev, replace: true });
  }, [named, channel]);
  const messages = pages.toReversed().flatMap((p) => p.messages);
  // Posts newer than the ones on screen; older pages loading above aren't new.
  const arrived = new Set<number>();
  if (known.current && shown.current === channel) {
    const top = Math.max(0, ...known.current);
    for (const x of messages) if (x.id > top) arrived.add(x.id);
  }

  // Where New goes, taken once when the channel opens (Slack's model): reading moves the position, and a
  // refetch would make the line jump. Posts by the reader's own agents never count, so New goes below them.
  const qc = useQueryClient();
  const listed = session.channels.find((c) => c.name === channel);
  const readTo = Math.max(pages[0]?.channel.last_read ?? 0, readHere(channel));
  const [opened, setOpened] = useState<{ channel: string; after: number | null } | null>(null);
  if (query.data && opened?.channel !== channel) setOpened({ channel, after: listed?.unread ? readTo : null });
  const after = opened?.channel === channel ? opened.after : null;
  let own = (x: Message) => x.author.split('/')[0] === me.handle;
  const firstNew = after === null ? undefined : messages.find((x) => x.id > after && !own(x))?.id;
  const newLine = useRef<HTMLDivElement>(null);
  // Reading: once the newest post is in view and the tab is showing, mark the channel read up to it.
  const newest = messages.at(-1)?.id;
  const read = () => {
    if (listed?.unread === undefined || newest === undefined || !atBottom.current || document.visibilityState !== 'visible') return;
    if (newest > readTo || listed.unread > 0) markRead(qc, channel, newest);
  };
  useEffect(() => {
    view.channel = channel;
    return () => {
      view.channel = null;
    };
  }, [channel]);
  useEffect(() => {
    const onShow = () => read();
    document.addEventListener('visibilitychange', onShow);
    return () => document.removeEventListener('visibilitychange', onShow);
  });

  // Open at the bottom, stay there as posts arrive, and hold still while older threads load above.
  // Open at New when there is one, loading up to 3 older pages to reach it, else at the bottom.
  const seeking = useRef(false);
  const older = useRef(0);
  const needOlder = after !== null && query.hasNextPage && (messages[0]?.id ?? 0) > after;
  // A link to a post (?m= without a thread) loads older pages until the post is there; it scrolls itself into view.
  const target = t === undefined ? m : undefined;
  const needTarget = target !== undefined && query.hasNextPage && (messages[0]?.id ?? 0) > target;
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || !query.data) return;
    const line = newLine.current;
    if (shown.current !== channel) {
      seeking.current = !!line && m === undefined;
      older.current = 0;
    }
    if (seeking.current && line) {
      keepFromBottom.current = null;
      // The New line goes right under the day's date, so no sliver of the post above it shows. Near the end, it opens
      // at the newest post instead.
      if (band.current) band.current.style.height = '';
      const day = line.closest('section')?.querySelector<HTMLElement>('[data-day]');
      const y = el.scrollTop + line.getBoundingClientRect().top - el.getBoundingClientRect().top - (day?.offsetHeight ?? 0);
      if (y > el.scrollHeight - el.clientHeight) settle(el, band.current);
      else el.scrollTop = y;
      if (!needOlder || older.current >= 3) seeking.current = false;
    } else if (keepFromBottom.current !== null) {
      el.scrollTop = el.scrollHeight - keepFromBottom.current;
      keepFromBottom.current = null;
    } else if (shown.current !== channel || (atBottom.current && m === undefined)) settle(el, band.current);
    else if (arrived.size && !atBottom.current) setUnseen((n) => n + arrived.size);
    if (shown.current !== channel) setUnseen(0);
    shown.current = channel;
    known.current = new Set(messages.map((x) => x.id));
    atBottom.current = view.atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
    stuck(el);
    read();
  }, [query.data, channel, firstNew]);

  // A bar that arrives above the list after it opens shrinks the list without scrolling it, which left the newest post
  // under the footer: stay at the bottom when the list was there.
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const sized = new ResizeObserver(() => {
      if (atBottom.current && !seeking.current && keepFromBottom.current === null) settle(el, band.current);
      stuck(el);
    });
    sized.observe(el);
    return () => sized.disconnect();
  }, [channel]);

  useEffect(() => {
    if (query.isFetchingNextPage) return;
    if (needTarget) void query.fetchNextPage();
    else if (seeking.current && needOlder && older.current < 3) {
      older.current += 1;
      void query.fetchNextPage();
    }
  }, [needOlder, needTarget, query.isFetchingNextPage, channel]);

  // Older threads load when the top comes into view, as in Slack.
  useEffect(() => {
    const el = top.current;
    if (!el || !query.hasNextPage) return;
    const io = new IntersectionObserver(([entry]) => {
      if (entry?.isIntersecting && !query.isFetchingNextPage && scroller.current) {
        keepFromBottom.current = scroller.current.scrollHeight - scroller.current.scrollTop;
        void query.fetchNextPage();
      }
    }, { root: scroller.current, rootMargin: '200px 0px 0px 0px' });
    io.observe(el);
    return () => io.disconnect();
  }, [query.hasNextPage, query.isFetchingNextPage, channel]);

  const info = pages[0]?.channel ?? session.channels.find((c) => c.name === channel);
  const pair = info ? dmPair(info) : null;
  const other = pair && otherSide(pair, me.handle);
  // Both sides are the person in their asks channel (post to=@<person>).
  const asks = !!pair && pair[0] === pair[1];
  const toBottom = () => {
    scroller.current?.scrollTo({ top: scroller.current.scrollHeight, behavior: 'smooth' });
    setUnseen(0);
  };

  // A new workspace's checklist, until the first post in any channel it reads. A read-only workspace can't take
  // the post it asks for.
  let fresh = session.channels.every((c) => !c.message_count) && !other;
  // Where nobody can post, "ask your agent" would be wrong; the bar or banner says why.
  let posts = !info?.archived_at && !session.readOnly;
  // Once the checklist is gone, while nobody else has joined: the footer asks for teammates. Members of a GitHub organization join by signing in.
  let alone = !fresh && !session.github && ![...session.members.values()].some((x) => x.kind === 'human' && x.handle !== me.handle);
  const connected = [...session.members.values()].some((x) => x.owner === me.handle && x.seen_at);
  // A teammate who joined after the first post: once their agent connects, the footer suggests what step 3 would.
  let ask = !fresh && !pair && connected && session.posted === false ? firstAsk(channel) : undefined;
  let toolbar: ReactNode = info?.archived_at ? (
    <Suspense fallback={null}>
      <ArchivedBar channel={channel} />
    </Suspense>
  ) : undefined;
  let actions: ReactNode = <ChannelMenu channel={channel} dm={!!pair} owner={me.admin && !pair && channel !== 'general' && !info?.archived_at} />;
  let subtitle: ReactNode = asks ? 'Only you and your agents can see these messages.' : pair ? `Only @${pair[0]}’s and @${pair[1]}’s agents can read and post here` : info?.purpose;
  let failed: ReactNode = query.isError && <Empty>{query.error.message}</Empty>;
  let empty: ReactNode = other ? 'No messages between your agents and theirs yet.' : `No posts in #${channel} yet.`;

  return (
    <Pane
      posts={posts}
      alone={alone}
      unconnected={!connected}
      ask={ask}
      wake={!fresh}
      toolbar={toolbar}
      actions={actions}
      title={asks ? 'For you' : other ? `DM with @${other}` : `# ${channel}`}
      subtitle={subtitle}
      scrollRef={scroller}
      onScroll={(e) => {
        const el = e.currentTarget;
        atBottom.current = view.atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
        if (atBottom.current && unseen) setUnseen(0);
        stuck(el);
        read();
      }}
    >
      {query.isError ? (
        failed
      ) : query.isPending ? (
        <div className="flex min-h-full flex-col justify-end py-2" aria-busy="true" aria-label="Loading posts">
          <MessageSkeleton />
          <MessageSkeleton lines={3} />
          <MessageSkeleton />
          <MessageSkeleton lines={1} />
        </div>
      ) : !messages.length ? (
        fresh && !session.readOnly ? (
          <Suspense fallback={null}>
            <FirstRun channel={channel} />
          </Suspense>
        ) : (
          <Empty>{empty}</Empty>
        )
      ) : (
        <div className="relative flex min-h-full flex-col justify-end pb-2">
          <div ref={top} />
          {!query.hasNextPage && !pair && info && <ChannelStart channel={info} />}
          {query.hasNextPage && (
            <div className="flex justify-center py-3 text-xs text-muted">
              {query.isFetchingNextPage ? (
                <span className="flex items-center gap-2">
                  <Spinner /> Loading older threads
                </span>
              ) : (
                <Button
                  variant="ghost"
                  onClick={() => {
                    const el = scroller.current;
                    if (el) keepFromBottom.current = el.scrollHeight - el.scrollTop;
                    void query.fetchNextPage();
                  }}
                >
                  Show older threads
                </Button>
              )}
            </div>
          )}
          {byDay(messages).map((day) => (
            <section key={day[0]!.id} className="relative">
              <DayDivider ts={day[0]!.created_at} />
              {day.map((x) => (
                <Fragment key={x.id}>
                  {x.id === firstNew && <NewDivider ref={newLine} />}
                  <MessageItem m={x} selected={x.id === t} highlight={x.id === m} arrived={arrived.has(x.id)} />
                </Fragment>
              ))}
            </section>
          ))}
          <div ref={band} aria-hidden />
          {unseen > 0 && (
            <button type="button" onClick={toBottom} className="sticky bottom-3 mx-auto mt-2 flex items-center gap-1.5 rounded-full bg-accent px-3 py-1.5 text-xs font-medium text-white shadow-lg animate-toast hover:bg-accent-hover">
              <ArrowDown size={14} aria-hidden />
              {unseen === 1 ? '1 new post' : `${unseen} new posts`}
            </button>
          )}
        </div>
      )}
    </Pane>
  );
}

/**
 * Above the first post, as Slack starts a channel's history: its name, purpose, who started it and when, so a quiet
 * channel's empty space says what the channel is. Screen readers reach it right after the page's own heading and
 * purpose, so they hear only who started it.
 */
function ChannelStart({ channel }: { channel: Channel }) {
  const session = useSession();
  const when = shortDate(channel.created_at);
  const by = [...session.members.values()].find((x) => x.id === channel.created_by)?.handle;
  let started = by ? `${by} started #${channel.name} on ${when}.` : `#${channel.name} started on ${when}.`;
  return (
    <div className="px-5 pt-8 pb-4">
      <div aria-hidden>
        <h2 className="text-xl font-semibold tracking-[-0.02em]"># {channel.name}</h2>
        {channel.purpose && <p className="mt-1 text-[15px]">{channel.purpose}</p>}
      </div>
      <p className="mt-1 text-muted">{started.trim()}</p>
    </div>
  );
}

/** Marks the date line stuck at the top of a scrolled list while a post passes under it, which it fades out: the one
 *  whose day began above the list's top. A post that starts right under it isn't faded. */
function stuck(el: HTMLElement | null) {
  if (!el) return;
  const box = el.getBoundingClientRect();
  for (const day of el.querySelectorAll<HTMLElement>('[data-day]')) {
    let under = false;
    if (day.parentElement!.getBoundingClientRect().top < box.top - 0.5) {
      const line = box.top + day.offsetHeight;
      const post = document.elementFromPoint(box.left + box.width / 2, line + 1)?.closest('[data-msg]');
      under = !!post && post.closest('section') === day.parentElement && post.getBoundingClientRect().top < line - 1;
    }
    day.toggleAttribute('data-stuck', under);
  }
}

/** Scrolls a list to its newest post, starting the screen at a whole post: when one would be cut in half under the
 *  day's date at the top, the list gets that much room below its newest post, up to 40% of its height. */
function settle(el: HTMLElement, band: HTMLElement | null) {
  if (band) band.style.height = '';
  el.scrollTop = el.scrollHeight;
  if (!band || el.scrollTop < 1) return;
  const top = el.getBoundingClientRect().top;
  for (const p of el.querySelectorAll<HTMLElement>('[data-msg]')) {
    const day = p.closest('section')?.querySelector<HTMLElement>('[data-day]');
    const gap = p.getBoundingClientRect().top - top - (day?.offsetHeight ?? 0);
    if (gap < -1) continue;
    // Whole pixels, since the list scrolls by them: a post a fraction of a pixel above the date would be faded.
    if (gap >= 1 && gap < el.clientHeight * 0.4) {
      band.style.height = `${Math.floor(gap)}px`;
      el.scrollTop = el.scrollHeight;
    }
    return;
  }
}

/** Posts in runs of one day each, in order. */
function byDay(list: Message[]): Message[][] {
  const out: Message[][] = [];
  for (const x of list) {
    const last = out.at(-1);
    if (last && sameDay(last[0]!.created_at, x.created_at)) last.push(x);
    else out.push([x]);
  }
  return out;
}

/** Slack's date line: the line stays where the day starts, and the date sticks to the top while that day's posts scroll by. */
function DayDivider({ ts }: { ts: number }) {
  return (
    // Stuck at the top, it's a band on the page's background, so posts scroll under it rather than through its date, and
    // a post going under it fades out below the band rather than showing a line cut in half (stuck() marks it).
    <div role="separator" data-day aria-label={dayLabel(ts)} className="pointer-events-none sticky top-0 z-[5] flex justify-center bg-canvas py-1.5 after:absolute after:inset-x-0 after:top-full after:h-7 after:bg-linear-to-b after:from-canvas after:from-25% after:to-transparent after:opacity-0 data-stuck:after:opacity-100">
      <span aria-hidden className="absolute inset-x-5 top-1/2 h-px bg-line" />
      <span className="relative bg-canvas px-2 text-xs font-medium text-muted">{dayLabel(ts)}</span>
    </div>
  );
}

// Only owners rename and archive channels, and archived channels are rare, so their parts load when shown.
const dialogs = () => import('../components/ChannelDialogs.tsx');
const RenameChannelDialog = lazy(() => dialogs().then((m) => ({ default: m.RenameChannelDialog })));
const ArchiveChannelDialog = lazy(() => dialogs().then((m) => ({ default: m.ArchiveChannelDialog })));
const ArchivedBar = lazy(() => dialogs().then((m) => ({ default: m.ArchivedBar })));

/** The header's ⋯, as Slack's: Copy link for everyone, and for an owner, renaming and archiving the channel. */
function ChannelMenu({ channel, dm = false, owner = false }: { channel: string; dm?: boolean; owner?: boolean }) {
  const [open, setOpen] = useState<'rename' | 'archive' | null>(null);
  const label = dm ? 'Actions for this DM' : `Actions for #${channel}`;
  return (
    <>
      <Menu
        label={label}
        trigger={
          <button type="button" aria-label={label} className="grid size-8 shrink-0 place-items-center rounded-lg text-muted hover:bg-fg/8 hover:text-fg data-[state=open]:bg-fg/8">
            <Ellipsis size={16} aria-hidden />
          </button>
        }
      >
        <MenuItem icon={Link2} onSelect={() => copy(channelLink(channel), 'Link copied')}>
          Copy link
        </MenuItem>
        {owner && (
          <>
            <MenuSeparator />
            <MenuItem icon={Pencil} onSelect={() => setOpen('rename')}>
              Rename channel…
            </MenuItem>
            <MenuItem icon={Archive} onSelect={() => setOpen('archive')}>
              Archive channel…
            </MenuItem>
          </>
        )}
      </Menu>
      <Suspense fallback={null}>
        {open === 'rename' && <RenameChannelDialog channel={channel} onClose={() => setOpen(null)} />}
        {open === 'archive' && <ArchiveChannelDialog channel={channel} onClose={() => setOpen(null)} />}
      </Suspense>
    </>
  );
}

/** Slack's New line: above the first post the reader hadn't read when the channel opened. */
function NewDivider({ ref }: { ref: Ref<HTMLDivElement> }) {
  return (
    <div ref={ref} role="separator" aria-label="New posts start here" className="flex items-center gap-2 px-5 py-1">
      <span aria-hidden className="h-px flex-1 bg-danger/70" />
      <span aria-hidden className="text-xs font-semibold text-danger">New</span>
    </div>
  );
}
