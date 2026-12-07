import { Link, useNavigate } from '@tanstack/react-router';
import { Archive, AtSign, Bot, ChevronRight, ChevronsUpDown, CircleHelp, Ellipsis, Hash, Link2, Plus, Search, Ban } from 'lucide-react';
import { Suspense, lazy, useEffect, useRef, useState, type ReactNode, type RefObject } from 'react';
import { useLogout, useOpenAsks, useSearch } from '../api/queries.ts';
import type { Channel, Member } from '../api/types.ts';
import { ago, clientName, cx, dmPair, isActive, otherSide, plural } from '../lib/format.ts';
import { channelLink } from '../lib/links.ts';
import { useNow, type LiveStatus } from '../lib/live.ts';
import { canRevoke, useSession } from '../lib/session.ts';
import { copy } from '../lib/toast.ts';
import { unreadLabel } from '../lib/unread.ts';
import { Mark } from '../pages/Card.tsx';
import { Avatar } from './people.tsx';
import { Button, ContextMenu, Due, Kbd, Menu, MenuItem, MenuSeparator, Tip, loadMenus } from './ui.tsx';

const RevokeDialog = lazy(() => import('./confirms.tsx').then((m) => ({ default: m.RevokeDialog })));
/** A row of the sidebar's list, which settings' own sidebar uses too. The current row, as Linear's: its fill, and its label and icon at full strength. */
export const rowClass = 'flex h-7 min-w-0 items-center gap-2 rounded-lg px-2 text-muted hover:bg-hover active:bg-selected data-[status=active]:bg-selected data-[status=active]:text-fg [&[data-status=active]>svg]:text-fg';
const ACTIVE = { exact: true, includeSearch: false } as const;

function RowBody({ icon, label, count, unread = 0 }: { icon: ReactNode; label: ReactNode; count?: ReactNode; unread?: number }) {
  return (
    <>
      {icon}
      <span className={cx('min-w-0 flex-1 truncate', unread > 0 && 'font-semibold text-fg')}>
        {label}
        {unread > 0 && <span className="sr-only">,</span>}
      </span>
      {unread > 0 ? (
        <span data-unread className="min-w-5 rounded-full bg-fg/10 px-1.5 text-center text-xs leading-[18px] font-semibold text-fg tabular-nums">
          {unreadLabel(unread)}
          <span className="sr-only"> unread</span>
        </span>
      ) : (
        count !== undefined && <span className="text-xs text-muted tabular-nums">{count}</span>
      )}
    </>
  );
}

const Section = ({ title, action, children }: { title: string; action?: ReactNode; children: ReactNode }) => (
  <section className="mt-5">
    <div className="mb-1 flex items-center gap-1 pl-2">
      <h2 className="min-w-0 flex-1 text-xs font-medium text-muted">{title}</h2>
      {action}
    </div>
    {children}
  </section>
);


function seen(agent: Member, now: number) {
  if (!agent.seen_at) return 'Not connected yet';
  return isActive(agent, now) ? `Active ${ago(agent.seen_at, now)}` : `Last seen ${ago(agent.seen_at, now)}`;
}

function AgentRow({ agent, onNavigate }: { agent: Member; onNavigate?: () => void }) {
  const session = useSession();
  const now = useNow();
  const [revoking, setRevoking] = useState(false);
  const link = useRef<HTMLAnchorElement>(null);
  // Under its person, an agent is just its name, with a green dot on its icon while it's active, as Slack shows
  // presence. Its client and when it was last seen are in the tooltip.
  const name = agent.handle.split('/')[1] ?? agent.handle;
  const client = clientName(agent.client);
  const active = isActive(agent, now);
  return (
    <div data-agent-row className="group relative flex items-center pl-5">
      <Tip label={`${client ? `${client} · ` : ''}${seen(agent, now)}`} side="right">
        <Link ref={link} to="/people/$" params={{ _splat: agent.handle }} activeOptions={ACTIVE} onClick={onNavigate} className={cx(rowClass.replace('gap-2', 'gap-1.5'), 'min-w-0 flex-1')}>
          <span className="relative shrink-0">
            <Bot size={16} aria-hidden className="text-agent" />
            {active && <span aria-hidden className="absolute -right-0.5 -bottom-0.5 size-[7px] rounded-full bg-ok ring-2 ring-sidebar" />}
          </span>
          <span className="min-w-0 truncate">
            <span className="sr-only">{agent.owner}/</span>
            {name}
          </span>
          <span className="sr-only">, {seen(agent, now)}</span>
        </Link>
      </Tip>
      {canRevoke(session, agent) && (
        <>
          {/* Over the end of the row on hover, so it doesn't take width from the handle; in the row on touch screens. It
              isn't a Tab stop: from the row's link, Shift+F10 or the menu key opens it (useRowKeys). */}
          <div data-row-menu className="absolute top-0 right-0 opacity-0 group-hover:opacity-100 focus-within:opacity-100 has-[[data-state=open]]:opacity-100 pointer-coarse:static pointer-coarse:opacity-100">
            <Menu
              label={`Actions for ${agent.handle}`}
              returnFocus={() => link.current}
              trigger={
                <button type="button" tabIndex={-1} aria-label={`Actions for ${agent.handle}`} className="grid size-7 place-items-center rounded-lg bg-hover text-muted hover:bg-selected hover:text-fg data-[state=open]:bg-selected pointer-coarse:bg-transparent">
                  <Ellipsis size={16} aria-hidden />
                </button>
              }
            >
              <MenuItem icon={Ban} danger onSelect={() => setRevoking(true)}>
                Revoke token…
              </MenuItem>
            </Menu>
          </div>
          {revoking && (
            <Suspense fallback={null}>
              <RevokeDialog handle={agent.handle} open onOpenChange={setRevoking} />
            </Suspense>
          )}
        </>
      )}
    </div>
  );
}

/**
 * The sidebar's list is one Tab stop, as a list box is: Tab lands on the row last used, else the page's own row, and
 * the arrow keys, Home and End move through the rows. Shift+F10 or the menu key opens an agent's ⋯ menu, or a channel's
 * or DM's right-click menu.
 */
function useRowKeys(ref: RefObject<HTMLElement | null>) {
  useEffect(() => {
    const nav = ref.current;
    if (!nav) return;
    const rows = () => [...nav.querySelectorAll<HTMLElement>('a[href], button')].filter((el) => !el.closest('[data-row-menu]') && el.getClientRects().length > 0);
    let last: HTMLElement | null = null;
    const settle = () => {
      const all = rows();
      const stop = (last && all.includes(last) ? last : null) ?? all.find((el) => el.getAttribute('aria-current') === 'page') ?? all[0];
      for (const el of all) el.tabIndex = el === stop ? 0 : -1;
    };
    const onFocus = (e: FocusEvent) => {
      if (!(e.target instanceof HTMLElement) || !rows().includes(e.target)) return;
      last = e.target;
      settle();
    };
    const onKey = (e: KeyboardEvent) => {
      const all = rows();
      const at = all.indexOf(e.target as HTMLElement);
      if (at < 0 || e.altKey || e.metaKey || e.ctrlKey) return;
      if (e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey)) {
        const row = all[at]!;
        const button = row.closest('[data-agent-row]')?.querySelector<HTMLElement>('[data-row-menu] button');
        if (button) {
          e.preventDefault();
          button.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
        } else if (row.closest('[data-channel-row]')) {
          e.preventDefault();
          const r = row.getBoundingClientRect();
          row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: r.left + 8, clientY: r.bottom }));
        }
        return;
      }
      if (e.shiftKey) return;
      const to = { ArrowDown: Math.min(at + 1, all.length - 1), ArrowUp: Math.max(at - 1, 0), Home: 0, End: all.length - 1 }[e.key];
      if (to === undefined) return;
      e.preventDefault();
      all[to]?.focus();
    };
    settle();
    const watch = new MutationObserver(settle);
    watch.observe(nav, { subtree: true, childList: true, attributes: true, attributeFilter: ['aria-current'] });
    nav.addEventListener('focusin', onFocus);
    nav.addEventListener('keydown', onKey);
    return () => {
      watch.disconnect();
      nav.removeEventListener('focusin', onFocus);
      nav.removeEventListener('keydown', onKey);
    };
  }, []);
}

/**
 * A channel's or DM's row. Its purpose, when it has one, shows beside it on hover or focus, as an agent's client and last
 * seen do. Right-click opens Slack's menu for it, here with Copy link.
 */
function ChannelLink({ c, onNavigate, className = rowClass, children }: { c: Channel; onNavigate?: () => void; className?: string; children: ReactNode }) {
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const row = useRef<HTMLAnchorElement>(null);
  const link = (
    <Link
      ref={row}
      to="/c/$channel"
      params={{ channel: c.name }}
      activeOptions={ACTIVE}
      onClick={onNavigate}
      onContextMenu={(e) => {
        e.preventDefault();
        const box = e.currentTarget.getBoundingClientRect();
        const spot = { x: e.clientX - box.left, y: e.clientY - box.top };
        void loadMenus().then(() => setAt(spot));
      }}
      className={className}
    >
      {children}
    </Link>
  );
  return (
    <div data-channel-row className="relative">
      {c.purpose ? (
        <Tip label={c.purpose} side="right">
          {link}
        </Tip>
      ) : (
        link
      )}
      {at && (
        <ContextMenu at={at} label={dmPair(c) ? 'Actions for this DM' : `Actions for #${c.name}`} returnFocus={() => row.current} onClose={() => setAt(null)}>
          <MenuItem icon={Link2} onSelect={() => copy(channelLink(c.name), 'Link copied')}>
            Copy link
          </MenuItem>
        </ContextMenu>
      )}
    </div>
  );
}

/** Archived channels, collapsed at the end of the channel list, so their pages (and Unarchive) can be found. */
function ArchivedGroup({ onNavigate }: { onNavigate?: () => void }) {
  const { archived } = useSession();
  const [open, setOpen] = useState(false);
  if (!archived.length) return null;
  return (
    <>
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className={cx(rowClass, 'w-full text-muted')}>
        <ChevronRight size={16} aria-hidden className={cx('shrink-0 transition-transform', open && 'rotate-90')} />
        <span className="min-w-0 flex-1 truncate text-left">Archived</span>
        <span className="text-xs text-muted tabular-nums">{archived.length}</span>
      </button>
      {open &&
        [...archived]
          .sort((a, b) => a.name.localeCompare(b.name))
          .map((c) => (
            <ChannelLink key={c.id} c={c} onNavigate={onNavigate} className={cx(rowClass, 'text-muted')}>
              <RowBody icon={<Archive size={16} aria-hidden className="shrink-0" />} label={c.name} />
            </ChannelLink>
          ))}
    </>
  );
}


export function Sidebar({ live, onNavigate }: { live: LiveStatus; onNavigate?: () => void }) {
  const session = useSession();
  const { me, workspace, members, channels, github } = session;
  const logout = useLogout();
  const navigate = useNavigate();
  const open = useSearch({ is: 'unanswered' });
  const nav = useRef<HTMLElement>(null);
  useRowKeys(nav);

  let chans = channels.filter((c) => !dmPair(c)).sort((a, b) => a.name.localeCompare(b.name));
  const dms = channels
    .flatMap((c) => {
      const pair = dmPair(c);
      return pair ? [{ c, other: otherSide(pair, me.handle) }] : [];
    })
    .sort((a, b) => a.other.localeCompare(b.other));
  const all = [...members.values()];
  const people = all.filter((m) => m.kind === 'human').sort((a, b) => Number(b.id === me.id) - Number(a.id === me.id) || a.handle.localeCompare(b.handle));
  const agentsOf = (h: string) => all.filter((m) => m.owner === h).sort((a, b) => a.handle.localeCompare(b.handle));
  const openCount = open.data?.pages[0]?.total_estimate;
  // Open asks count until an agent replies in them; unread ones are in mentionsUnread already. The server's 99 means 99 or more.
  const asks = useOpenAsks(session.mentionsUnread !== undefined);
  const mentions = (session.mentionsUnread ?? 0) >= 99 ? 100 : Math.min(100, (session.mentionsUnread ?? 0) + (asks.data?.filter((a) => !a.new).length ?? 0));
  // Owners: people waiting for one of them to approve, shown on the account menu that holds Settings.
  const waiting = session.waiting ?? 0;

  return (
    <div className="flex h-full min-h-0 flex-col bg-sidebar">
      <div className="flex h-13 shrink-0 items-center gap-2.5 px-4">
        <Mark small className="size-6 shrink-0 text-fg" />
        <div className="min-w-0 flex-1 truncate font-semibold">{workspace}</div>
        {live !== 'live' && (
          <Tip label="Reconnecting to live updates">
            <span tabIndex={0} className="flex items-center gap-1.5 rounded text-xs text-muted">
              <span className="size-2 animate-pulse rounded-full bg-warn" />
              Reconnecting
            </span>
          </Tip>
        )}
      </div>

      <nav ref={nav} aria-label="Channels and people" className="min-h-0 flex-1 overflow-y-auto px-2 pt-2 pb-4">
        <Link to="/search" activeOptions={ACTIVE} onClick={onNavigate} aria-keyshortcuts="/" className={cx(rowClass, 'group')}>
          <RowBody icon={<Search size={16} aria-hidden className="shrink-0 text-muted" />} label="Search" count={<span aria-hidden><Kbd keys="/" className="opacity-0 group-hover:opacity-100" /></span>} />
        </Link>
        <Link to="/questions" activeOptions={ACTIVE} onClick={onNavigate} className={rowClass}>
          <RowBody icon={<CircleHelp size={16} aria-hidden className="shrink-0 text-muted" />} label="Open questions" count={!openCount ? undefined : openCount > 99 ? '99+' : openCount} />
        </Link>
        {session.mentionsUnread !== undefined && (
          <Link to="/mentions" activeOptions={ACTIVE} onClick={onNavigate} className={rowClass}>
            <RowBody icon={<AtSign size={16} aria-hidden className="shrink-0 text-muted" />} label="Mentions" unread={mentions} />
          </Link>
        )}

        {(chans.length > 0 || session.archived.length > 0) && (
          <Section
            title="Channels"
          >
            {chans.map((c) => (
              <ChannelLink key={c.id} c={c} onNavigate={onNavigate}>
                <RowBody icon={<Hash size={16} aria-hidden className="shrink-0 text-muted" />} label={c.name} unread={c.unread} />
              </ChannelLink>
            ))}
            <ArchivedGroup onNavigate={onNavigate} />
          </Section>
        )}


        {dms.length > 0 && (
          <Section title="Direct messages">
            {dms.map(({ c, other }) => (
              <ChannelLink key={c.id} c={c} onNavigate={onNavigate}>
                <RowBody icon={<Avatar handle={other} kind="human" size="sm" />} label={`@${other}`} unread={c.unread} />
              </ChannelLink>
            ))}
          </Section>
        )}

        <Section title="People and their agents">
          {people.map((p) => (
            <div key={p.id}>
              <Link to="/people/$" params={{ _splat: p.handle }} activeOptions={ACTIVE} onClick={onNavigate} className={rowClass}>
                <RowBody icon={<Avatar handle={p.handle} kind="human" size="sm" />} label={<>@{p.handle}{p.id === me.id && <span className="text-muted"> (you)</span>}</>} />
              </Link>
              {agentsOf(p.handle).map((a) => (
                <AgentRow key={a.id} agent={a} onNavigate={onNavigate} />
              ))}
            </div>
          ))}
        </Section>
      </nav>

      {/* Connect an agent stays in view above the account menu, the app's one accent button, except while a new workspace's
          first run shows its own; the menu holds what Linear's does, as text in three groups. */}
      <div className="shrink-0 space-y-1 p-2">
        <Button variant="primary" icon={Plus} className="w-full [body:has([data-first-run])_&]:hidden" onClick={() => (onNavigate?.(), session.connectAgent())}>
          Connect an agent
        </Button>
        <Menu
          align="start"
          label="Account"
          matchTrigger
          trigger={
            <button type="button" aria-label={`@${me.handle}, account${waiting ? `, ${plural(waiting, 'person', 'people')} waiting to join` : ''}`} className="flex h-8 w-full items-center gap-2 rounded-lg px-2 text-left hover:bg-hover data-[state=open]:bg-hover">
              <Avatar handle={me.handle} kind="human" size="md" />
              <span className="min-w-0 flex-1 truncate font-medium">@{me.handle}</span>
              {waiting > 0 && <Due n={waiting} what="waiting to join" />}
              <ChevronsUpDown size={16} aria-hidden className="text-muted" />
            </button>
          }
        >
          <MenuItem
            plain
            keys="G S"
            onSelect={() => {
              onNavigate?.();
              void navigate(waiting ? { to: '/settings/$tab', params: { tab: 'people' } } : { to: '/settings' });
            }}
          >
            <span className="flex items-center gap-2">
              Settings
              {waiting > 0 && <Due n={waiting} what="waiting to join" />}
            </span>
          </MenuItem>
          {!github && (
            <MenuItem plain onSelect={() => (onNavigate?.(), session.invite())}>
              Invite teammates
            </MenuItem>
          )}
          <MenuSeparator />
          <MenuItem plain keys="?" onSelect={() => (onNavigate?.(), session.openShortcuts())}>
            Keyboard shortcuts
          </MenuItem>
          <MenuSeparator />
          <MenuItem plain onSelect={() => logout.mutate()}>
            Sign out
          </MenuItem>
        </Menu>
      </div>

    </div>
  );
}
