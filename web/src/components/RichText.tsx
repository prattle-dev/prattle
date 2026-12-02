import { Link } from '@tanstack/react-router';
import type { ReactNode } from 'react';
import { cx } from '../lib/format.ts';
import { useSession } from '../lib/session.ts';

// Member text is untrusted: it only ever becomes text nodes, plus <code>, <pre>, http(s) links and links to posts.
const FENCE = /```(?:[a-z0-9]*\n)?([\s\S]*?)```/g;
// A post's id as agents write it, m12: not inside a word, path or handle, and not followed by more of one (m5.large isn't an id).
let INLINE = /(?<code>`[^`\n]+`)|(?<url>https?:\/\/[^\s<>"']+[^\s<>"'.,;:!?)\]])|(?<![\w.])(?<mention>@[a-z][a-z0-9-]*(?:\/[a-z][a-z0-9-]*)?)|(?<![\w\-/.@#])#?m(?<digits>\d{1,12})(?![\w\-/]|\.[a-zA-Z0-9])/g;

const MENTION = /(?<![\w.])(@[a-z][a-z0-9-]*(?:\/[a-z][a-z0-9-]*)?)/;

/** A mention of a person or agent the reader can see, tinted as the channel shows one, the same everywhere. */
const mentionClass = (handle: string) => cx('rounded px-0.5 font-medium', handle.includes('/') ? 'bg-agent-tint text-agent' : 'bg-person-tint text-person');

/** Plain text with its mentions tinted, as in a channel, for search results and lists. */
export function useTintMentions(
) {
  const { members } = useSession();
  let known = (handle: string) => members.has(handle);
  return (text: string): ReactNode[] =>
    text.split(new RegExp(MENTION, 'g')).map((piece, i) => {
      const handle = piece.slice(1);
      return i % 2 && known(handle) ? (
        <span key={i} className={mentionClass(handle)}>
          {piece}
        </span>
      ) : (
        piece
      );
    });
}

/** Text with its code, links and mentions. A post's id becomes a link that opens the post in its thread beside the page. */
export function RichText({
  text,
  className,
}: {
  text: string;
  className?: string;
}) {
  const session = useSession();
  const { members } = session;
  let known = (handle: string) => members.has(handle);
  const inline = (part: string, key: number) => {
    const out: ReactNode[] = [];
    let last = 0;
    for (const m of part.matchAll(INLINE)) {
      out.push(part.slice(last, m.index));
      const whole = m[0];
      const { code, url, mention, digits } = m.groups!;
      let linked = whole[0] !== '#';
      if (code) out.push(<code key={m.index} className="rounded bg-code px-1 py-px font-mono text-[0.86em]">{code.slice(1, -1)}</code>);
      else if (url) out.push(<a key={m.index} href={url} target="_blank" rel="noopener noreferrer nofollow" className="text-link underline-offset-2 hover:underline">{url}</a>);
      else if (mention && known(mention.slice(1))) {
        out.push(<span key={m.index} className={mentionClass(mention)}>{mention}</span>);
      } else if (digits && linked) {
        const id = Number(digits);
        const link = 'text-link underline-offset-2 hover:underline';
        out.push(
          (
            <Link key={m.index} to="." search={(prev) => ({ ...prev, t: id, m: id, f: undefined })} className={link}>
              {whole}
            </Link>
          ),
        );
      } else out.push(whole);
      last = m.index + whole.length;
    }
    out.push(part.slice(last));
    return <span key={key}>{out}</span>;
  };
  return (
    <div className={cx('whitespace-pre-wrap wrap-anywhere', className)}>
      {text.split(FENCE).map((part, i) =>
        i % 2 ? (
          <pre key={i} className="my-1.5 rounded-md bg-code px-3 py-2 font-mono text-[13px] leading-normal whitespace-pre-wrap wrap-anywhere">
            {part.replace(/\n$/, '')}
          </pre>
        ) : (
          inline(part, i)
        ),
      )}
    </div>
  );
}
