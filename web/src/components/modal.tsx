import * as RD from '@radix-ui/react-dialog';
import { X } from 'lucide-react';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { cx } from '../lib/format.ts';
import { Button, ErrorText, IconButton, focusFirstField } from './ui.tsx';

// Dialogs open only on demand, so Radix's dialog code loads with the dialogs that use it, not with the first page.

// A phone's keyboard shrinks the visual viewport but not `vh`, so dialogs and the command menu take their height from
// the visual viewport (--viewport-h), keeping their fields and buttons above the keyboard, as Ariakit's dialogs do.
const viewport = window.visualViewport;
if (viewport) {
  const fit = () => {
    document.documentElement.style.setProperty('--viewport-h', `${viewport.height}px`);
    // The field that brought the keyboard up stays in view in the shorter dialog.
    const field = document.activeElement;
    if (field?.closest('.dialog')) field.scrollIntoView({ block: 'nearest' });
  };
  fit();
  viewport.addEventListener('resize', fit);
}

// Two widths, after other products' dialogs: 520 px, or 440 px for a question with no fields (styles.css
// .dialog-fit), and 640 px for setup steps.
const WIDTHS = { md: 'dialog-fit w-[min(520px,calc(100vw-24px))]', lg: 'w-[min(640px,calc(100vw-24px))]' } as const;

/**
 * A titled dialog: the title row stays at the top while the rest scrolls, and a footer (DialogFooter) at the bottom.
 * Each gets a line only while something scrolls under it, so a dialog that fits has none.
 */
export function Dialog({ open, onOpenChange, title, description, children, size = 'md', className }: { open: boolean; onOpenChange: (open: boolean) => void; title: ReactNode; description?: ReactNode; children: ReactNode; size?: keyof typeof WIDTHS; className?: string }) {
  // Our dialogs open from state, not a Radix Trigger, so Radix has nowhere to put focus back on close: the
  // control that opened it gets it, as a keyboard user expects.
  const opener = useRef<HTMLElement | null>(null);
  // Radix's portal mounts the content a render after `open`, so the effect waits for the element itself.
  const [el, setEl] = useState<HTMLDivElement | null>(null);
  const body = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!el || !body.current) return;
    const update = () => {
      el.toggleAttribute('data-scrolled', el.scrollTop > 0);
      el.toggleAttribute('data-more', el.scrollTop + el.clientHeight < el.scrollHeight - 1);
    };
    update();
    el.addEventListener('scroll', update, { passive: true });
    const sized = new ResizeObserver(update);
    sized.observe(el);
    sized.observe(body.current);
    return () => {
      el.removeEventListener('scroll', update);
      sized.disconnect();
    };
  }, [el]);
  return (
    <RD.Root open={open} onOpenChange={onOpenChange}>
      <RD.Portal>
        {/* Our own backdrop: Radix's Overlay injects a <style> element, which the server's CSP blocks. */}
        <div className="fixed inset-0 z-40 bg-backdrop animate-in" aria-hidden />
        <RD.Content
          ref={setEl}
          {...(!description && { 'aria-describedby': undefined })}
          onOpenAutoFocus={(e) => {
            // From a menu item, which goes when the menu closes, focus goes back to the menu's button.
            const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
            const menu = active?.closest('[role=menu]');
            opener.current = (menu?.id && document.querySelector<HTMLElement>(`[aria-controls="${menu.id}"]`)) || active;
            focusFirstField(e);
          }}
          onCloseAutoFocus={(e) => {
            if (!opener.current?.isConnected) return;
            e.preventDefault();
            opener.current.focus();
          }}
          className={cx('dialog group/dialog fixed top-[10vh] left-1/2 z-50 max-h-[min(80vh,calc(var(--viewport-h,100dvh)-10vh-12px))] -translate-x-1/2 scroll-pt-16 scroll-pb-20 overflow-y-auto rounded-xl border border-fg/10 bg-raised px-5 pb-5 shadow-2xl outline-none animate-pop sm:px-6 sm:pb-6 dark:border-fg/14', WIDTHS[size], className)}
        >
          <div className="sticky top-0 z-10 -mx-5 flex items-start gap-3 border-b border-transparent bg-raised px-5 pt-5 pb-2 group-data-scrolled/dialog:border-line sm:-mx-6 sm:px-6 sm:pt-6">
            <RD.Title className="min-w-0 flex-1 text-base/6 font-semibold tracking-[-0.01em]">{title}</RD.Title>
            <RD.Close asChild>
              <IconButton icon={X} label="Close" keys="Esc" className="-mt-1 -mr-2" />
            </RD.Close>
          </div>
          <div ref={body}>
            {description && <RD.Description className="text-pretty text-muted">{description}</RD.Description>}
            {children}
          </div>
        </RD.Content>
      </RD.Portal>
    </RD.Root>
  );
}

/**
 * A dialog's buttons: Cancel, then the action on the right. When they don't fit on one line, each takes a line of its
 * own at full width, the action on top. In a dialog that scrolls it stays in view, with a line above it.
 */
export function DialogFooter({ children }: { children: ReactNode }) {
  return (
    <div className="sticky -bottom-5 -mx-5 -mb-5 mt-2 border-t border-transparent bg-raised px-5 pt-4 pb-5 group-data-more/dialog:border-line sm:-bottom-6 sm:-mx-6 sm:-mb-6 sm:px-6 sm:pb-6">
      {/* As wide as its buttons, so they keep their own widths on one line and fill the width once they wrap. */}
      <div className="ml-auto flex w-fit flex-wrap-reverse gap-2 *:grow">{children}</div>
    </div>
  );
}

/** A yes-or-no question before an action: the action's own name on the button, Cancel beside it. */
export function Confirm({ open, onOpenChange, title, description, action, danger, busy, error, onConfirm }: { open: boolean; onOpenChange: (open: boolean) => void; title: string; description: ReactNode; action: string; danger?: boolean; busy?: boolean; error?: unknown; onConfirm: () => void }) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange} title={title} description={description}>
      <ErrorText error={error} />
      <DialogFooter>
        <Button onClick={() => onOpenChange(false)}>Cancel</Button>
        <Button variant={danger ? 'danger-solid' : 'primary'} busy={busy} onClick={onConfirm}>
          {action}
        </Button>
      </DialogFooter>
    </Dialog>
  );
}
