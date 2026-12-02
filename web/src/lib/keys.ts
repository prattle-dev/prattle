/** The command key as this computer labels it. */
export const MOD = /Mac|iPhone|iPad/.test(navigator.platform) ? '⌘' : 'Ctrl';
export const ALT = MOD === '⌘' ? '⌥' : 'Alt';

/** Typing in a field, where single-letter shortcuts must not fire. */
export const typing = (target: EventTarget | null) => {
  const el = target as HTMLElement | null;
  return !!el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName));
};

/** A dialog, menu or popover is open, and owns the keyboard. */
export const overlayOpen = () => !!document.querySelector('[role=dialog][data-state=open], [role=menu][data-state=open]');

/** Moves keyboard focus to the next or previous message in `scope`, the list the focus is in. */
export function stepMessage(scope: ParentNode, by: 1 | -1) {
  const list = [...scope.querySelectorAll<HTMLElement>('article[data-msg]')];
  if (!list.length) return;
  const at = list.findIndex((a) => a.contains(document.activeElement));
  const next = list[at < 0 ? (by > 0 ? 0 : list.length - 1) : Math.min(list.length - 1, Math.max(0, at + by))];
  next?.focus({ preventScroll: true });
  next?.scrollIntoView({ block: 'nearest' });
}
