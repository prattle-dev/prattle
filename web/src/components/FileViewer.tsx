import * as RD from '@radix-ui/react-dialog';
import { ChevronLeft, ChevronRight, Download, ExternalLink, File, FileText, TextWrap, X } from 'lucide-react';
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useFileView } from '../api/queries.ts';
import type { FileRef, FileView } from '../api/types.ts';
import { downloadUrl } from '../lib/files.ts';
import { cx, fileSize } from '../lib/format.ts';
import { TOKEN_CLASS, highlight, isLog } from '../lib/highlight.ts';
import { Button, IconButton, Skeleton, Tip, focusFirstField } from './ui.tsx';

/** Lines rendered at once; a longer file shows the rest on request, so a 1 MB log opens quickly. */
const FIRST = 3000;

/**
 * Slack's file viewer: images shown whole, text, code, logs, diffs, Markdown and JSON with line numbers
 * and colors (always as text), PDFs and other files offered to open or download. ← and → step through
 * the message's files; Esc closes.
 */
export default function FileViewer({ files, id, onSelect, onClose }: { files: FileRef[]; id: number; onSelect: (id: number) => void; onClose: () => void }) {
  const view = useFileView(
    id,
  );
  const at = files.findIndex((f) => f.id === id);
  const ref = files[at];
  const name = view.data?.name ?? ref?.name ?? 'File';
  const [wrap, setWrap] = useState(false);
  const step = (by: number) => {
    const next = files[at + by];
    if (next) onSelect(next.id);
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey || (e.target as HTMLElement).tagName === 'INPUT') return;
      if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
        e.preventDefault();
        step(e.key === 'ArrowLeft' ? -1 : 1);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  return (
    <RD.Root open onOpenChange={(open) => !open && onClose()}>
      <RD.Portal>
        <div className="fixed inset-0 z-40 bg-backdrop animate-in" aria-hidden />
        <RD.Content aria-describedby={undefined} onOpenAutoFocus={focusFirstField} className="dialog fixed inset-0 z-50 flex flex-col bg-raised outline-none animate-pop sm:inset-4 sm:rounded-xl sm:border sm:border-fg/10 sm:shadow-2xl lg:inset-x-[max(1rem,calc((100vw-1200px)/2))] dark:sm:border-fg/14">
          <header className="flex h-14 shrink-0 items-center gap-2 border-b border-line pr-2 pl-4">
            <div className="min-w-0 flex-1">
              <RD.Title className="truncate font-semibold">{name}</RD.Title>
              <p className="truncate text-xs text-muted">
                {[view.data ? fileSize(view.data.size) : ref && fileSize(ref.size), view.data?.language, files.length > 1 && `${at + 1} of ${files.length}`].filter(Boolean).join(' · ')}
              </p>
            </div>
            {files.length > 1 && (
              <>
                <IconButton icon={ChevronLeft} label="Previous file" keys="←" disabled={at <= 0} onClick={() => step(-1)} className="disabled:opacity-40" />
                <IconButton icon={ChevronRight} label="Next file" keys="→" disabled={at >= files.length - 1} onClick={() => step(1)} className="disabled:opacity-40" />
                <span className="mx-1 h-5 w-px bg-line" aria-hidden />
              </>
            )}
            {view.data?.kind === 'text' && <IconButton icon={TextWrap} label={wrap ? 'Don’t wrap lines' : 'Wrap lines'} aria-pressed={wrap} onClick={() => setWrap(!wrap)} className={cx(wrap && 'bg-fg/12 text-fg')} />}
            {view.data?.url && (
              <Tip label="Open in a new tab">
                <a href={view.data.url} target="_blank" rel="noopener noreferrer" aria-label="Open in a new tab" className="inline-grid size-8 place-items-center rounded-lg text-muted hover:bg-fg/8 hover:text-fg">
                  <ExternalLink size={16} aria-hidden />
                </a>
              </Tip>
            )}
            <Tip label="Download">
              <a href={downloadUrl(id)} download={name} aria-label={`Download ${name}`} className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-btn shadow-[inset_0_0_0_1px_var(--btn-ring)] px-2.5 text-sm font-medium hover:bg-btn-hover max-sm:w-8 max-sm:justify-center max-sm:px-0">
                <Download size={16} aria-hidden />
                <span className="max-sm:hidden">Download</span>
              </a>
            </Tip>
            <RD.Close asChild>
              <IconButton icon={X} label="Close" keys="Esc" />
            </RD.Close>
          </header>
          <div className="min-h-0 flex-1 overflow-auto bg-canvas sm:rounded-b-xl">
            {view.isPending ? (
              <Loading />
            ) : view.isError ? (
              <Panel icon={File} title="This file can’t be shown" detail={view.error.message} id={id} name={name} />
            ) : (
              <Body view={view.data} id={id} wrap={wrap} />
            )}
          </div>
        </RD.Content>
      </RD.Portal>
    </RD.Root>
  );
}

function Loading() {
  return (
    <div className="space-y-2.5 p-5" aria-busy="true" aria-label="Loading the file">
      {['w-3/4', 'w-1/2', 'w-5/6', 'w-2/5', 'w-2/3', 'w-4/5', 'w-1/3', 'w-3/5'].map((w, i) => (
        <div key={i} className="flex gap-4">
          <Skeleton className="h-3.5 w-6" />
          <Skeleton className={`h-3.5 ${w}`} />
        </div>
      ))}
    </div>
  );
}

function Body({ view, id, wrap }: { view: FileView; id: number; wrap: boolean }) {
  if (view.kind === 'image' && view.url) return <ImageView url={view.url} name={view.name} />;
  if (view.kind === 'text' && view.text !== null) return <TextView view={view} text={view.text} wrap={wrap} />;
  if (view.kind === 'pdf' && view.url) {
    return (
      <Panel icon={FileText} title="PDFs open in a new tab" detail={`${view.name}, ${fileSize(view.size)}`} id={id} name={view.name}>
        <a href={view.url} target="_blank" rel="noopener noreferrer" className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-accent px-3 text-sm font-medium text-white hover:bg-accent-hover">
          <ExternalLink size={16} aria-hidden />
          Open PDF
        </a>
      </Panel>
    );
  }
  return <Panel icon={File} title="No preview for this kind of file" detail={`${view.name}, ${fileSize(view.size)}`} id={id} name={view.name} />;
}

function Panel({ icon: Icon, title, detail, id, name, children }: { icon: typeof File; title: string; detail: string; id: number; name: string; children?: ReactNode }) {
  return (
    <div className="grid h-full place-items-center p-6">
      <div className="flex max-w-sm flex-col items-center text-center">
        <Icon size={32} strokeWidth={1.5} aria-hidden className="text-muted" />
        <h2 className="mt-4 font-semibold">{title}</h2>
        <p className="mt-1 text-muted wrap-anywhere">{detail}</p>
        <div className="mt-5 flex gap-2">
          {children}
          <a href={downloadUrl(id)} download={name} className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-btn shadow-[inset_0_0_0_1px_var(--btn-ring)] px-3 text-sm font-medium hover:bg-btn-hover">
            <Download size={16} aria-hidden />
            Download
          </a>
        </div>
      </div>
    </div>
  );
}

/** The whole image, fitted to the window; a click shows it at full size. */
function ImageView({ url, name }: { url: string; name: string }) {
  const [full, setFull] = useState(false);
  const [failed, setFailed] = useState(false);
  if (failed) return <p className="p-6 text-center text-muted">The image didn’t load. Close and open the file again, or download it.</p>;
  return (
    <div className={cx('flex min-h-full p-4 sm:p-6', full ? 'items-start justify-start' : 'items-center justify-center')}>
      <button type="button" onClick={() => setFull(!full)} aria-label={full ? 'Fit to window' : 'Show at full size'} className={cx('rounded-md', full ? 'cursor-zoom-out' : 'cursor-zoom-in')}>
        <img src={url} alt={name} onError={() => setFailed(true)} className={cx('rounded-md shadow-sm ring-1 ring-line', full ? 'max-w-none' : 'max-h-[calc(100dvh-140px)] max-w-full object-contain')} />
      </button>
    </div>
  );
}

function TextView({ view, text, wrap }: { view: FileView; text: string; wrap: boolean }) {
  const [all, setAll] = useState(false);
  const rows = useMemo(() => highlight(text, view.language, view.name), [view]);
  // A file's last newline doesn't start a line of its own.
  const total = rows.length > 1 && /\n$/.test(text) ? rows.length - 1 : rows.length;
  // Logs open at their end, where the error usually is: the last lines when there are too many to show.
  const log = isLog(text, view.name);
  const count = all ? total : Math.min(total, FIRST);
  const from = log && !all ? total - count : 0;
  const gap = view.gap;
  // Wide enough for the last line's number, plus the padding.
  const gutter = `calc(${String(gap ? gap.line : total).length}ch + 2rem)`;
  const top = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const scroller = top.current?.parentElement;
    if (log && scroller) scroller.scrollTop = scroller.scrollHeight;
  }, [log, view]);
  const more = count < total && (
    <div className={cx('sticky left-0 px-4 font-sans', from ? 'pb-3' : 'pt-3')}>
      <Button onClick={() => setAll(true)}>Show all {total.toLocaleString()} lines</Button>
    </div>
  );
  return (
    <div ref={top} className="min-w-fit py-3 font-mono text-[13px] leading-5">
      {view.truncated && (
        <p className="sticky left-0 mx-4 mb-3 rounded-md bg-warn-chip px-3 py-2 font-sans text-sm text-warn">
          Only part of this {fileSize(view.size)} file is shown. Download it for the rest.
        </p>
      )}
      {from > 0 && more}
      <ol aria-label={view.name}>
        {rows.slice(from, from + count).map((tokens, at) => {
          const i = from + at;
          if (gap && i === gap.line - 1) {
            return (
              <li key={i} className="sticky left-0 my-1 flex items-center gap-3 border-y border-dashed border-line bg-hover/60 px-4 py-1 font-sans text-xs text-muted">
                <span>… {fileSize(gap.bytes)} not shown …</span>
              </li>
            );
          }
          const tone = tokens[0]?.[0];
          return (
            <li key={i} className={cx('flex pr-6', tone === 'add' && 'bg-ok-tint', tone === 'del' && 'bg-danger-tint', tone === 'hunk' && 'bg-agent-tint')}>
              <span aria-hidden className={cx('sticky left-0 shrink-0 pr-4 pl-4 text-right text-faint select-none', tone === 'add' ? 'bg-ok-tint' : tone === 'del' ? 'bg-danger-tint' : 'bg-canvas')} style={{ width: gutter }}>
                {gap && i >= gap.line ? '' : i + 1}
              </span>
              <code className={cx('min-w-0', wrap ? 'whitespace-pre-wrap wrap-anywhere' : 'whitespace-pre')}>
                {tokens.length ? tokens.map(([kind, text], j) => (kind ? <span key={j} className={TOKEN_CLASS[kind]}>{text}</span> : text)) : '\u200b'}
              </code>
            </li>
          );
        })}
      </ol>
      {from === 0 && more}
    </div>
  );
}
