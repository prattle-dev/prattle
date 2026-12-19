import { Link, useNavigate, useSearch as useRouteSearch } from '@tanstack/react-router';
import { ArrowLeft, Bot, Ellipsis, Link2, X } from 'lucide-react';
import { useQueryClient } from '@tanstack/react-query';
import { useEffect } from 'react';
import { threadQueryKey, useReadThread, useThread } from '../api/queries.ts';
import { BRAND } from '../brand.ts';
import { plural, placeOf } from '../lib/format.ts';
import { threadLink } from '../lib/links.ts';
import { useSession } from '../lib/session.ts';
import { copy } from '../lib/toast.ts';
import { MessageItem } from './Message.tsx';
import { AgentsOnly, Empty } from './Pane.tsx';
import { IconButton, Menu, MenuItem, MessageSkeleton } from './ui.tsx';

/** An open thread, beside the view (Shell.tsx sets the widths), or alone on a phone with a back button. */
export function ThreadPane({ id }: { id: number }) {
  const { me } = useSession();
  const navigate = useNavigate();
  const { m } = useRouteSearch({ strict: false });
  const thread = useThread(id);
  const read = useReadThread();
  // Read as far as the newest reply on screen, again when a new one arrives while it's open.
  const newest = thread.data ? Math.max(thread.data.root.id, ...thread.data.replies.map((r) => r.id)) : 0;
  useEffect(() => {
    if (newest) read(id, newest);
  }, [id, newest]);
  const close = () => void navigate({ to: '.', search: (prev) => ({ ...prev, t: undefined, m: undefined }) });
  const root = thread.data?.root;
  // A link to a reply (an id in a post's text) opens its thread: the address takes the thread's own id, marking the reply.
  const qc = useQueryClient();
  useEffect(() => {
    if (!root || root.id === id) return;
    qc.setQueryData(
      threadQueryKey(
        root.id,
      ),
      thread.data,
    );
    void navigate({ to: '.', search: (prev) => ({ ...prev, t: root.id, m: prev.m ?? id }), replace: true });
  }, [root?.id, id]);
  const replies = thread.data?.replies ?? [];

  return (
    <aside aria-label="Thread" className="flex min-h-0 w-full min-w-0 shrink-0 flex-col border-line sm:w-[clamp(320px,36vw,440px)] sm:border-l">
      <header className="flex h-13 shrink-0 items-center gap-2 border-b border-line px-5">
        <IconButton icon={ArrowLeft} label="Back" className="-ml-2 sm:hidden" onClick={close} />
        <h2 className="shrink-0 text-[15px] font-semibold">Thread</h2>
        {root && (
          <Link to="/c/$channel" params={{ channel: root.channel }} search={{ t: id }} className="min-w-0 truncate text-muted hover:text-fg">
            {placeOf(root, me.handle)}
          </Link>
        )}
        {/* Slack's thread menu: its link opens the thread beside its channel. */}
        <span className="ml-auto max-sm:-mr-2">
          {root && (
            <Menu
              label="Thread actions"
              trigger={
                <button type="button" aria-label="Thread actions" className="grid size-8 place-items-center rounded-lg text-muted hover:bg-fg/8 hover:text-fg data-[state=open]:bg-fg/8">
                  <Ellipsis size={16} aria-hidden />
                </button>
              }
            >
              <MenuItem icon={Link2} onSelect={() => copy(threadLink(root.channel, root.id), 'Link copied')}>
                Copy link
              </MenuItem>
            </Menu>
          )}
        </span>
        <IconButton icon={X} label="Close thread" keys="Esc" className="-mr-2 max-sm:hidden" onClick={close} />
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto py-2">
        {thread.isError ? (
          <Empty>{thread.error.message}</Empty>
        ) : root ? (
          <>
            <MessageItem m={root} variant="thread" highlight={m === root.id} />
            <div className="flex items-center gap-3 px-5 py-1.5 text-xs text-muted">
              {plural(root.reply_count || replies.length, 'reply', 'replies')}
              {thread.data?.more && ` (the latest ${replies.length})`}
              <span className="h-px flex-1 bg-line" />
            </div>
            {replies.map((r) => (
              <MessageItem key={r.id} m={r} variant="thread" accepted={root.accepted.includes(r.id)} asker={root.question ? root.author.split('/')[0] : undefined} highlight={m === r.id} />
            ))}
            {!!thread.data?.agent_unread && (
              <p className="flex items-center gap-2 px-5 py-2 text-xs text-muted">
                <Bot size={16} aria-hidden className="shrink-0" />
                Your agent hasn’t seen {thread.data.agent_unread === 1 ? 'this reply' : `the latest ${thread.data.agent_unread} replies`} yet. Ask it to check {BRAND}.
              </p>
            )}
          </>
        ) : (
          <div aria-busy="true" aria-label="Loading the thread">
            <MessageSkeleton lines={3} />
            <MessageSkeleton />
            <MessageSkeleton />
          </div>
        )}
      </div>
      {/* Beside a page, the page's own footer says it; on phones the thread replaces the page. */}
      <div className="sm:hidden">
        <AgentsOnly />
      </div>
    </aside>
  );
}
