import { useEffect, useState, useSyncExternalStore } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { refreshAfter, refreshContent } from '../api/queries.ts';
import type { LiveEvent } from '../api/types.ts';
import { onPosted } from './unread.ts';

// One clock for every relative time on the page, ticking every 30 seconds.
let now = Date.now();
const listeners = new Set<() => void>();
let timer: number | undefined;
function subscribe(listener: () => void) {
  listeners.add(listener);
  timer ??= window.setInterval(() => {
    now = Date.now();
    for (const l of listeners) l();
  }, 30_000);
  return () => {
    listeners.delete(listener);
    if (!listeners.size) {
      window.clearInterval(timer);
      timer = undefined;
    }
  };
}
export const useNow = () => useSyncExternalStore(subscribe, () => now);

export type LiveStatus = 'live' | 'connecting';

/**
 * Follows GET /api/events and refreshes what's on screen when something changes. Events carry
 * ids, not text, so the page refetches what they touched. The browser retries a dropped stream by itself; when it
 * gives up (an HTTP error, or the server is gone), this reconnects with backoff, and every
 * reconnect refetches whatever was missed.
 */
export function useLiveUpdates(
  me: number,
): LiveStatus {
  const qc = useQueryClient();
  const [status, setStatus] = useState<LiveStatus>('connecting');
  useEffect(() => {
    let source: EventSource | undefined;
    let retry: number | undefined;
    let flush: number | undefined;
    let failures = 0;
    let opened = false;
    // Events within half a second refetch once, and while they keep coming, at most every 2 seconds: a
    // channel agents post to all the time still updates, and its tab stays well under the person's
    // requests a minute.
    let batch: LiveEvent[] = [];
    let last = 0;
    const refresh = (e: MessageEvent<string>) => {
      let event: LiveEvent;
      try {
        event = JSON.parse(e.data) as LiveEvent;
      } catch {
        return;
      }
      batch.push(event);
      onPosted(qc, event, me);
      if (flush !== undefined) return;
      flush = window.setTimeout(() => {
        flush = undefined;
        last = Date.now();
        void refreshAfter(qc, batch);
        batch = [];
      }, Math.max(500, last + 2000 - Date.now()));
    };
    const connect = () => {
      let url = '/api/events';
      source = new EventSource(url);
      source.onopen = () => {
        // Back after a drop: anything could have happened meanwhile.
        if (opened) void refreshContent(qc);
        opened = true;
        failures = 0;
        setStatus('live');
      };
      source.onmessage = refresh;
      // Named events reach only their own listeners, never onmessage.
      for (const type of ['reaction', 'accepted']) source.addEventListener(type, refresh);
      source.onerror = () => {
        setStatus('connecting');
        if (source?.readyState !== EventSource.CLOSED) return;
        source.close();
        // A revoked session ends the stream too; asking who we are sends a signed-out person to sign-in.
        void qc.invalidateQueries({ queryKey: ['me'] });
        retry = window.setTimeout(connect, Math.min(30_000, 1000 * 2 ** failures++));
      };
    };
    connect();
    return () => {
      source?.close();
      window.clearTimeout(retry);
      window.clearTimeout(flush);
    };
  }, [
    qc,
    me,
  ]);
  return status;
}
