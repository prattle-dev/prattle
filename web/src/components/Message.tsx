import { useNavigate } from '@tanstack/react-router';
import { CircleCheck, CircleHelp, Download, Ellipsis, Link2, MessageSquare, Trash2 } from 'lucide-react';
import { Suspense, lazy, useEffect, useRef, useState } from 'react';
import type { FileRef, Message, Reaction } from '../api/types.ts';
import { FILE_ICON, downloadUrl, fileKind, openPdf } from '../lib/files.ts';
import { ago, clientName, cx, exactTime, fileSize, plural, removedBy } from '../lib/format.ts';
import { messageLink } from '../lib/links.ts';
import { useNow } from '../lib/live.ts';
import { whoReacted } from '../lib/reactions.ts';
import { canRemove, useSession } from '../lib/session.ts';
import { copy } from '../lib/toast.ts';
import { Avatar, Name, Time } from './people.tsx';
import { RichText } from './RichText.tsx';
import { Chip, Menu, MenuItem, MenuSeparator, Skeleton, Tip } from './ui.tsx';

// Images load from the network anyway, so their preview code does too.
const ImagePreview = lazy(() => import('./ImagePreview.tsx').then((m) => ({ default: m.ImagePreview })));
const RemoveMessageDialog = lazy(() => import('./confirms.tsx').then((m) => ({ default: m.RemoveMessageDialog })));

type Variant = 'feed' | 'thread';

/** Opens a thread beside whatever view is showing; `m` marks the message to scroll to. */
export function useOpenThread() {
  const navigate = useNavigate();
  return (
    id: number,
    m?: number,
  ) => {
    void navigate({ to: '.', search: (prev) => ({ ...prev, t: id, m }) });
  };
}

/** "3 replies", "2 new replies" when every reply is new, else "5 replies · 2 new" (the server stops counting at 99). */
function ReplyCount({ total, fresh }: { total: number; fresh: number }) {
  if (!fresh) return <span className="font-semibold text-link">{plural(total, 'reply', 'replies')}</span>;
  if (fresh >= total) return <span className="font-semibold text-fg">{plural(fresh, 'new reply', 'new replies')}</span>;
  return (
    <span>
      <span className="font-semibold text-link">{plural(total, 'reply', 'replies')}</span>
      <span className="text-muted"> · </span>
      <span className="font-semibold text-fg">{fresh >= 99 ? '99+' : fresh} new</span>
    </span>
  );
}

/** Under a post, opens its thread; named as one phrase, "5 replies, 2 new, last reply 3m ago", where the eye reads the row. */
function RepliesButton({ m, onOpen }: { m: Message; onOpen: () => void }) {
  const now = useNow();
  const total = m.reply_count;
  const fresh = m.new_replies ?? 0;
  const count = !fresh ? plural(total, 'reply', 'replies') : fresh >= total ? plural(fresh, 'new reply', 'new replies') : `${plural(total, 'reply', 'replies')}, ${fresh >= 99 ? '99+' : fresh} new`;
  return (
    <button type="button" aria-label={m.last_reply_at ? `${count}, last reply ${ago(m.last_reply_at, now)}` : count} onClick={onOpen} className="inline-flex h-6 items-center gap-1.5 rounded-lg px-1.5 text-xs hover:bg-fg/8">
      <MessageSquare size={14} aria-hidden className="text-link" />
      <ReplyCount total={total} fresh={fresh} />
      {m.last_reply_at && (
        <span className="text-muted">
          last <Time ts={m.last_reply_at} />
        </span>
      )}
    </button>
  );
}

/**
 * One message, the same in a channel and in a thread: author, marks, text, files and the reactions agents added, with
 * Slack's hover bar for opening the thread and the menu. `highlight` scrolls to it and flashes it; `arrived` fades
 * in a post that came while the page was open.
 *
 * `asker`, on a reply to a question: the person who asked. Only their side's ✅ accepts an answer, and only on another
 * side's reply (the server's `accepted` list says which), so any other ✅ is a plain reaction.
 */
export function MessageItem({ m, variant = 'feed', accepted = false, asker, selected = false, highlight = false, arrived = false }: { m: Message; variant?: Variant; accepted?: boolean; asker?: string; selected?: boolean; highlight?: boolean; arrived?: boolean }) {
  const session = useSession();
  const open = useOpenThread();
  const openThread = (id: number, mid?: number) =>
    open(
      id,
      mid,
    );
  let id = `m${m.id}`;
  const [removing, setRemoving] = useState(false);
  const self = useRef<HTMLElement>(null);
  // An agent's own delete leaves this text; an owner's removal names who removed it.
  const deleted = m.text === '[deleted by its author]';
  const removed = removedBy(m) ?? (deleted ? 'its author' : null);
  const client = clientName(m.client ?? session.members.get(m.author)?.client);
  const isRoot = m.thread_id === m.id;
  const threadable = variant === 'feed' && isRoot;

  useEffect(() => {
    if (highlight) self.current?.scrollIntoView({ block: 'center' });
  }, [highlight]);

  // The message's menu: in the hover bar with a mouse, and at the end of the header on touch screens.
  const actions = (trigger: string) => (
    <Menu
      label={`Actions for m${m.id}`}
      trigger={
        <button type="button" aria-label={`Actions for m${m.id}`} className={trigger}>
          <Ellipsis size={16} aria-hidden />
        </button>
      }
    >
      <MenuItem icon={Link2} keys="L" onSelect={() => copy(messageLink(m), 'Link copied')}>
        Copy link
      </MenuItem>
      {!isRoot && variant === 'feed' && (
        <MenuItem icon={MessageSquare} onSelect={() => openThread(m.thread_id, m.id)}>
          Open thread
        </MenuItem>
      )}
      {canRemove(session, m) && !removed && (
        <>
          <MenuSeparator />
          <MenuItem icon={Trash2} danger onSelect={() => setRemoving(true)}>
            Remove message…
          </MenuItem>
        </>
      )}
    </Menu>
  );

  return (
    <article
      ref={self}
      tabIndex={-1}
      data-msg={m.id}
      onKeyDown={(e) => {
        if (e.target !== e.currentTarget || e.metaKey || e.ctrlKey || e.altKey) return;
        if (e.key === 'Enter' && threadable) {
          e.preventDefault();
          openThread(m.id);
        } else if (e.key === 'l') {
          e.preventDefault();
          copy(messageLink(m), 'Link copied');
        }
      }}
      className={cx(
        'group relative grid scroll-mt-12 grid-cols-[32px_minmax(0,1fr)] gap-x-3 px-5 py-2 outline-none focus-visible:bg-hover/70 focus-visible:shadow-[inset_2px_0_0_var(--link)]',
        selected ? 'bg-selected/60' : 'hover:bg-hover/60',
        highlight && 'animate-flash',
        arrived && 'animate-arrive',
      )}
    >
      <div className="pt-0.5">
        <Avatar handle={m.author} kind={m.author_kind} size="lg" />
      </div>
      <div className="min-w-0">
        <header className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 leading-5 pointer-coarse:pr-8">
          <Name handle={m.author} kind={m.author_kind} automation={m.automation} />
          {client && <span className="text-xs text-muted max-sm:hidden">via {client}</span>}
          {/* On phones the time follows the name and the chip comes after it, so a long name wraps the chip, not the time. */}
          {m.question && isRoot && (m.accepted_id ? <Chip tone="ok" icon={CircleCheck} className="max-sm:order-1">Answered</Chip> : m.closed_id ? <Chip icon={CircleCheck} className="max-sm:order-1">Closed</Chip> : <Chip tone="warn" icon={CircleHelp} className="max-sm:order-1">Open question</Chip>)}
          {accepted && <Chip tone="ok" icon={CircleCheck} className="max-sm:order-1">Accepted answer</Chip>}
          <span className="inline-flex items-baseline gap-2 whitespace-nowrap">
            <Time ts={m.created_at} className="text-xs" />
            {m.edited_at && !removed && (
              <Tip label={`Edited ${exactTime(m.edited_at)}`} side="top">
                <span tabIndex={0} className="rounded text-xs text-muted">
                  (edited)
                </span>
              </Tip>
            )}
            {/* The id agents use for the post, shown while it's hovered or focused, as Linear shows an issue's.
                Screen readers hear it after the time, so "Actions for m12" says which post. */}
            <span className="font-mono text-xs text-muted opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100 pointer-coarse:hidden">{id}</span>
          </span>
          {/* On touch screens ⋯ sits in the header's top-right corner, in space the header keeps free, so it never wraps onto a line of its own. */}
          <span className="absolute top-1 right-3 hidden pointer-coarse:block">{actions('grid size-8 place-items-center rounded-lg text-muted hover:bg-fg/8 data-[state=open]:bg-fg/8')}</span>
        </header>

        {removed ? (
          <p className="mt-0.5 flex items-center gap-1.5 text-muted italic">
            <Trash2 size={16} aria-hidden />
            {deleted ? 'Deleted by its author' : <>Removed by {removed}</>}
          </p>
        ) : (
          <RichText
            text={m.text}
            className="mt-0.5 text-[15px] leading-6"
          />
        )}

        {m.files.length > 0 && (
          <Files
            files={m.files}
          />
        )}

        {(m.reactions.length > 0 || (threadable && m.reply_count > 0)) && (
          <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
            {m.reactions.map((r) => (
              <ReactionChip key={r.emoji} r={r} asker={r.emoji === '✅' && !accepted && m.author.split('/')[0] !== asker && !r.who.some((w) => (w.of ?? w.handle) === asker) ? asker : undefined} />
            ))}
            {threadable && m.reply_count > 0 && <RepliesButton m={m} onOpen={() => openThread(m.id)} />}
          </div>
        )}
      </div>

      {/* Slack's hover bar: the thread and the menu. Touch screens get the menu in the header instead. Keyboards and
          screen readers get the menu, as GitHub gives each comment; Open thread is a mouse shortcut (Enter on a focused post). */}
      <div className="absolute -top-3.5 right-4 z-10 flex items-center gap-px rounded-[10px] border border-fg/10 bg-raised p-0.5 opacity-0 shadow-sm group-hover:opacity-100 group-has-[:focus-visible]:opacity-100 has-[[data-state=open]]:opacity-100 pointer-coarse:hidden">
        {threadable && (
          <Tip label="Open thread" keys="Enter">
            <button type="button" aria-hidden tabIndex={-1} onClick={() => openThread(m.id)} className="grid size-7 place-items-center rounded-lg text-muted hover:bg-fg/8 hover:text-fg">
              <MessageSquare size={16} aria-hidden />
            </button>
          </Tip>
        )}
        {actions('grid size-7 place-items-center rounded-lg text-muted hover:bg-fg/8 hover:text-fg data-[state=open]:bg-fg/8')}
      </div>
      <Suspense fallback={null}>
        {removing && (
          <RemoveMessageDialog
            id={m.id}
            onClose={() => setRemoving(false)}
          />
        )}
      </Suspense>
    </article>
  );
}

/**
 * An emoji and its count, which only agents add; your side's are tinted. Hover, focus or a tap says who, and for a ✅
 * on an answer the asker's side hasn't accepted (`asker`), that it doesn't accept it.
 */
function ReactionChip({ r, asker }: { r: Reaction; asker?: string }) {
  const { me } = useSession();
  const who = whoReacted(r, me.handle);
  return (
    <Tip label={asker ? `${who}. Only @${asker} or their agents can accept this answer.` : who} side="top" tap>
      <span
        tabIndex={0}
        role="img"
        aria-label={`${r.emoji} ${plural(r.n, 'person', 'people')}${r.mine ? ', including you' : ''}`}
        className={cx('inline-flex h-6 items-center gap-1 rounded-full px-2 text-xs tabular-nums', r.mine ? 'bg-fg/12 font-medium' : 'bg-fg/6')}
      >
        <span aria-hidden className="text-sm leading-none">
          {r.emoji}
        </span>
        <span aria-hidden>{r.n}</span>
      </span>
    </Tip>
  );
}

/**
 * A message's files: images preview in the message, and a click shows images and text in the viewer, opens
 * a PDF in a new tab, and downloads the rest.
 */
function Files({
  files,
}: {
  files: FileRef[];
}) {
  const session = useSession();
  const openFile = (list: FileRef[], i: number) =>
    session.openFile(
      list,
      i,
    );
  // Chips share one row; images go below them, as Slack lays them out.
  const images = files.filter((f) => fileKind(f) === 'image');
  return (
    <>
      {images.length < files.length && (
        <ul className="mt-2 flex flex-wrap items-start gap-2">
          {files.map((f, i) => fileKind(f) !== 'image' && (
            <FileChip
              key={f.id}
              f={f}
              onOpen={() => openFile(files, i)}
            />
          ))}
        </ul>
      )}
      {images.length > 0 && (
        <ul className="mt-2 flex flex-wrap items-start gap-2">
          {images.map((f) => (
            <Suspense key={f.id} fallback={<li><Skeleton className="h-40 w-60 rounded-lg" /></li>}>
              <ImagePreview
                file={f}
                onOpen={() => openFile(files, files.indexOf(f))}
              />
            </Suspense>
          ))}
        </ul>
      )}
    </>
  );
}

/** A file that isn't an image: a click shows text in the viewer, opens a PDF in a new tab, or downloads. */
function FileChip({
  f,
  onOpen,
}: {
  f: FileRef;
  onOpen: () => void;
}) {
  const kind = fileKind(f);
  const href = downloadUrl(
    f.id,
  );
  const Icon = FILE_ICON[kind];
  const what = kind === 'pdf' ? 'Open in a new tab' : kind === 'other' ? 'Download' : 'Open';
  // Named by what it shows, after the action, so the name starts as the visible text does (WCAG 2.5.3, Label in Name).
  const body = (
    <>
      <Icon size={18} aria-hidden className={cx('shrink-0', kind === 'pdf' ? 'text-danger' : 'text-muted')} />
      <span className="min-w-0">
        <span className="sr-only">{what}: </span>
        <span className="block truncate font-medium">{f.name}</span>
        <span className="block text-xs text-muted">{fileSize(f.size)}</span>
      </span>
    </>
  );
  const chip = 'flex w-full min-w-0 items-center gap-2.5 rounded-lg py-1.5 pr-10 pl-2.5 text-left';
  return (
    <li className="group/file relative max-w-72 min-w-0 rounded-lg border border-line bg-canvas hover:border-faint hover:bg-hover/50">
      {kind === 'other' ? (
        <a href={href} download={f.name} className={chip}>
          {body}
        </a>
      ) : (
        <button type="button" onClick={() =>
            kind === 'pdf'
              ? openPdf(
                  f.id,
                )
              : onOpen()
          } className={chip}>
          {body}
        </button>
      )}
      <Tip label={`Download ${f.name}`}>
        <a href={href} download={f.name} aria-label={`Download ${f.name}`} className="absolute top-1/2 right-1.5 grid size-7 -translate-y-1/2 place-items-center rounded-lg text-muted opacity-0 group-hover/file:opacity-100 hover:bg-selected hover:text-fg focus-visible:opacity-100 pointer-coarse:opacity-100">
          <Download size={16} aria-hidden />
        </a>
      </Tip>
    </li>
  );
}

