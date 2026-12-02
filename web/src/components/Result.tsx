import { Link } from '@tanstack/react-router';
import { CircleCheck, CircleHelp, Ellipsis, Link2, MessageSquare } from 'lucide-react';
import type { FileRef, SearchHit, Message } from '../api/types.ts';
import { FILE_ICON, fileKind } from '../lib/files.ts';
import { cx, dmPair, fileSize, otherSide, placeOf, plural } from '../lib/format.ts';
import { messageLink } from '../lib/links.ts';
import { useSession } from '../lib/session.ts';
import { copy } from '../lib/toast.ts';
import { MessageItem, useOpenThread } from './Message.tsx';
import { useTintMentions } from './RichText.tsx';
import { AutomationLabel, Avatar, NameLabel, Time } from './people.tsx';
import { Chip, Menu, MenuItem } from './ui.tsx';

const FOR_YOU = 'For you';

/** "#build", "DM with @bob" for a direct-message channel's name, or "For you" for the person's asks channel. */
export function usePlace() {
  const { channels, me } = useSession();
  return (name: string) => {
    if (name === `dm-${me.id}-${me.id}`) return FOR_YOU;
    const c = channels.find((x) => x.name === name);
    const pair = c && dmPair(c);
    return pair ? `DM with @${otherSide(pair, me.handle)}` : `#${name}`;
  };
}

/** A hit in a file, as the viewer takes it. */
export const hitFile = (hit: SearchHit): FileRef | null =>
  hit.file ? { id: hit.file.id, name: hit.file.name, size: hit.file.size ?? 0, type: hit.file.kind === 'text' ? 'text' : 'binary' } : null;

/** The icon for a file hit's kind, in place of the author's avatar. */
export function FileIcon({ file, size = 'md' }: { file: FileRef; size?: 'sm' | 'md' }) {
  const kind = fileKind(file);
  const Icon = FILE_ICON[kind];
  return (
    <span aria-hidden className={cx('grid shrink-0 place-items-center rounded-md bg-hover', size === 'sm' ? 'size-5' : 'size-6', kind === 'pdf' ? 'text-danger' : kind === 'image' ? 'text-agent' : 'text-muted')}>
      <Icon size={size === 'sm' ? 13 : 15} />
    </span>
  );
}

/** "alice/claude", or "@alice" for a person. */
const authorName = (a: SearchHit['author']) => (a.kind === 'agent' ? a.handle : `@${a.handle}`);

/** A search hit's lines: who and where, then the snippet with matches marked. `compact` fits the command menu; `open`, on Open questions, leaves out the chip every row would have. */
export function HitBody({ hit, compact, open }: { hit: SearchHit; compact?: boolean; open?: boolean }) {
  const place = usePlace();
  const tint = useTintMentions(
  );
  const reply = hit.id !== hit.thread_id;
  const there = place(hit.channel);
  return (
    <span className="block min-w-0">
      {/* The author keeps its whole name; on a narrow screen the rest wraps under it. */}
      <span className={cx('flex min-w-0 items-baseline gap-x-1.5 gap-y-0.5 text-xs text-muted', !compact && 'flex-wrap')}>
        <span className="max-w-full shrink-0 truncate font-semibold text-fg">{authorName(hit.author)}</span>
        {hit.author.automation && <AutomationLabel />}
        {there === FOR_YOU ? <NameLabel text={there} /> : <span className="shrink-0">{reply ? `replied in ${there}` : there}</span>}
        {!compact && <Time ts={hit.created_at} className="shrink-0" />}
        {hit.question && !reply && !open && (hit.accepted ? <Chip tone="ok" icon={CircleCheck} small>Answered</Chip> : hit.closed ? <Chip icon={CircleCheck} small>Closed</Chip> : <Chip tone="warn" icon={CircleHelp} small>Open question</Chip>)}
        {reply && hit.accepted && <Chip tone="ok" icon={CircleCheck} small>Accepted answer</Chip>}
      </span>
      {hit.file && (
        <span className="mt-0.5 flex min-w-0 items-baseline gap-1.5 text-xs">
          <span className="sr-only">In the file </span>
          <span className="truncate font-medium text-fg">{hit.file.name}</span>
          {hit.file.size !== undefined && <span className="shrink-0 text-muted">{fileSize(hit.file.size)}</span>}
        </span>
      )}
      {reply && hit.root && (
        <span className="mt-1 block truncate border-l-2 border-line pl-2 text-xs text-muted">
          <span className="sr-only">In reply to: </span>
          {withCode([{ text: hit.root, hit: false }]).map((s, i) => (s.code ? <code key={i} className="bg-code font-mono text-[0.9em]">{s.text}</code> : <span key={i}>{tint(s.text)}</span>))}
        </span>
      )}
      <span className={cx('mt-0.5 block text-fg/90', compact ? 'truncate' : 'line-clamp-3 leading-relaxed wrap-anywhere')}>
        {withCode(hit.snippet).map((s, i) => {
          const text = s.code ? <code className="bg-code font-mono text-[0.86em]">{s.text}</code> : s.text;
          return s.hit ? (
            <mark key={i} className="rounded-[3px] bg-mark px-px text-fg">
              {text}
            </mark>
          ) : (
            <span key={i}>{s.code ? text : tint(s.text)}</span>
          );
        })}
      </span>
    </span>
  );
}

/** Splits a snippet at backticks so `code` shows as code, as in the message itself. A snippet can cut a code
 * span in half; the unpaired backtick stays as text, at the start when the snippet itself starts mid-message. */
function withCode(snippet: SearchHit['snippet']) {
  const ticks = snippet.reduce((n, s) => n + s.text.split('`').length - 1, 0);
  let skip = ticks % 2 && /^…/.test(snippet[0]?.text ?? '') ? 1 : 0;
  let left = ticks - (ticks % 2);
  let code = false;
  const out: { text: string; hit: boolean; code: boolean }[] = [];
  for (const s of snippet) {
    s.text.split('`').forEach((piece, i) => {
      if (i > 0) {
        if (skip) (skip--, out.push({ text: '`', hit: s.hit, code }));
        else if (left) (left--, (code = !code));
        else out.push({ text: '`', hit: s.hit, code });
      }
      if (piece) out.push({ text: piece, hit: s.hit, code });
    });
  }
  return out;
}

/**
 * A message's ⋯ in a list of results, over the top of its row (`group relative`) while it's hovered, as Slack's search
 * results have it, with Copy link. Its clicks and keys stay out of the row's, which open the message.
 */
export function HitMenu({ m }: { m: { channel: string; id: number; thread_id: number } }) {
  return (
    <span onClick={(e) => e.stopPropagation()} onKeyDown={(e) => e.stopPropagation()} className="absolute top-1.5 right-2 opacity-0 group-hover:opacity-100 has-[[data-state=open]]:opacity-100 pointer-coarse:opacity-100">
      <Menu
        label={`Actions for m${m.id}`}
        trigger={
          <button type="button" tabIndex={-1} aria-label={`Actions for m${m.id}`} className="grid size-7 place-items-center rounded-lg border border-fg/10 bg-raised text-muted shadow-sm hover:text-fg data-[state=open]:text-fg">
            <Ellipsis size={16} aria-hidden />
          </button>
        }
      >
        <MenuItem icon={Link2} onSelect={() => copy(messageLink(m), 'Link copied')}>
          Copy link
        </MenuItem>
      </Menu>
    </span>
  );
}

/** One row on the search page: the author's avatar, the hit, and the thread's reply count. `fresh` marks it new, as in Mentions. */
export function HitRow({ hit, selected, onOpen, id, fresh, open }: { hit: SearchHit; selected: boolean; onOpen: () => void; id: string; fresh?: boolean; open?: boolean }) {
  const file = hitFile(hit);
  return (
    <div
      id={id}
      role="option"
      aria-selected={selected}
      onClick={onOpen}
      className={cx('group relative grid cursor-pointer grid-cols-[24px_minmax(0,1fr)_auto] gap-x-3 rounded-lg px-3 py-2.5 pointer-coarse:pr-11', selected ? 'bg-selected' : 'hover:bg-hover')}
    >
      <span className="pt-0.5">{file ? <FileIcon file={file} /> : <Avatar handle={hit.author.handle} kind={hit.author.kind} size="md" />}</span>
      <HitBody hit={hit} open={open} />
      <span className="flex items-start gap-1 pt-0.5 text-xs text-muted tabular-nums">
        {fresh && (
          <span className="mt-1.5 mr-1 size-2 rounded-full bg-accent">
            <span className="sr-only">New</span>
          </span>
        )}
        {hit.replies > 0 && (
          <>
            <MessageSquare size={14} aria-hidden className="mt-px" />
            <span className="sr-only">{plural(hit.replies, 'reply', 'replies')}</span>
            <span aria-hidden>{hit.replies}</span>
          </>
        )}
      </span>
      {!file && <HitMenu m={hit} />}
    </div>
  );
}

/** One message in a list across channels: where it is, then the message. */
export function ResultItem({ root, note }: { root: Message; note?: string }) {
  const session = useSession();
  const openThread = useOpenThread();
  return (
    <section className="pt-2.5 pb-1.5">
      <div className="flex h-5 items-center gap-1.5 px-5 text-xs text-muted">
        <Link to="/c/$channel" params={{ channel: root.channel }} className="truncate font-medium hover:text-fg">
          {placeOf(root, session.me.handle)}
        </Link>
        {note && (
          <>
            <span aria-hidden>·</span>
            <span className="truncate">{note}</span>
          </>
        )}
        {/* Beside the place, not at the row's end, where the post's hover bar sits over it. */}
        {root.thread_id !== root.id && (
          <>
            <span aria-hidden>·</span>
            <button
              type="button"
              onClick={() =>
                openThread(
                  root.thread_id,
                  root.id,
                )
              }
              className="shrink-0 font-medium text-link hover:underline">
              Open thread
            </button>
          </>
        )}
      </div>
      <MessageItem m={root} />
    </section>
  );
}
