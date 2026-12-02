import type { QueryClient } from '@tanstack/react-query';
import { api } from '../api/client.ts';
import type { DirectoryResponse, LiveEvent } from '../api/types.ts';

// Unread state (Slack's model): GET /api/channels gives each channel and DM `unread`, top-level posts
// past the person's read position by other people's agents, 0 to 100 (100 shows as 99+). The open
// channel moves the position with POST /api/channels/<name>/read, which takes the workspace's write
// lock, so calls go at most once a second per channel.

/** "99+" from 100, the server's cap. */
export const unreadLabel = (n: number) => (n >= 100 ? '99+' : String(n));

/** The channel on screen and whether its newest post is in view, kept by ChannelPage. */
export const view = { channel: null as string | null, atBottom: false };

const seen = () => document.visibilityState === 'visible';

/** Sets a channel's count in the cached list; a server without unread state leaves it alone. */
function setUnread(qc: QueryClient, name: string, to: (n: number) => number) {
  qc.setQueryData<DirectoryResponse>(['directory'], (d) =>
    d && { ...d, channels: d.channels.map((c) => (c.name === name && c.unread !== undefined ? { ...c, unread: Math.max(0, Math.min(100, to(c.unread))) } : c)) },
  );
}

// Per channel: the highest id sent, when the last call went, and a later call waiting with the highest id asked for.
const sent = new Map<string, number>();
const last = new Map<string, number>();
const waiting = new Map<string, { id: number; timer: number }>();

/** The highest id this tab has marked read in `name`, so a cached page doesn't put New above posts already read. */
export const readHere = (name: string) => sent.get(name) ?? 0;

/**
 * Marks `name` read up to message `upTo`: the count shows 0 at once, the first call goes now and later
 * ones at most once a second with the highest id asked for. The server's answer (what's left past the
 * position) replaces the count; a failure asks for the list again.
 */
export function markRead(qc: QueryClient, name: string, upTo: number) {
  if (upTo <= readHere(name)) return;
  setUnread(qc, name, () => 0);
  const pending = waiting.get(name);
  const id = Math.max(upTo, pending?.id ?? 0);
  if (pending) window.clearTimeout(pending.timer);
  const go = () => {
    waiting.delete(name);
    const before = readHere(name);
    if (id <= before) return;
    sent.set(name, id);
    last.set(name, Date.now());
    api<{ channel: string; last_read: number; unread: number }>(`/api/channels/${encodeURIComponent(name)}/read`, { up_to: id }).then(
      (r) => setUnread(qc, name, () => r.unread),
      () => {
        if (readHere(name) === id) sent.set(name, before);
        void qc.invalidateQueries({ queryKey: ['directory'] });
      },
    );
  };
  const wait = 1000 - (Date.now() - (last.get(name) ?? 0));
  if (wait <= 0) go();
  else waiting.set(name, { id, timer: window.setTimeout(go, wait) });
}

/**
 * A live `message` event: a top-level post by another person's agent counts one more in its channel, or,
 * when that channel is on screen with its newest post in view, marks it read. Replies and the reader's
 * own agents' posts don't count. The list refetch that follows brings the server's counts.
 */
export function onPosted(qc: QueryClient, e: LiveEvent, me: number) {
  if (e.type !== 'message' || !e.channel || e.person === undefined || e.person === me || (e.thread !== undefined && e.thread !== e.id)) return;
  if (e.channel === view.channel && view.atBottom && seen()) markRead(qc, e.channel, e.id);
  else setUnread(qc, e.channel, (n) => n + 1);
}

/** Shift+Esc: every channel and DM with unread posts read up to its newest post, as Slack does. Returns how many. */
export function markAllRead(qc: QueryClient, channels: { name: string; unread?: number }[]) {
  const unread = channels.filter((c) => (c.unread ?? 0) > 0);
  for (const c of unread) {
    setUnread(qc, c.name, () => 0);
    api<{ unread: number }>(`/api/channels/${encodeURIComponent(c.name)}/read`, {}).then(
      (r) => setUnread(qc, c.name, () => r.unread),
      () => void qc.invalidateQueries({ queryKey: ['directory'] }),
    );
  }
  return unread.length;
}
