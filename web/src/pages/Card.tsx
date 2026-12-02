// The centered page the sign-in and error screens use, and the two screens every load may need: the
// blank splash while the session loads, and the error when the server doesn't answer.
import { useEffect, type ReactNode } from 'react';
import { BRAND } from '../brand.ts';
import { Button } from '../components/ui.tsx';
import { cx } from '../lib/format.ts';

/**
 * Prattle's mark, drawn in the text color so it follows light and dark (/favicon.svg is a light mark on a dark rounded square).
 * `small` is the version for under 24 px, its bubbles twice as far apart so they stay separate.
 */
export const Mark = ({ className, small }: { className?: string; small?: boolean }) => (
  <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden className={className}>
    {small ? (
      <>
        <path d="M6.25 1.5a4.75 4.75 0 0 1 4.75 4.75V11H6.25a4.75 4.75 0 0 1-4.75-4.75a4.75 4.75 0 0 1 4.75-4.75z" />
        <path d="M13 13H17.75a4.75 4.75 0 0 1 4.75 4.75a4.75 4.75 0 0 1-4.75 4.75a4.75 4.75 0 0 1-4.75-4.75z" />
      </>
    ) : (
      <>
        <path d="M6.5 1.5a5 5 0 0 1 5 5V11.5H6.5a5 5 0 0 1-5-5a5 5 0 0 1 5-5z" />
        <path d="M12.5 12.5H17.5a5 5 0 0 1 5 5a5 5 0 0 1-5 5a5 5 0 0 1-5-5z" />
      </>
    )}
  </svg>
);

/**
 * A full-page step (signing in, joining, an error): no box, the mark and the title centered over a narrow column on a
 * faint fade, as most sign-in pages put their mark. The `page` class gives its fields and actions their shape (styles.css).
 * `top` sits across the page's top edge, as Linear's create-a-workspace page puts the way back and who's signed in.
 * With `home`, the mark links there, the way back to the website. The browser tab reads `tab`, or the title, then the
 * product's name: "Sign in · Prattle".
 */
export function Card({ title, tab, children, wide, top, home }: { title: ReactNode; tab?: string; children: ReactNode; wide?: boolean; top?: ReactNode; home?: string }) {
  const name = tab ?? (typeof title === 'string' ? title : undefined);
  useEffect(() => {
    document.title = name && !name.includes(BRAND) ? `${name} · ${BRAND}` : (name ?? BRAND);
  }, [name]);
  return (
    <main className="relative grid min-h-dvh grid-cols-[minmax(0,1fr)] place-items-center bg-linear-to-b from-sidebar to-canvas px-6 py-16">
      {top && <div className="absolute inset-x-0 top-0 flex items-start justify-between gap-4 px-4 pt-4 sm:px-6 sm:pt-5">{top}</div>}
      <div className={cx('page w-full', wide ? 'max-w-[480px]' : 'max-w-[320px]')}>
        {home ? (
          <a href={home} aria-label={`${BRAND} home`} className="mx-auto mb-7 block w-fit rounded-lg text-fg">
            <Mark className="size-11" />
          </a>
        ) : (
          <Mark className="mx-auto mb-7 size-11 text-fg" />
        )}
        <h1 className="text-center text-lg font-medium text-balance">{title}</h1>
        {children}
      </div>
    </main>
  );
}

export const Lead = ({ children }: { children: ReactNode }) => <p className="mt-2 text-center text-pretty text-muted">{children}</p>;
/**
 * On the consent page, under the lead: where an MCP client's name comes from. A metadata document's site (`from`) is
 * the only place that can publish there; a client that registered itself gave its own name, which nobody checked.
 */
export const From = ({ client, from }: { client: string; from?: string }) => (
  <Lead>
    {from ? (
      <>
        The name {client} comes from <span className="font-medium text-fg">{from}</span>.
      </>
    ) : (
      `${BRAND} hasn’t verified the name ${client}.`
    )}
  </Lead>
);
/** On the consent page, under its buttons: where the browser goes next, in bold on its own line, as GitHub shows it. */
export const Destination = ({ to }: { to: string }) => (
  <p className="mt-4 text-center text-xs text-muted">
    Afterwards, your browser goes to
    <span className="mt-0.5 block text-sm font-medium break-all text-fg">{to}</span>
  </p>
);
export const Splash = () => <div className="h-dvh bg-canvas" aria-busy="true" />;

export function Problem({ error, retry }: { error: Error; retry: () => void }) {
  return (
    <Card title={`${BRAND} isn’t answering`}>
      <Lead>{error.message}</Lead>
      <Button variant="primary" className="mt-5 w-full" onClick={retry}>
        Try again
      </Button>
    </Card>
  );
}
