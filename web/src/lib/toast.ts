import { useSyncExternalStore } from 'react';

export interface Toast {
  id: number;
  title: string;
  description?: string;
  tone?: 'default' | 'error';
  /** A reversible action's undo, or another one-click follow-up. */
  action?: { label: string; run: () => void };
}

let toasts: Toast[] = [];
let next = 1;
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((l) => l());

/** Shows a toast at the bottom of the page for 5 seconds, or 8 with an action. */
export function toast(t: Omit<Toast, 'id'>) {
  // One at a time per title: repeating an action replaces its toast instead of stacking.
  toasts = [...toasts.filter((x) => x.title !== t.title).slice(-2), { ...t, id: next++ }];
  emit();
}

export function dismiss(id: number) {
  toasts = toasts.filter((t) => t.id !== id);
  emit();
}

export const useToasts = () =>
  useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => toasts,
  );

/** Puts text on the clipboard. A page on plain http, other than localhost, has no Clipboard API, so there it copies a
 * selection, beside the focused element: an open dialog keeps focus inside it. */
export function writeClipboard(text: string): Promise<void> {
  if (navigator.clipboard) return navigator.clipboard.writeText(text);
  const was = document.activeElement as HTMLElement | null;
  const area = document.createElement('textarea');
  area.value = text;
  area.readOnly = true;
  area.style.cssText = 'position:fixed;top:0;left:0;opacity:0';
  (was && was !== document.body && was.parentElement ? was.parentElement : document.body).append(area);
  area.select();
  const ok = document.execCommand('copy');
  area.remove();
  was?.focus();
  return ok ? Promise.resolve() : Promise.reject(new Error('The browser didn’t copy.'));
}

/** Copies text and says so in a toast. */
export function copy(text: string, title: string) {
  void writeClipboard(text).then(
    () => toast({ title }),
    () => toast({ tone: 'error', title: 'Couldn’t copy', description: 'Select the text and copy it instead.' }),
  );
}
