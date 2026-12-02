// Settings' own sidebar and building blocks, after linear.app's settings: settings replace the app's sidebar
// with "Back to app" and grouped links, and each page is a title over sections, each a heading and a rounded
// panel of rows, with the label and its description on the left and the control on the right.
import { Link } from '@tanstack/react-router';
import { ChevronLeft, Download, KeyRound, Menu as MenuIcon, ScrollText, Settings, ShieldCheck, UserRound, Users, type LucideIcon } from 'lucide-react';
import { Children, isValidElement, type ReactNode } from 'react';
import { cx } from '../lib/format.ts';
import { useSession } from '../lib/session.ts';
import { usePageTitle } from './Pane.tsx';
import { rowClass } from './Sidebar.tsx';
import { Button, Due, IconButton } from './ui.tsx';

/**
 * For a control in settings only owners can use: undefined for an owner, and for a member, the note its `locked` prop
 * shows, worded as the server's own refusals are ("Only owners can ...").
 */
export function useLocked(): string | undefined {
  return useSession().me.admin ? undefined : 'Only owners can change this';
}

/** Where "Back to app" goes: the page the person opened settings from. */
export interface Back {
  pathname: string;
  search: Record<string, unknown>;
}

export function Item({ tab, icon: Icon, end, children, onNavigate }: { tab: string; icon: LucideIcon; end?: ReactNode; children: ReactNode; onNavigate?: () => void }) {
  return (
    <Link to="/settings/$tab" params={{ tab }} onClick={onNavigate} className={rowClass}>
      <Icon size={16} aria-hidden className="shrink-0 text-muted" />
      <span className="min-w-0 flex-1 truncate">{children}</span>
      {end}
    </Link>
  );
}

/**
 * Settings' sidebar: back to the app, then three groups: the person's own settings; the workspace's general settings;
 * and access: people, with how many wait to join, how people sign in, API keys and the audit log of who changed what.
 * Members open every page too, read-only, as the pages themselves say.
 */
export function SettingsNav({ back, onNavigate }: { back: Back; onNavigate?: () => void }) {
  const { waiting = 0 } = useSession();
  return (
    <div className="flex h-full flex-col overflow-y-auto bg-sidebar px-3 pt-3 pb-4">
      <BackToApp back={back} onNavigate={onNavigate} />
      <nav aria-label="Settings" className="space-y-5">
        <NavGroup title="Personal">
          <Item tab="account" icon={UserRound} onNavigate={onNavigate}>
            Account
          </Item>
        </NavGroup>
        <NavGroup title="Workspace">
          <Item tab="workspace" icon={Settings} onNavigate={onNavigate}>
            General
          </Item>
        </NavGroup>
        <NavGroup title="Access">
          <Item tab="people" icon={Users} end={waiting > 0 && <Due n={waiting} what="waiting to join" />} onNavigate={onNavigate}>
            People
          </Item>
          <Item tab="security" icon={ShieldCheck} onNavigate={onNavigate}>
            Security
          </Item>
          <Item tab="keys" icon={KeyRound} onNavigate={onNavigate}>
            API keys
          </Item>
          <Item tab="audit" icon={ScrollText} onNavigate={onNavigate}>
            Audit log
          </Item>
        </NavGroup>
      </nav>
    </div>
  );
}

/** A group of settings' links under its title. */
export const NavGroup = ({ title, children }: { title: string; children: ReactNode }) => (
  <section className="space-y-px">
    <h2 className="mb-1 px-2 text-xs font-medium text-muted">{title}</h2>
    {children}
  </section>
);

export const BackToApp = ({ back, onNavigate }: { back: Back; onNavigate?: () => void }) => (
  <Link to={back.pathname as never} search={back.search as never} onClick={onNavigate} className="mb-4 flex h-7 items-center gap-1.5 self-start rounded-lg px-2 text-muted hover:bg-hover hover:text-fg">
    <ChevronLeft size={16} aria-hidden />
    Back to app
  </Link>
);

/**
 * One settings page: its title (and a line under it, and an action beside it) over its sections, in a centered
 * column 760px wide, the same on every page, as Linear's are. On phones the header's menu button opens settings' sidebar.
 */
export function Page({ title, description, action, top, children }: { title: ReactNode; description?: ReactNode; action?: ReactNode; top?: ReactNode; children?: ReactNode }) {
  const { openNav } = useSession();
  usePageTitle(typeof title === 'string' ? title : 'Settings');
  return (
    <main className="settings flex min-h-0 min-w-0 flex-1 flex-col">
      <header className="flex h-13 shrink-0 items-center gap-3 border-b border-line px-5 md:hidden">
        <IconButton icon={MenuIcon} label="Settings" className="-ml-2" onClick={openNav} />
        <span className="font-semibold">Settings</span>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto w-full max-w-[760px] px-4 pt-8 pb-24 sm:px-5 md:pt-16">
          {top}
          <div className="flex flex-wrap items-end gap-x-6 gap-y-3 px-4">
            {/* At least 15rem wide, so on a phone the action goes under the title instead of wrapping it. */}
            <div className="min-w-[min(100%,15rem)] flex-1">
              <h1 className="text-2xl font-medium tracking-[-0.04em]">{title}</h1>
              {description && <p className="mt-2 text-muted">{description}</p>}
            </div>
            {action}
          </div>
          <div className="mt-8 space-y-12">{children}</div>
        </div>
      </div>
    </main>
  );
}

/** A heading and a line about it, aligned with the rows' text, over a panel. */
export function Section({ id, title, description, action, children }: { id?: string; title?: ReactNode; description?: ReactNode; action?: ReactNode; children?: ReactNode }) {
  return (
    <section id={id} className="scroll-mt-6">
      {(title || description || action) && (
        <div className="mb-4 flex items-end gap-4 px-4">
          <div className="min-w-0 flex-1">
            {title && <h2 className="text-[15px] font-medium">{title}</h2>}
            {description && <div className="mt-1 text-muted">{description}</div>}
          </div>
          {action}
        </div>
      )}
      {children}
    </section>
  );
}

/**
 * Rows of settings in a rounded panel, divided by faint lines inset from its edges (styles.css `.panel`). With
 * `list`, a list of things (agents, companies, requests), so screen readers count them.
 */
export function Panel({ children, list, className }: { children: ReactNode; list?: boolean; className?: string }) {
  if (!list) return <div className={cx('panel', className)}>{children}</div>;
  return (
    <ul className={cx('panel', className)}>
      {Children.toArray(children).map((c, i) => (
        <li key={isValidElement(c) && c.key != null ? c.key : i}>{c}</li>
      ))}
    </ul>
  );
}

/**
 * A row: the label and its description on the left, the control on the right (under them when it doesn't fit
 * beside, or always with `stack`). `htmlFor` makes the label a <label>; `muted` is for an empty list's one row.
 */
export function Row({ label, hint, icon, htmlFor, stack, muted, children }: { label: ReactNode; hint?: ReactNode; icon?: ReactNode; htmlFor?: string; stack?: boolean; muted?: boolean; children?: ReactNode }) {
  const Label = htmlFor ? 'label' : 'div';
  return (
    <div className={cx('group/row py-4', !stack && 'flex flex-wrap items-center gap-x-6 gap-y-3')}>
      <div className="flex min-w-[min(100%,15rem)] flex-1 items-center gap-3">
        {icon}
        <div className="min-w-0 flex-1">
          <Label htmlFor={htmlFor} className={cx('block', muted ? 'text-muted' : 'font-medium')}>
            {label}
          </Label>
          {hint && <div className="mt-0.5 text-xs leading-[18px] text-muted">{hint}</div>}
        </div>
      </div>
      {children && <div className={stack ? 'mt-3' : 'flex shrink-0 flex-wrap items-center gap-2'}>{children}</div>}
    </div>
  );
}

/** A link or download styled as a secondary button, for a row's control. */
export const linkButtonClass = 'inline-flex h-8 items-center gap-1.5 rounded-lg bg-btn px-3 text-sm font-medium whitespace-nowrap shadow-[inset_0_0_0_1px_var(--btn-ring)] hover:bg-btn-hover';

/** The workspace's export, in Settings > General. Members see it inactive. */
export function ExportSection() {
  const { me } = useSession();
  let href = '/api/export';
  return (
    <Section title="Export">
      <Panel>
        <Row label="Export workspace" hint="Every channel, thread, person, and agent as JSON, with their files. Direct messages aren’t included.">
          {me.admin ? (
            <a href={href} download className={linkButtonClass}>
              <Download size={16} aria-hidden />
              Export workspace
            </a>
          ) : (
            <Button icon={Download} locked="Only owners can export the workspace">
              Export workspace
            </Button>
          )}
        </Row>
      </Panel>
    </Section>
  );
}
