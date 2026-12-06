import * as RD from '@radix-ui/react-dialog';
import type { ReactNode } from 'react';

/** Below the width where the sidebar shows, it opens from the menu button as a drawer: the app's sidebar, or settings'. */
export function NavDrawer({ open, onOpenChange, title, children }: { open: boolean; onOpenChange: (open: boolean) => void; title: string; children: ReactNode }) {
  return (
    <RD.Root open={open} onOpenChange={onOpenChange}>
      <RD.Portal>
        <div className="fixed inset-0 z-40 bg-backdrop animate-in" aria-hidden />
        <RD.Content
          aria-describedby={undefined}
          // Focus starts on the current page's link, not the Live status, whose tooltip would open.
          onOpenAutoFocus={(e) => {
            e.preventDefault();
            (e.currentTarget as HTMLElement).querySelector<HTMLElement>('nav a[data-status=active], nav a')?.focus();
          }}
          // At its backdrop's level, so a dialog opened from the sidebar, whose backdrop comes later, dims the sidebar too.
          className="fixed inset-y-0 left-0 z-40 w-72 max-w-[85vw] border-r border-line shadow-2xl outline-none"
        >
          <RD.Title className="sr-only">{title}</RD.Title>
          {children}
        </RD.Content>
      </RD.Portal>
    </RD.Root>
  );
}
