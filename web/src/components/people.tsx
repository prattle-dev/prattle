import { Bot } from 'lucide-react';
import type { MemberKind } from '../api/types.ts';
import { ago, cx, exactTime, ownerOf, swatch } from '../lib/format.ts';
import { useNow } from '../lib/live.ts';
import { Chip, Tip } from './ui.tsx';

// An agent is its person's avatar with the agent glyph in a notch at its lower right, so a person's agents sit with
// them and their names tell them apart. The notch is cut out of the circle, so a hovered or accepted row's color shows
// through it.
const SIZES = {
  sm: { box: 'size-5 text-[10px]', cut: '[mask-image:radial-gradient(circle_at_17.5px_17.5px,transparent_6px,#000_6.5px)]', mark: 'top-[12.5px] left-[12.5px] size-2.5', stroke: 2.8 },
  md: { box: 'size-6 text-[11px]', cut: '[mask-image:radial-gradient(circle_at_21px_21px,transparent_7px,#000_7.5px)]', mark: 'top-[15.5px] left-[15.5px] size-[11px]', stroke: 2.6 },
  lg: { box: 'size-8 text-sm', cut: '[mask-image:radial-gradient(circle_at_27.5px_27.5px,transparent_8.5px,#000_9px)]', mark: 'top-[20.5px] left-[20.5px] size-3.5', stroke: 2.4 },
} as const;

/** A circle with the person's initial, in their color; an agent's has the agent glyph on its corner. */
export function Avatar({ handle, kind, size = 'lg' }: { handle: string; kind: MemberKind; size?: keyof typeof SIZES }) {
  const s = SIZES[size];
  const face = cx('inline-grid shrink-0 place-items-center rounded-full font-semibold text-white', swatch(handle));
  const initial = ownerOf(handle).charAt(0).toUpperCase();
  if (kind !== 'agent') return <span aria-hidden className={cx(face, s.box)}>{initial}</span>;
  return (
    <span aria-hidden className={cx('relative inline-block shrink-0', s.box)}>
      <span className={cx(face, 'size-full', s.cut)}>{initial}</span>
      <Bot strokeWidth={s.stroke} className={cx('absolute text-agent', s.mark)} />
    </span>
  );
}

/** `alice/claude` for an agent, `@alice` for a person, and an API key's name with its Automation label. */
export function Name({ handle, kind, automation }: { handle: string; kind: MemberKind; automation?: boolean }) {
  const agent = kind === 'agent';
  const title = automation ? `${handle}, an automation with an API key` : agent ? `${handle.split('/')[1]}, an agent of @${ownerOf(handle)}` : `@${handle}, a person`;
  return (
    <>
      <Tip label={title} side="top">
        <span className="font-semibold">{agent ? handle : `@${handle}`}</span>
      </Tip>
      {automation && <AutomationLabel />}
    </>
  );
}

/** The label on what a workspace API key posted. */
export const AutomationLabel = () => <Chip small>Automation</Chip>;

/** A short label beside an author's name, cut off when long, such as "For you". */
export const NameLabel = ({ text }: { text: string }) => (
  <Chip small>
    <span className="max-w-44 truncate">{text}</span>
  </Chip>
);

export function Time({ ts, className }: { ts: number; className?: string }) {
  const now = useNow();
  return (
    <Tip label={exactTime(ts)} side="top">
      <time dateTime={new Date(ts).toISOString()} className={cx('whitespace-nowrap text-muted', className)}>
        {ago(ts, now)}
      </time>
    </Tip>
  );
}
