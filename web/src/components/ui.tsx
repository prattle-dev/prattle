import * as RT from '@radix-ui/react-tooltip';
import { Check, CircleAlert, Copy, Ellipsis, LoaderCircle, X, type LucideIcon } from 'lucide-react';
import { cloneElement, Fragment, useEffect, useState, type ButtonHTMLAttributes, type HTMLAttributes, type InputHTMLAttributes, type KeyboardEvent, type ReactElement, type ReactNode, type SyntheticEvent } from 'react';
import type { MenuChoicesProps, MenuItemProps, MenuPickProps, MenuProps } from './menu.tsx';
import { cx } from '../lib/format.ts';
import { dismiss, toast, useToasts, writeClipboard, type Toast } from '../lib/toast.ts';

// After linear.app's buttons: filled, no borders in dark. `danger` is the secondary button with red text, tinting red
// on hover, for a button that opens a confirmation; `danger-solid` is the confirmation's own button.
type Variant = 'primary' | 'secondary' | 'ghost' | 'danger' | 'danger-solid';
const VARIANTS: Record<Variant, string> = {
  primary: 'bg-accent text-white shadow-xs hover:bg-accent-hover',
  secondary: 'bg-btn text-fg shadow-[inset_0_0_0_1px_var(--btn-ring)] hover:bg-btn-hover',
  ghost: 'text-muted hover:bg-fg/8 hover:text-fg active:bg-fg/12',
  danger: 'bg-btn text-danger shadow-[inset_0_0_0_1px_var(--btn-ring)] hover:bg-danger/12 active:bg-danger/18',
  'danger-solid': 'bg-danger-solid text-white shadow-xs hover:bg-danger-solid-hover',
};

/**
 * Where focus goes when a dialog opens: its first field, else the dialog itself. Never the close
 * button, whose tooltip would open and take the first Esc.
 */
export function focusFirstField(e: Event) {
  e.preventDefault();
  const el = e.currentTarget as HTMLElement;
  (el.querySelector<HTMLElement>('[data-autofocus], input:not([type=hidden]):not([readonly]), textarea, select') ?? el).focus();
}

/**
 * A field's value as the browser holds it when its form is sent. AutoFill, a picked suggestion or a late
 * input event can put it there before React's copy catches up, so forms read it here, and their submit
 * buttons aren't disabled by that copy (a first click on a still-disabled button did nothing in WebKit).
 */
export const fieldOf = (form: HTMLFormElement, name: string) => String(new FormData(form).get(name) ?? '');

/** Text inputs: one height, border and focus ring everywhere. */
export const inputClass = 'h-8 rounded-lg border border-line bg-canvas px-2.5 outline-none transition-shadow placeholder:text-faint focus:border-focus focus:ring-3 focus:ring-focus/20 disabled:opacity-60 aria-disabled:opacity-60';

/** A text input with a fixed, dimmer prefix inside its border, so an agent's name reads as one value: alice/claude. Its
 * box takes `className` (height, padding, margin); the rest goes to the input. */
export function PrefixInput({ prefix, className, ...props }: InputHTMLAttributes<HTMLInputElement> & { prefix: string }) {
  return (
    <div className={cx('flex items-center rounded-lg border border-line bg-canvas transition-shadow focus-within:border-focus focus-within:ring-3 focus-within:ring-focus/20', className)}>
      <span className="shrink-0 text-muted">{prefix}</span>
      <input {...props} className="h-full min-w-0 flex-1 bg-transparent outline-none placeholder:text-faint" />
    </div>
  );
}

export const Spinner = ({ className }: { className?: string }) => <LoaderCircle size={16} aria-hidden className={cx('animate-spin', className)} />;

// One set of size classes per button, since two conflicting utilities in one class list resolve by the stylesheet's order.
const SIZES = { sm: 'h-7 px-2 text-xs', md: 'h-8 px-3 text-sm' } as const;
// A 16px icon sits as far from the button's side as from its top: the side padding less the top's (12 − 8, 8 − 6).
const PULL = { sm: '-ml-0.5', md: '-ml-1' } as const;

/** Button's look, for a link that does a button's job. */
export const buttonClass = (variant: Variant = 'secondary', size: keyof typeof SIZES = 'md') =>
  cx('press inline-flex shrink-0 items-center justify-center gap-1.5 rounded-lg font-medium whitespace-nowrap select-none disabled:cursor-default disabled:opacity-50 aria-disabled:cursor-default aria-disabled:opacity-50', SIZES[size], VARIANTS[variant]);

/**
 * What a control gets when the person can't use it, as Primer's inactive controls are: grayed but still a Tab stop with
 * its name, `note` (such as "Only owners can change this") as its description, and pressing it does nothing.
 */
export const inactive = (note: string | undefined) => (note ? { 'aria-disabled': true, 'aria-description': note } : {});

/** An inactive control (`inactive(note)`) with its `note` on hover, focus or a tap; with no note, just the control. */
export const InactiveTip = ({ note, children }: { note: string | undefined; children: ReactElement }) =>
  note ? (
    <Tip label={note} tap>
      {children}
    </Tip>
  ) : (
    children
  );

/**
 * `busy` keeps the label and shows a spinner in place of the icon, so the button doesn't change width. `locked` makes it
 * inactive, saying why on hover, focus or a tap.
 */
export function Button({ variant = 'secondary', size = 'md', icon: Icon, busy, locked, className, children, disabled, onClick, ...props }: ButtonHTMLAttributes<HTMLButtonElement> & { variant?: Variant; size?: keyof typeof SIZES; icon?: LucideIcon; busy?: boolean; locked?: string }) {
  const button = (
    <button
      type="button"
      {...props}
      {...inactive(locked)}
      onClick={locked ? undefined : onClick}
      disabled={!locked && (disabled || busy)}
      aria-busy={busy || undefined}
      className={cx(buttonClass(variant, size), busy && 'disabled:opacity-80', className)}
    >
      {busy ? <Spinner className={PULL[size]} /> : Icon && <Icon size={16} aria-hidden className={PULL[size]} />}
      {children}
    </button>
  );
  return <InactiveTip note={locked}>{button}</InactiveTip>;
}

/** Keys as they're drawn on a keyboard: `⌘ K`. */
export function Kbd({ keys, className }: { keys: string; className?: string }) {
  return (
    <span className={cx('inline-flex items-center gap-0.5', className)}>
      {keys.split(' ').map((k) => (
        <kbd key={k} className="inline-grid h-5 min-w-5 place-items-center rounded bg-transparent px-1 font-sans text-xs leading-none font-medium text-muted ring-1 ring-fg/10 ring-inset">
          {k}
        </kbd>
      ))}
    </span>
  );
}

/**
 * A label, and a shortcut when there is one, shown on hover and keyboard focus. With `tap`, for a trigger that does
 * nothing when pressed, a click or a tap on a touch screen shows it too.
 */
export function Tip({ label, keys, side = 'bottom', tap, children }: { label: ReactNode; keys?: string; side?: 'top' | 'bottom' | 'left' | 'right'; tap?: boolean; children: ReactElement }) {
  const [open, setOpen] = useState(false);
  const press = (e: SyntheticEvent) => {
    // Radix closes a tooltip on a click whose default isn't prevented.
    e.preventDefault();
    setOpen(true);
  };
  return (
    <RT.Root open={tap ? open : undefined} onOpenChange={tap ? setOpen : undefined}>
      <RT.Trigger asChild onClick={tap ? press : undefined}>{children}</RT.Trigger>
      <RT.Portal>
        <RT.Content side={side} sideOffset={6} collisionPadding={8} className={cx('z-[60] flex max-w-72 items-center gap-2 rounded-lg border border-fg/10 bg-raised px-2 text-xs text-fg shadow-lg', keys ? 'py-0.5' : 'py-1')}>
          <span>{label}</span>
          {keys && <Kbd keys={keys} />}
        </RT.Content>
      </RT.Portal>
    </RT.Root>
  );
}

export const TipProvider = ({ children }: { children: ReactNode }) => (
  <RT.Provider delayDuration={400} skipDelayDuration={200}>
    {children}
  </RT.Provider>
);

/** A square icon-only button, 32px or 24px (`sm`); `label` is its accessible name and tooltip. */
export function IconButton({ icon: Icon, label, keys, size = 'md', className, ...props }: ButtonHTMLAttributes<HTMLButtonElement> & { icon: LucideIcon; label: string; keys?: string; size?: 'sm' | 'md' }) {
  return (
    <Tip label={label} keys={keys}>
      <button type="button" aria-label={label} {...props} className={cx('press inline-grid shrink-0 place-items-center rounded-lg text-muted hover:bg-fg/8 hover:text-fg active:bg-fg/12', size === 'sm' ? 'size-6' : 'size-8', className)}>
        <Icon size={size === 'sm' ? 14 : 16} aria-hidden />
      </button>
    </Tip>
  );
}

// Menus load their code (menu.tsx) after the page settles, or on the first press of a menu's button,
// keeping Radix's dropdown menu out of the first page load. Items only render inside an open menu, so
// the code is here by then.
let menus: typeof import('./menu.tsx') | undefined;
let loading: Promise<unknown> | undefined;
export const loadMenus = () =>
  (loading ??= import('./menu.tsx').then(
    (m) => (menus = m),
    (e: unknown) => {
      loading = undefined;
      throw e;
    },
  ));

/** An anchored menu opened by `trigger`, a button. */
export function Menu(props: MenuProps) {
  const [pressed, setPressed] = useState(false);
  if (menus) return <menus.Menu {...props} startOpen={pressed} />;
  const press = (e: SyntheticEvent) => {
    e.preventDefault();
    loadMenus().then(
      () => setPressed(true),
      () => toast({ title: 'The menu didn’t load', description: 'Check your connection, then try again.', tone: 'error' }),
    );
  };
  return cloneElement(props.trigger as ReactElement<HTMLAttributes<HTMLElement>>, {
    'aria-haspopup': 'menu',
    'aria-expanded': false,
    onClick: press,
    onKeyDown: (e: KeyboardEvent) => e.key === 'ArrowDown' && press(e),
  });
}

/**
 * A right-click menu, as Slack's sidebar has, opened at `at` in its row (which is `relative`) once loadMenus is done.
 * `onClose` unmounts it.
 */
export function ContextMenu({ at, onClose, ...props }: Omit<MenuProps, 'trigger' | 'onOpenChange'> & { at: { x: number; y: number }; onClose: () => void }) {
  if (!menus) return null;
  return <menus.Menu {...props} align="start" startOpen onOpenChange={(open) => !open && onClose()} trigger={<span aria-hidden className="pointer-events-none absolute size-0" style={{ left: at.x, top: at.y }} />} />;
}

export const MenuItem = (props: MenuItemProps) => (menus ? <menus.MenuItem {...props} /> : null);
export const MenuSeparator = () => (menus ? <menus.MenuSeparator /> : null);
export const MenuLabel = ({ children }: { children: ReactNode }) => (menus ? <menus.MenuLabel>{children}</menus.MenuLabel> : null);
export const MenuSub = (props: { label: ReactNode; children: ReactNode }) => (menus ? <menus.MenuSub {...props} /> : null);
export const MenuChoices = <T extends string>(props: MenuChoicesProps<T>) => (menus ? <menus.MenuChoices {...props} /> : null);
export const MenuPick = (props: MenuPickProps) => (menus ? <menus.MenuPick {...props} /> : null);

/**
 * A row's ⋯ menu, for actions such as removing it: shown while its row (`group/row`) is hovered or focused, always on touch
 * screens. For someone who can't use them, its items are `locked`, saying why under each.
 */
export function RowMenu({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="opacity-0 group-hover/row:opacity-100 focus-within:opacity-100 has-[[data-state=open]]:opacity-100 pointer-coarse:opacity-100">
      <Menu
        label={label}
        trigger={
          <button type="button" aria-label={label} className="grid size-8 place-items-center rounded-lg text-muted hover:bg-fg/8 hover:text-fg data-[state=open]:bg-fg/8">
            <Ellipsis size={16} aria-hidden />
          </button>
        }
      >
        {children}
      </Menu>
    </div>
  );
}

/** An on/off setting. The label says what's on, so screen readers hear "Invite link, on". `locked`, as for Button. */
export function Switch({ checked, onChange, label, disabled, locked }: { checked: boolean; onChange: (on: boolean) => void; label: string; disabled?: boolean; locked?: string }) {
  const button = (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      {...inactive(locked)}
      disabled={!locked && disabled}
      onClick={locked ? undefined : () => onChange(!checked)}
      className={cx('relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors disabled:opacity-50 aria-disabled:cursor-default aria-disabled:opacity-50', checked ? 'bg-accent' : 'bg-switch-off')}
    >
      <span className={cx('size-4 rounded-full bg-white shadow-sm transition-transform', checked ? 'translate-x-[18px]' : 'translate-x-0.5')} />
    </button>
  );
  return <InactiveTip note={locked}>{button}</InactiveTip>;
}

/**
 * Copies `text`, then shows a check and "Copied" for 2 seconds. "Copied" shares one grid cell with the label, so the
 * button keeps its width. `what` follows the visible label for screen readers, naming the target: "Copy" + "token".
 */
export function CopyButton({ text, what, className, label = 'Copy', size = 'sm' }: { text: string; className?: string; size?: 'sm' | 'md' } & ({ what: string; label?: string } | { label: string; what?: string })) {
  // When the last copy happened, so each copy restarts the 2 seconds.
  const [copied, setCopied] = useState(0);
  useEffect(() => {
    if (!copied) return;
    const t = window.setTimeout(() => setCopied(0), 2000);
    return () => window.clearTimeout(t);
  }, [copied]);
  return (
    <Button variant="secondary" size={size} icon={copied ? Check : Copy} className={className} onClick={() => void writeClipboard(text).then(() => setCopied(Date.now()))}>
      <span aria-live="polite" className="grid text-center *:[grid-area:1/1]">
        <span className={cx(!!copied && 'invisible')}>
          {label}
          {what && <span className="sr-only"> {what}</span>}
        </span>
        <span className={cx(!copied && 'invisible')}>Copied</span>
      </span>
    </Button>
  );
}

/** One of a few options, side by side on one track. */
export function Choice<T extends string>({ label, options, value, choose }: { label: string; options: readonly (readonly [T, string])[]; value: T; choose: (value: T) => void }) {
  return (
    <div role="radiogroup" aria-label={label} className="flex shrink-0 rounded-lg border border-line bg-sidebar p-0.5 text-xs">
      {options.map(([v, name]) => (
        <button key={v} type="button" role="radio" aria-checked={value === v} onClick={() => choose(v)} className={cx('h-6 rounded-md px-2.5 font-medium whitespace-nowrap', value === v ? 'bg-raised text-fg shadow-xs' : 'text-muted hover:text-fg')}>
          {name}
        </button>
      ))}
    </div>
  );
}

/** Copyable setup text: tinted, not boxed, since it sits inside dialogs. `label` names it, and its copy button. `words`
 * wraps it only at spaces and after slashes: each word, and each part of an address up to its slash, breaks only when
 * it's wider than the whole line. */
export function Snippet({ text, label, words }: { text: string; label: string; words?: boolean }) {
  return (
    <div className="relative">
      <pre aria-label={label} className="max-h-72 overflow-auto rounded-lg bg-code p-3 pr-24 font-mono text-[13px] leading-relaxed whitespace-pre-wrap wrap-anywhere">
        {words
          ? text.split(/(\s+)/).map((word, i) =>
              /^\s*$/.test(word)
                ? word
                : word.split(/(?<=\/)(?!\/)/).map((part, j) => (
                    <Fragment key={`${i}.${j}`}>
                      {j > 0 && <wbr />}
                      <span className="inline-block max-w-full">{part}</span>
                    </Fragment>
                  )),
            )
          : text}
      </pre>
      <CopyButton text={text} what={label} className="absolute top-2 right-2" />
    </div>
  );
}

/** A one-line value with a copy button, such as a link. `children` are more buttons after Copy, which go under the field with
 * it when the row is too narrow for the field to show much of the value. */
export function CopyField({ value, label, children }: { value: string; label: string; children?: ReactNode }) {
  const copy = <CopyButton text={value} size="md" label="Copy link" />;
  const more = children != null;
  return (
    <div className={cx('flex items-center gap-2', more && 'flex-wrap')}>
      <input readOnly aria-label={label} value={value} onFocus={(e) => e.currentTarget.select()} className={cx(inputClass, 'fade-end flex-1 bg-code pr-6 font-mono text-[13px] focus:mask-none', more ? 'min-w-48' : 'min-w-0')} />
      {more ? (
        <div className="flex items-center gap-2">
          {copy}
          {children}
        </div>
      ) : (
        copy
      )}
    </div>
  );
}

/** A state as a pill, after linear.app's labels: a ring, with the state's color only on its icon, or a dot without one. */
export const Chip = ({ tone = 'none', icon: Icon, small, className, children }: { tone?: 'ok' | 'warn' | 'none'; icon?: LucideIcon; small?: boolean; className?: string; children: ReactNode }) => (
  <span className={cx('inline-flex shrink-0 items-center rounded-full font-medium whitespace-nowrap ring-1 ring-line ring-inset', small ? 'gap-1 px-1.5 text-xs leading-4' : 'gap-1.5 px-2 py-px text-xs', tone === 'none' ? 'text-muted' : 'text-fg', className)}>
    {Icon ? <Icon size={12} aria-hidden className={tone === 'ok' ? 'text-ok' : tone === 'warn' ? 'text-warn' : undefined} /> : tone !== 'none' && <span aria-hidden className={cx('size-1.5 rounded-full', tone === 'ok' ? 'bg-ok' : 'bg-warn')} />}
    {children}
  </span>
);

/** How many things wait on an owner, such as people waiting to join: a count in the accent's color, as Slack and Figma badge what needs an admin. */
export const Due = ({ n, what }: { n: number; what: string }) => (
  <span className="min-w-[18px] shrink-0 rounded-full bg-accent px-1.5 text-center text-xs leading-[18px] font-semibold text-white tabular-nums">
    {n > 99 ? '99+' : n}
    <span className="sr-only"> {what}</span>
  </span>
);

export const ErrorText = ({ error }: { error: unknown }) =>
  error ? (
    <p role="alert" className="mt-2 flex items-start gap-1.5 text-danger">
      <CircleAlert size={16} aria-hidden className="mt-0.5 shrink-0" />
      {error instanceof Error ? error.message : String(error)}
    </p>
  ) : null;

/** A gray shape the size of what's loading, so nothing moves when it arrives. */
export const Skeleton = ({ className }: { className?: string }) => <span aria-hidden className={cx('block animate-pulse rounded bg-hover', className)} />;

/** A message-shaped placeholder: avatar, name and two lines. */
export function MessageSkeleton({ lines = 2 }: { lines?: number }) {
  return (
    <div className="grid grid-cols-[32px_minmax(0,1fr)] gap-x-3 px-5 py-2.5">
      <Skeleton className="size-8 rounded-full" />
      <div className="space-y-2 pt-0.5">
        <Skeleton className="h-3.5 w-40" />
        {Array.from({ length: lines }, (_, i) => (
          <Skeleton key={i} className={cx('h-3.5', i === lines - 1 ? 'w-2/3' : 'w-full')} />
        ))}
      </div>
    </div>
  );
}

function ToastItem({ t }: { t: Toast }) {
  const [paused, setPaused] = useState(false);
  useEffect(() => {
    if (paused) return;
    const timer = window.setTimeout(() => dismiss(t.id), t.action ? 8000 : 5000);
    return () => window.clearTimeout(timer);
  }, [t, paused]);
  return (
    <li
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      onFocus={() => setPaused(true)}
      onBlur={() => setPaused(false)}
      className="pointer-events-auto flex w-full items-center gap-3 rounded-xl border border-fg/10 bg-raised py-2.5 pr-2 pl-3.5 shadow-lg animate-toast sm:w-[360px]"
    >
      {/* The icon sits on the title's line, so a toast with a description keeps it beside the title. */}
      <div className="flex min-w-0 flex-1 gap-3">
        {t.tone === 'error' ? <CircleAlert size={16} aria-hidden className="mt-0.5 shrink-0 text-danger" /> : <Check size={16} aria-hidden className="mt-0.5 shrink-0 text-ok" />}
        <div className="min-w-0 flex-1">
          <p className="font-medium">{t.title}</p>
          {t.description && <p className="mt-0.5 text-muted">{t.description}</p>}
        </div>
      </div>
      {t.action && (
        <Button
          variant="secondary"
          size="sm"
          onClick={() => {
            t.action?.run();
            dismiss(t.id);
          }}
        >
          {t.action.label}
        </Button>
      )}
      <button type="button" aria-label="Dismiss" onClick={() => dismiss(t.id)} className="grid size-7 shrink-0 place-items-center rounded-lg text-muted hover:bg-fg/8 hover:text-fg">
        <X size={14} aria-hidden />
      </button>
    </li>
  );
}

/** Bottom right on wide screens, bottom center on phones; read out politely. */
export function Toaster() {
  const toasts = useToasts();
  return (
    <ol aria-live="polite" aria-label="Notifications" className="pointer-events-none fixed inset-x-3 bottom-3 z-[70] flex flex-col items-end gap-2 sm:inset-x-auto sm:right-4 sm:bottom-4">
      {toasts.map((t) => (
        <ToastItem key={t.id} t={t} />
      ))}
    </ol>
  );
}
