// The anchored menus' code (Radix's dropdown menu), loaded after the page settles or on the first
// press of a menu's button: ui.tsx's Menu and its items render these once it's here.
import * as DM from '@radix-ui/react-dropdown-menu';
import { Check, ChevronRight, type LucideIcon } from 'lucide-react';
import { useEffect, useRef, useState, type ReactElement, type ReactNode, type RefObject } from 'react';
import { cx } from '../lib/format.ts';
import { Kbd } from './ui.tsx';

export interface MenuProps {
  trigger: ReactElement;
  children: ReactNode;
  align?: 'start' | 'end';
  label?: string;
  /** Where focus goes when it closes, in place of its button: a sidebar row's link, whose button isn't a Tab stop. */
  returnFocus?: () => HTMLElement | null;
  /** A little wider than its button and right against it, as Linear's account menu is, so it covers what's under it. */
  matchTrigger?: boolean;
  onOpenChange?: (open: boolean) => void;
}

/** Not modal, so it doesn't lock page scrolling (which also needs an injected <style>). `startOpen`: pressed before this loaded. */
export function Menu({ trigger, children, align = 'end', label, returnFocus, matchTrigger, onOpenChange, startOpen }: MenuProps & { startOpen: boolean }) {
  const [open, setOpen] = useState(startOpen);
  return (
    <DM.Root
      modal={false}
      open={open}
      onOpenChange={(o) => {
        setOpen(o);
        onOpenChange?.(o);
      }}
    >
      <DM.Trigger asChild>{trigger}</DM.Trigger>
      <DM.Portal>
        <DM.Content
          aria-label={label}
          align={align}
          alignOffset={matchTrigger ? -4 : 0}
          sideOffset={matchTrigger ? 0 : 4}
          collisionPadding={8}
          onCloseAutoFocus={(e) => {
            const el = returnFocus?.();
            if (!el) return;
            e.preventDefault();
            el.focus();
          }}
          className={cx(contentClass, matchTrigger ? 'min-w-[max(12rem,calc(var(--radix-dropdown-menu-trigger-width)+8px))]' : 'min-w-48')}
        >
          {children}
        </DM.Content>
      </DM.Portal>
    </DM.Root>
  );
}

// A locked item takes a second line, so its height and alignment are its own.
const itemBase = 'flex gap-2 rounded-row px-2 text-sm outline-none select-none';
const itemClass = `${itemBase} h-8 items-center`;
const contentClass = 'z-50 max-h-[var(--radix-dropdown-menu-content-available-height)] overflow-y-auto rounded-xl border border-fg/10 bg-raised p-1 shadow-lg animate-pop';

export interface MenuItemProps {
  /** Left out, the row keeps the icon's space, so its text lines up with the rows that have one. */
  icon?: LucideIcon;
  children: ReactNode;
  onSelect: () => void;
  danger?: boolean;
  keys?: string;
  /** At the row's end, as `keys` is. */
  end?: ReactNode;
  /** Text only, with no icon's space, for a menu with no icons, as Linear's account menu is. */
  plain?: boolean;
  /**
   * Shown but inactive, with why under it, as Primer's menus show an item someone can't use: a menu has no room for
   * tooltips. It stays reachable with the arrow keys and selecting it does nothing.
   */
  locked?: string;
}

export function MenuItem({ icon: Icon, children, onSelect, danger, keys, end, plain, locked }: MenuItemProps) {
  return (
    <DM.Item
      aria-disabled={locked ? true : undefined}
      onSelect={locked ? (e) => e.preventDefault() : onSelect}
      className={locked ? cx(itemBase, 'min-h-8 cursor-default items-start py-1.5 data-highlighted:bg-fg/8') : cx(itemClass, danger ? 'text-danger data-highlighted:bg-danger/12' : 'data-highlighted:bg-fg/8')}
    >
      {Icon ? <Icon size={16} aria-hidden className={cx(locked && 'mt-0.5 opacity-50', !danger && 'text-muted', danger && locked && 'text-danger')} /> : !plain && <span aria-hidden className="size-4 shrink-0" />}
      <span className="flex-1">
        <span className={cx(locked && 'opacity-50', danger && locked && 'text-danger')}>{children}</span>
        {locked && <span className="block text-xs text-muted">{locked}</span>}
      </span>
      {keys && <Kbd keys={keys} className="ml-4" />}
      {end}
    </DM.Item>
  );
}

export const MenuSeparator = () => <DM.Separator className="-mx-1 my-1 h-px bg-line" />;

/** A small gray heading over a menu's group, such as the signed-in address. */
export const MenuLabel = ({ children }: { children: ReactNode }) => <DM.Label className="truncate px-2 pt-1.5 pb-1 text-xs text-muted">{children}</DM.Label>;

type Point = [number, number];
const cross = (o: Point, a: Point, b: Point) => (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);

/** The smallest convex shape around `points`, its corners in one turning direction (Andrew's monotone chain). */
function hull(points: Point[]) {
  const sorted = [...points].sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const half = (list: Point[]) => {
    const out: Point[] = [];
    for (const p of list) {
      while (out.length > 1 && cross(out.at(-2)!, out.at(-1)!, p) <= 0) out.pop();
      out.push(p);
    }
    out.pop();
    return out;
  };
  return [...half(sorted), ...half(sorted.reverse())];
}

const HOVER_EVENTS = ['pointerover', 'pointerout', 'pointerenter', 'pointerleave', 'pointermove', 'mouseover', 'mouseout', 'mouseenter', 'mouseleave', 'mousemove'];

/**
 * While `popup` is open, a pointer heading for it doesn't switch what it crosses on the way: inside the shape joining
 * the pointer's last position to the popup's four corners, redrawn on every move, the crossed rows get no hover events.
 * Turning away leaves the shape at once, and resting 50ms ends the trip and lets the row under the pointer respond, as
 * Ariakit's hover cards do.
 */
function useSafePolygon(popup: RefObject<HTMLElement | null>, open: boolean) {
  useEffect(() => {
    if (!open) return;
    let last: Point | null = null;
    let rest = 0;
    const onEvent = (e: Event) => {
      const m = e as PointerEvent;
      if (!e.isTrusted || (m.pointerType && m.pointerType !== 'mouse')) return;
      const el = popup.current;
      if (!el || el.contains(e.target as Node)) {
        if (e.type === 'pointermove') {
          last = null;
          window.clearTimeout(rest);
        }
        return;
      }
      const at: Point = [m.clientX, m.clientY];
      const r = el.getBoundingClientRect();
      const shape = last && hull([last, [r.left, r.top], [r.right, r.top], [r.right, r.bottom], [r.left, r.bottom]]);
      const heading = !!shape && shape.every((a, i) => cross(a, shape[(i + 1) % shape.length]!, at) >= 0);
      if (e.type === 'pointermove') {
        last = at;
        window.clearTimeout(rest);
        if (heading)
          rest = window.setTimeout(() => {
            last = null;
            document.elementFromPoint(at[0], at[1])?.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, composed: true, clientX: at[0], clientY: at[1], pointerType: 'mouse', isPrimary: true }));
          }, 50);
      }
      if (heading) e.stopPropagation();
    };
    for (const type of HOVER_EVENTS) window.addEventListener(type, onEvent, true);
    return () => {
      window.clearTimeout(rest);
      for (const type of HOVER_EVENTS) window.removeEventListener(type, onEvent, true);
    };
  }, [popup, open]);
}

/** A row that opens a menu beside it, such as Switch workspace. */
export function MenuSub({ label, children }: { label: ReactNode; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const content = useRef<HTMLDivElement>(null);
  useSafePolygon(content, open);
  return (
    <DM.Sub open={open} onOpenChange={setOpen}>
      {/* Radix's own grace area, drawn once as the pointer leaves and dropped after 300ms, would leave the row under a
          resting pointer dead; useSafePolygon replaces it while the submenu is open. */}
      <DM.SubTrigger onPointerLeave={(e) => open && e.preventDefault()} className={cx(itemClass, 'data-highlighted:bg-fg/8 data-[state=open]:bg-fg/8')}>
        <span className="flex-1">{label}</span>
        <ChevronRight size={16} aria-hidden className="text-muted" />
      </DM.SubTrigger>
      <DM.Portal>
        <DM.SubContent ref={content} sideOffset={6} alignOffset={-5} collisionPadding={8} className={cx(contentClass, 'min-w-60')}>
          {children}
        </DM.SubContent>
      </DM.Portal>
    </DM.Sub>
  );
}

export interface MenuPickProps {
  value: string;
  options: { value: string; label: string; disabled?: boolean; end?: ReactNode }[];
  onChange: (value: string) => void;
}

/** MenuChoices laid out as MenuItem rows, with the check in the icon's place, for a menu that has both. */
export function MenuPick({ value, options, onChange }: MenuPickProps) {
  return (
    <DM.RadioGroup value={value} onValueChange={onChange}>
      {options.map((o) => (
        <DM.RadioItem key={o.value} value={o.value} disabled={o.disabled} className={cx(itemClass, 'data-highlighted:bg-fg/8 data-disabled:text-muted')}>
          <span className="size-4 shrink-0">
            <DM.ItemIndicator>
              <Check size={16} aria-hidden />
            </DM.ItemIndicator>
          </span>
          <span className="max-w-56 min-w-0 flex-1 truncate">{o.label}</span>
          {o.end}
        </DM.RadioItem>
      ))}
    </DM.RadioGroup>
  );
}

export interface MenuChoicesProps<T extends string> {
  value: T;
  options: { value: T; label: ReactNode }[];
  onChange: (value: T) => void;
}

export function MenuChoices<T extends string>({ value, options, onChange }: MenuChoicesProps<T>) {
  return (
    <DM.RadioGroup value={value} onValueChange={(v) => onChange(v as T)}>
      {options.map((o) => (
        <DM.RadioItem key={o.value} value={o.value} className={cx(itemClass, 'relative pr-8 pl-7 data-highlighted:bg-fg/8')}>
          <DM.ItemIndicator className="absolute left-2">
            <Check size={16} aria-hidden />
          </DM.ItemIndicator>
          {o.label}
        </DM.RadioItem>
      ))}
    </DM.RadioGroup>
  );
}
