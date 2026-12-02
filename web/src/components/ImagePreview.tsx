import { Download, FileImage } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { useFileView } from '../api/queries.ts';
import type { FileRef } from '../api/types.ts';
import { downloadUrl } from '../lib/files.ts';
import { cx, fileSize } from '../lib/format.ts';
import { Skeleton, Tip } from './ui.tsx';

/**
 * An image in the message, up to 360 px wide, from the viewer's link once it scrolls near. A link that
 * fails is asked for again once; after that it shows as a file chip.
 */
export function ImagePreview({
  file,
  onOpen,
}: {
  file: FileRef;
  onOpen: () => void;
}) {
  const ref = useRef<HTMLLIElement>(null);
  const [near, setNear] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [tries, setTries] = useState(0);
  useEffect(() => {
    const el = ref.current;
    if (!el || near) return;
    const seen = new IntersectionObserver((e) => e.some((x) => x.isIntersecting) && setNear(true), { rootMargin: '400px 0px' });
    seen.observe(el);
    return () => seen.disconnect();
  }, [near]);
  const view = useFileView(
    near ? file.id : null,
  );
  const url = view.data?.kind === 'image' ? view.data.url : null;
  const broken = view.isError || (view.data && !url) || tries > 1;
  const label = `${file.name}, ${fileSize(file.size)}`;
  return (
    <li ref={ref} className="group/file relative min-w-0">
      <Tip label={label} side="top">
        <button type="button" aria-label={`Open: ${label}`} onClick={onOpen} className="block max-w-[min(360px,100%)] overflow-hidden rounded-lg border border-line bg-canvas text-left hover:border-faint">
          {broken ? (
            <span className="flex min-w-0 items-center gap-2.5 py-1.5 pr-10 pl-2.5">
              <FileImage size={18} aria-hidden className="shrink-0 text-agent" />
              <span className="min-w-0">
                <span className="block truncate font-medium">{file.name}</span>
                <span className="block text-xs text-muted">{fileSize(file.size)}</span>
              </span>
            </span>
          ) : (
            <span className="relative block">
              {!loaded && <Skeleton className="h-40 w-60" />}
              {url && (
                <img
                  key={tries}
                  src={url}
                  alt=""
                  loading="lazy"
                  onLoad={() => setLoaded(true)}
                  onError={() => {
                    setTries((n) => n + 1);
                    if (tries === 0) void view.refetch();
                  }}
                  className={loaded ? 'block h-auto max-h-[360px] w-auto max-w-full' : 'absolute inset-0 size-full opacity-0'}
                />
              )}
            </span>
          )}
        </button>
      </Tip>
      <Tip label={`Download ${file.name}`}>
        <a
          href={downloadUrl(
            file.id,
          )}
          download={file.name}
          aria-label={`Download ${file.name}`}
          className={cx(
            'absolute grid size-7 place-items-center rounded-lg opacity-0 group-hover/file:opacity-100 focus-visible:opacity-100 pointer-coarse:opacity-100',
            broken ? 'top-1/2 right-1.5 -translate-y-1/2 text-muted hover:bg-selected hover:text-fg' : 'top-1.5 right-1.5 bg-canvas/90 text-fg shadow-sm hover:bg-canvas',
          )}
        >
          <Download size={16} aria-hidden />
        </a>
      </Tip>
    </li>
  );
}
