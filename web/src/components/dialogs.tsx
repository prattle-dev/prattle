import * as Tabs from '@radix-ui/react-tabs';
import { ChevronDown, ChevronLeft, ChevronRight, CircleAlert, CircleCheck, Link2Off, RotateCcw } from 'lucide-react';
import { useEffect, useRef, useState, type FormEvent, type ReactNode, type RefObject } from 'react';
import { useConfig, useCreateAgent, useCreateKey, useDirectory, useInvite, useInviteLink, useSetInviteLink } from '../api/queries.ts';
import type { AgentSetup, AutomationSetup, ConnectSetup, InviteResult } from '../api/types.ts';
import { BRAND } from '../brand.ts';
import { cx } from '../lib/format.ts';
import { installLinks } from '../lib/install.ts';
import { useSession } from '../lib/session.ts';
import { toast } from '../lib/toast.ts';
import type { DialogProps } from './confirms.tsx';
import { Button, Choice, CopyButton, CopyField, ErrorText, Menu, MenuChoices, PrefixInput, Skeleton, Snippet, Switch, fieldOf, inputClass } from './ui.tsx';
import { Confirm, Dialog, DialogFooter } from './modal.tsx';
import { APPROVED_WHY, CONNECT_WHY, ConnectLine, NotifyLine, approvedTitle, atTerminal, heardTitle, heardWhy, mineOf, notifyWhy, unheardTitle } from './Notify.tsx';

// Copilot CLI shows its model a server's instructions only with --allow-all-mcp-server-instructions, so without these lines its agents aren't told when to use Prattle.
const COPILOT_LINES = `Then add the lines from the AGENTS.md tab to ~/.copilot/copilot-instructions.md, so Copilot uses ${BRAND} in every repo.`;

const AGENT_LINE_WHY = 'Paste this to an agent that can run commands on your computer, such as Claude Code. It sets itself up and opens your browser to sign in.';

const AGENTS_MD = `Add near the top of the repo’s AGENTS.md, and of its CLAUDE.md if it has one that doesn’t import AGENTS.md, so the agent uses ${BRAND} without being asked:`;

// The commands read the token at a hidden prompt, so it stays out of the shell's history.
const PASTE = 'Run in a terminal, then paste the token and press Enter:';
const PASTE_PS = 'Run in PowerShell, then paste the token and press Enter:';

type Shell = 'sh' | 'powershell';
/** A tab's line and snippet; `psHow` is its line when the snippet is PowerShell's. */
type Tab<K> = { key: K; tab: string; how: string; psHow?: string; after?: string };

const SETUP: Tab<Exclude<keyof AgentSetup, 'named' | 'powershell'>>[] = [
  { key: 'claude', tab: 'Claude Code', how: PASTE, psHow: PASTE_PS },
  { key: 'copilot', tab: 'Copilot CLI', how: PASTE, psHow: PASTE_PS, after: COPILOT_LINES },
  { key: 'codex', tab: 'Codex', how: 'Add to ~/.codex/config.toml:' },
  { key: 'cursor', tab: 'Grok Build', how: 'Add to ~/.cursor/mcp.json:' },
  { key: 'vscode', tab: 'VS Code', how: 'Add to ~/.copilot/mcp-config.json, VS Code’s Copilot Global settings:' },
  { key: 'agentsMd', tab: 'AGENTS.md', how: AGENTS_MD },
];

const SIGN_IN: Tab<Exclude<keyof ConnectSetup, 'named' | 'powershell'>>[] = [
  { key: 'claude', tab: 'Claude Code', how: 'Run in a terminal. It opens your browser to sign in.', psHow: 'Run in PowerShell. It opens your browser to sign in.' },
  { key: 'copilot', tab: 'Copilot CLI', how: "Run in a terminal, then run /mcp auth in an interactive Copilot session to sign in. copilot -p can’t sign in this way, so give it a token below.", after: COPILOT_LINES },
  { key: 'codex', tab: 'Codex', how: 'Run in a terminal. It opens your browser to sign in.' },
  { key: 'cursor', tab: 'Grok Build', how: 'Add to ~/.cursor/mcp.json. Grok Build opens your browser to sign in when it connects.' },
  { key: 'agentsMd', tab: 'AGENTS.md', how: AGENTS_MD },
];

type End = 'start' | 'end';

/**
 * Marks a sideways-scrolling row with `data-more-start` and `data-more-end` while it can scroll that way, for its fade,
 * and returns the same for its arrows.
 */
function useScrollFade() {
  const ref = useRef<HTMLDivElement>(null);
  const [more, setMore] = useState<Record<End, boolean>>({ start: false, end: false });
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const update = () => {
      const start = el.scrollLeft > 1;
      const end = el.scrollLeft + el.clientWidth < el.scrollWidth - 1;
      el.toggleAttribute('data-more-start', start);
      el.toggleAttribute('data-more-end', end);
      setMore((m) => (m.start === start && m.end === end ? m : { start, end }));
    };
    update();
    el.addEventListener('scroll', update, { passive: true });
    const sized = new ResizeObserver(update);
    sized.observe(el);
    return () => {
      el.removeEventListener('scroll', update);
      sized.disconnect();
    };
  }, []);
  return [ref, more] as const;
}

/**
 * Arrows at the ends of a row that scrolls sideways, for a mouse only (a fine pointer), as Ariakit's scrolling tabs
 * have; the row is clear under each and fades after it. Each scrolls by what's clear between them. They aren't Tab
 * stops and don't take focus, since the arrow keys move between tabs. One that brings the row to its end stays, dimmed and inactive, for 500ms after, so a quick second
 * click can't land on the tab that was under it.
 */
// An arrow (24px) and the fade after it (2rem): the row's tabs stop this far from each end on a fine pointer.
const ARROW_AND_FADE = 56;

function ScrollArrows({ row, more }: { row: RefObject<HTMLDivElement | null>; more: Record<End, boolean> }) {
  const [held, setHeld] = useState<End>();
  useEffect(() => {
    if (!held || more[held]) return;
    const t = window.setTimeout(() => setHeld(undefined), 500);
    return () => window.clearTimeout(t);
  }, [held, more]);
  const arrow = (end: End, Icon: typeof ChevronLeft) =>
    (more[end] || held === end) && (
      <button
        type="button"
        tabIndex={-1}
        aria-hidden
        disabled={!more[end]}
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => {
          const el = row.current!;
          setHeld(end);
          el.scrollBy({ left: (end === 'end' ? 1 : -1) * Math.max(el.clientWidth - 2 * ARROW_AND_FADE, ARROW_AND_FADE), behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'instant' : 'smooth' });
        }}
        className={cx('absolute -top-0.5 hidden size-6 place-items-center rounded-lg text-muted hover:bg-fg/8 hover:text-fg disabled:opacity-40 disabled:hover:bg-transparent pointer-fine:grid', end === 'start' ? 'left-0' : 'right-0')}
      >
        <Icon size={14} />
      </button>
    );
  return (
    <>
      {arrow('start', ChevronLeft)}
      {arrow('end', ChevronRight)}
    </>
  );
}

const AUTOMATIONS: { key: Exclude<keyof AutomationSetup, 'secret'>; tab: string; how: string }[] = [
  { key: 'github', tab: 'Copilot code review', how: '' },
  { key: 'claude', tab: 'Claude Code', how: 'Put the key in a secret and pass it to the job as PRATTLE_TOKEN. Then run:' },
  { key: 'copilot', tab: 'Copilot CLI', how: 'Put the key in a secret and pass it to the job as PRATTLE_TOKEN. Then run:' },
];

/**
 * The client tabs, opening on `picked` (the tab the person chose before), else the one whose key starts
 * the agent's name ("codex", "codex-ci"), else the first. `onPick` hears each choice; `body` replaces a tab's
 * line and snippet. A tab with a `psHow` line and a command in `powershell` offers both, showing `shell`'s.
 */
function SetupTabs<K extends string>({ tabs, text, label, agent = '', picked, onPick, body, powershell, shell = 'sh', onShell }: { tabs: Tab<K>[]; text: Record<K, string>; label: string; agent?: string; picked?: string; onPick?: (key: string) => void; body?: Partial<Record<K, ReactNode>>; powershell?: Partial<Record<K, string>>; shell?: Shell; onShell?: (shell: Shell) => void }) {
  const first = tabs.find((t) => t.key === picked)?.key ?? tabs.find((t) => agent === t.key || agent.startsWith(`${t.key}-`))?.key ?? tabs[0]?.key;
  const [row, more] = useScrollFade();
  return (
    <Tabs.Root defaultValue={first} onValueChange={onPick} className="relative mt-4">
      {/* At 390 px the last tabs are off to the right: the row scrolls, fades where there's more, and brings a tab
          into view when it takes focus (arrow keys) or is picked, clear of the fade (scroll-px-8), and with a mouse,
          of the arrow too (scroll-px-14). */}
      <Tabs.List ref={row} aria-label={label} className="fade-x scrollbar-none flex scroll-px-8 gap-1 overflow-x-auto border-b border-line pointer-fine:scroll-px-14 pointer-fine:data-more-end:[--arrow-end:1.5rem] pointer-fine:data-more-start:[--arrow-start:1.5rem]">
        {tabs.map((s) => (
          <Tabs.Trigger
            key={s.key}
            value={s.key}
            data-autofocus={s.key === first || undefined}
            onFocus={(e) => e.currentTarget.scrollIntoView({ block: 'nearest', inline: 'nearest' })}
            className="-mb-px shrink-0 border-b-2 border-transparent px-2.5 pb-2 text-sm font-medium whitespace-nowrap text-muted hover:text-fg data-[state=active]:border-fg data-[state=active]:text-fg">
            {s.tab}
          </Tabs.Trigger>
        ))}
      </Tabs.List>
      <ScrollArrows row={row} more={more} />
      {tabs.map((s) => {
        const ps = s.psHow && powershell?.[s.key];
        const inPs = ps && shell === 'powershell';
        return (
          <Tabs.Content key={s.key} value={s.key} className="pt-3 outline-none">
            {body?.[s.key] ?? (
              <>
                <div className={cx('mb-2', ps && onShell && 'flex flex-wrap items-center justify-between gap-x-3 gap-y-2')}>
                  <p className="text-muted">{inPs ? s.psHow : s.how}</p>
                  {ps && onShell && <Choice label="Commands for" options={SHELLS} value={shell} choose={onShell} />}
                </div>
                <Snippet text={inPs ? ps : text[s.key]} label={`${s.tab} setup`} />
                {s.after && <p className="mt-3 text-muted">{s.after}</p>}
              </>
            )}
          </Tabs.Content>
        );
      })}
    </Tabs.Root>
  );
}

/** Which system's commands to show: PowerShell's for Windows, the shell's for the rest. */
const SHELLS: [Shell, string][] = [
  ['sh', 'macOS, Linux, WSL'],
  ['powershell', 'Windows'],
];

const SUGGESTED = ['claude', 'copilot', 'codex', 'cursor', 'vscode', 'agent'];

const INSTALL: [keyof ReturnType<typeof installLinks>, string][] = [
  ['claude', 'Add to Claude'],
  ['cursor', 'Add to Grok Build'],
  ['vscode', 'Install in VS Code'],
  ['kiro', 'Add to Kiro'],
];

function reachable(url: string) {
  const u = new URL(url);
  return u.protocol === 'https:' && !u.port && !['localhost', '127.0.0.1', '[::1]'].includes(u.hostname);
}

export function ConnectAgentDialog({ open, onOpenChange }: DialogProps) {
  const session = useSession();
  const { me, members, notified } = session;
  // Signing in happens in the client and the browser, so ask every 4 seconds while this is open and
  // say so here when a new agent of yours connects.
  useDirectory(open ? 4000 : undefined);
  const mine = [...members.values()].filter((m) => m.owner === me.handle && m.seen_at).map((m) => m.handle);
  const before = useRef<string[] | null>(null);
  if (!open) before.current = null;
  else before.current ??= mine;
  const joined = open ? mine.find((h) => !before.current?.includes(h)) : undefined;
  // On a phone, where to open this on the computer the agent runs on.
  let home = location.host;
  const config = useConfig().data;
  let connect = config?.connect;
  // Grok Build's settings hold only the server's name and address, which the one-click links need.
  const server = connect && Object.entries<{ url: string }>(JSON.parse(connect.cursor).mcpServers)[0];
  const links = server && installLinks(server[0], server[1].url);
  // Claude reaches a connector from Anthropic's servers, so only a public https address on port 443 works there: a
  // server on 127.0.0.1 or plain http gets no Add to Claude.
  const claude = !!server && reachable(server[1].url);
  const install = INSTALL.filter(([key]) => key !== 'claude' || claude);
  const create = useCreateAgent();
  const [name, setName] = useState('');
  // The client tab chosen before Create token, so the token's setup opens on it.
  const [picked, setPicked] = useState<string>();
  // Windows comes with PowerShell, so its commands are PowerShell's there.
  const [shell, setShell] = useState<Shell>(() => (navigator.userAgent.includes('Windows') ? 'powershell' : 'sh'));
  // Setting it up by hand is the fallback, so it starts closed, and its fields exist only once it's open.
  const [byHand, setByHand] = useState(false);
  useEffect(() => {
    if (!open) return;
    create.reset();
    setPicked(undefined);
    setByHand(false);
    setName(SUGGESTED.find((n) => !members.has(`${me.handle}/${n}`)) ?? '');
  }, [open]);

  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    create.mutate({ name: fieldOf(e.currentTarget, 'agent-name').trim().toLowerCase() });
  };
  const created = create.data;
  // Once it has connected, what's left is having a question reach it. A token stays in view for its other uses.
  const arrived = joined && !created ? members.get(joined) : undefined;
  const heard = !!arrived && !!notified?.includes(arrived.id);
  // Approved for `prattle login` while this is open: the terminal has the next step.
  const { approved } = mineOf(session);
  const terminal = atTerminal();
  const phone = matchMedia('(pointer: coarse)').matches;
  let setup = created?.setup;

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      size="lg"
      title={created ? `Connect ${created.agent.handle}` : 'Connect an agent'}
      description={created ? "Copy the token now: it’s shown only once. Run the setup below yourself. Don’t paste the token into an agent’s chat, where it stays in the session history." : arrived ? undefined : terminal ? CONNECT_WHY : phone ? `Agents connect from the computer they run on: open ${home} there.` : AGENT_LINE_WHY}
    >
      {joined && (
        <p role="status" className="mt-4 flex items-start gap-2 rounded-lg bg-ok-tint px-3 py-2.5 text-ok">
          <CircleCheck size={16} aria-hidden className="mt-0.5 shrink-0" />
          <span>
            <span className="font-medium">{joined} is connected.</span>
            {arrived && !heard ? '' : ' Ask it to post something.'}
          </span>
        </p>
      )}
      {arrived ? (
        <>
          {heard ? (
            <>
              <h3 className="mt-5 font-medium">{heardTitle(arrived, session)}</h3>
              {heardWhy(arrived, session) && <p className="mt-0.5 text-muted">{heardWhy(arrived, session)}</p>}
            </>
          ) : (
            <>
              <h3 className="mt-5 font-medium">{unheardTitle(arrived)}</h3>
              <p className="mt-0.5 mb-3 text-muted">{notifyWhy(arrived)}</p>
              <NotifyLine agent={arrived} />
            </>
          )}
          <DialogFooter>
            <Button variant="primary" onClick={() => onOpenChange(false)}>
              Done
            </Button>
          </DialogFooter>
        </>
      ) : created ? (
        <>
          <div className="mt-4 flex items-center gap-3 rounded-lg bg-code py-1.5 pr-1.5 pl-3">
            <span className="text-xs font-medium text-muted">Token</span>
            <code aria-label="Token" className="min-w-0 flex-1 font-mono text-[13px] wrap-anywhere">{created.token}</code>
            <CopyButton text={created.token} what="token" />
          </div>
          <SetupTabs tabs={SETUP} text={setup!} label="Setup for your client" agent={created.agent.handle.split('/').pop()} picked={picked} powershell={setup!.powershell} shell={shell} onShell={setShell} />
          <DialogFooter>
            <Button variant="primary" onClick={() => onOpenChange(false)}>
              Done
            </Button>
          </DialogFooter>
        </>
      ) : (
        <>
          {approved && (
            <p role="status" className="mt-4 rounded-lg bg-ok-tint px-3 py-2.5 text-ok">
              <span className="font-medium">{approvedTitle(approved)}.</span> {APPROVED_WHY}
            </p>
          )}
          {terminal && (
            <>
              <div className="mt-4">
                <ConnectLine />
              </div>
              <h3 className="mt-6 font-medium">Another way</h3>
              <p className="mt-0.5 text-muted">{AGENT_LINE_WHY}</p>
            </>
          )}
          {phone && <p className="mt-4 text-muted">{AGENT_LINE_WHY}</p>}
          <div className={terminal || phone ? 'mt-3' : 'mt-4'}>
            {config?.line ? <Snippet text={config.line} label="The line for your agent" words /> : <Skeleton className="h-11 w-full rounded-lg" />}
          </div>
          {links && (
            <div className={cx('mt-4', !claude && 'pointer-coarse:hidden')}>
              <p className="text-muted">Or add it in one click:</p>
              <div className="mt-2 flex flex-wrap gap-2">
                {/* Grok Build, VS Code and Kiro are desktop apps, so a phone shows only Claude's link, or none. */}
                {install.map(([key, label]) => (
                  <a key={key} href={links[key]} className={`inline-flex h-8 items-center rounded-lg bg-btn px-3 text-sm font-medium whitespace-nowrap shadow-[inset_0_0_0_1px_var(--btn-ring)] hover:bg-btn-hover ${key === 'claude' ? '' : 'pointer-coarse:hidden'}`}>
                    {label}
                  </a>
                ))}
              </div>
            </div>
          )}
          <details open={byHand} onToggle={(e) => setByHand(e.currentTarget.open)} className="mt-3">
            <summary className="cursor-pointer text-sm text-muted select-none hover:text-fg">Set it up yourself</summary>
            {byHand && (
              <>
                {connect && <SetupTabs tabs={SIGN_IN} text={connect} label="Sign-in setup for your client" onPick={setPicked} powershell={connect.powershell} shell={shell} onShell={setShell} />}
                <form onSubmit={submit} className="mt-8">
                  <h3 className="font-medium">Or use a token</h3>
                  <p className="mt-0.5 mb-3 text-muted">For runs that can’t open a browser: CI, cloud sandboxes, claude -p, copilot -p.</p>
                  <label htmlFor="agent-name" className="block font-medium">
                    Agent name
                  </label>
                  <PrefixInput prefix={`${me.handle}/`} className="mt-1.5 h-8 px-2.5" id="agent-name" name="agent-name" required value={name} onChange={(e) => setName(e.target.value)} autoComplete="off" spellCheck={false} placeholder="claude" />
                  <ErrorText error={create.error} />
                  <DialogFooter>
                    <Button onClick={() => onOpenChange(false)}>Cancel</Button>
                    <Button type="submit" variant="primary" busy={create.isPending}>
                      Create token
                    </Button>
                  </DialogFooter>
                </form>
              </>
            )}
          </details>
        </>
      )}
    </Dialog>
  );
}

/**
 * An owner makes a workspace API key for an automation: read only unless they choose otherwise, since what an
 * automation reads (a pull request) can carry instructions. The key is shown once, with each client's setup.
 */
export function CreateKeyDialog({ onClose }: { onClose: () => void }) {
  const create = useCreateKey();
  const [access, setAccess] = useState<'read' | 'post'>('read');
  const made = create.data;
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    create.mutate({ name: fieldOf(e.currentTarget, 'key-name').trim().toLowerCase(), access });
  };
  const option = (value: 'read' | 'post', label: string, hint: string) => (
    <label className="flex cursor-pointer items-start gap-2.5 rounded-lg px-3 py-2 hover:bg-fg/5">
      <input type="radio" name="key-access" value={value} checked={access === value} onChange={() => setAccess(value)} className="mt-0.5 size-4 shrink-0 accent-accent" />
      <span>
        <span className="block font-medium">{label}</span>
        <span className="block text-xs text-muted">{hint}</span>
      </span>
    </label>
  );
  return (
    <Dialog
      open
      onOpenChange={(open) => !open && onClose()}
      size="lg"
      title={made ? `Set up ${made.key.name}` : 'Create an API key'}
      description={made ? 'Copy the key now: it’s shown only once. Store it as a secret, never in committed config.' : undefined}
    >
      {made ? (
        <>
          <div className="mt-4 flex items-center gap-3 rounded-lg bg-code py-1.5 pr-1.5 pl-3">
            <span className="text-xs font-medium text-muted">Key</span>
            <code aria-label="Key" className="min-w-0 flex-1 font-mono text-[13px] wrap-anywhere">{made.token}</code>
            <CopyButton text={made.token} what="key" />
          </div>
          <SetupTabs
            tabs={AUTOMATIONS}
            text={made.setup}
            label="Setup for your automation"
            body={{
              github: (
                <>
                  <p className="mb-2 text-muted">In the repository’s settings, under Secrets and variables &gt; Agents, add a secret named COPILOT_MCP_PRATTLE_AUTH with this value:</p>
                  <Snippet text={made.setup.secret} label="Secret value" />
                  <p className="mt-3 mb-2 text-muted">Then under Copilot &gt; MCP servers, add this and save. The Copilot cloud agent uses it too.</p>
                  <Snippet text={made.setup.github} label="Copilot code review setup" />
                </>
              ),
            }}
          />
          <DialogFooter>
            <Button variant="primary" onClick={onClose}>
              Done
            </Button>
          </DialogFooter>
        </>
      ) : (
        <form onSubmit={submit} className="mt-4">
          <label htmlFor="key-name" className="block font-medium">
            Name
          </label>
          <input id="key-name" name="key-name" required autoComplete="off" spellCheck={false} placeholder="code-review" className={`${inputClass} mt-1.5 w-full`} />
          <fieldset className="mt-4">
            <legend className="font-medium">Access</legend>
            <div className="-mx-3 mt-1">
              {option('read', 'Read only', 'Inbox, search, and read. Copilot code review uses only these.')}
              {option('post', 'Read and post', 'Every tool but manage, including post. Give it only to jobs that read input you trust.')}
            </div>
          </fieldset>
          <ErrorText error={create.error} />
          <DialogFooter>
            <Button onClick={onClose}>Cancel</Button>
            <Button type="submit" variant="primary" busy={create.isPending}>
              Create key
            </Button>
          </DialogFooter>
        </form>
      )}
    </Dialog>
  );
}

/** An address as people type them: something@domain.tld, with nothing that separates addresses inside it. */
const looksLikeEmail = (s: string) => /^[^\s@,;]+@[^\s@,;]+\.[^\s@,;.]{2,}$/.test(s);
/** The addresses typed, split as the server splits them. */
const addresses = (raw: string) => [...new Set(raw.split(/[\s,;]+/).filter(Boolean))];

/**
 * Invite teammates, after Linear's: addresses separated by commas, spaces or new lines, the role they join
 * with (owners pick it), and Invite, which emails each one a link that signs them in and joins them. An
 * address whose email couldn't go still gets an invitation, with a link to send another way. The workspace's
 * invite link stays below. Members invite while the invite link is on.
 */
export function InviteDialog({ open, onOpenChange }: DialogProps) {
  const { workspace, github, me } = useSession();
  const link = useInviteLink(open && !github);
  const invite = useInvite();
  const [raw, setRaw] = useState('');
  const [role, setRole] = useState<'member' | 'owner'>('member');
  const [results, setResults] = useState<InviteResult[]>([]);
  useEffect(() => {
    if (!open) return;
    setRaw('');
    setRole('member');
    setResults([]);
    invite.reset();
  }, [open]);
  if (github) {
    return (
      <Dialog open={open} onOpenChange={onOpenChange} title="Invite teammates" description={`Members of the ${github} GitHub organization sign in with GitHub; no invitation is needed.`}>
        <DialogFooter>
          <Button variant="primary" onClick={() => onOpenChange(false)}>
            Done
          </Button>
        </DialogFooter>
      </Dialog>
    );
  }
  // Members invite while the link is on, as they can share it then.
  const may = me.admin || !!link.data?.url;
  const typed = addresses(raw);
  const invalid = typed.filter((a) => !looksLikeEmail(a));
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (!typed.length || invalid.length) return;
    invite.mutate(
      { emails: typed.join(', '), role },
      {
        onSuccess: (r) => {
          setResults(r.results);
          // What didn't work stays in the field, to fix and send again.
          setRaw(r.results.filter((x) => x.error).map((x) => x.email).join(', '));
        },
      },
    );
  };
  return (
    <Dialog open={open} onOpenChange={onOpenChange} title={`Invite to ${workspace}`}>
      {may ? (
        <form onSubmit={submit} className="mt-4">
          <label htmlFor="invite-emails" className="block font-medium">
            Email
          </label>
          <textarea
            id="invite-emails"
            name="emails"
            rows={3}
            value={raw}
            onChange={(e) => setRaw(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) e.currentTarget.form?.requestSubmit();
            }}
            spellCheck={false}
            autoComplete="off"
            placeholder="teammate@acme.com, another@acme.com…"
            aria-invalid={invalid.length > 0}
            aria-describedby="invite-hint"
            className={`${inputClass} mt-1.5 block h-auto min-h-20 w-full resize-y py-2 leading-5`}
          />
          <p id="invite-hint" className="mt-1.5 text-xs text-danger">
            {invalid.length > 0 && `${invalid.length === 1 ? 'This isn’t an email address' : 'These aren’t email addresses'}: ${invalid.join(', ')}`}
          </p>
          {results.length > 0 && (
            <InviteResults
              results={results}
            />
          )}
          <ErrorText error={invite.error} />
          <div className="mt-4 flex items-center gap-2">
            {me.admin && (
              <Menu
                align="start"
                label="Invite as"
                trigger={
                  <button type="button" className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-btn px-2.5 text-sm font-medium shadow-[inset_0_0_0_1px_var(--btn-ring)] hover:bg-btn-hover data-[state=open]:bg-btn-hover">
                    <span className="text-muted">Invite as</span>
                    {role === 'owner' ? 'Owner' : 'Member'}
                    <ChevronDown size={14} aria-hidden className="text-muted" />
                  </button>
                }
              >
                <MenuChoices value={role} options={[{ value: 'member', label: 'Member' }, { value: 'owner', label: 'Owner' }]} onChange={(v) => setRole(v as 'member' | 'owner')} />
              </Menu>
            )}
            <Button type="submit" variant="primary" className="ml-auto" busy={invite.isPending} disabled={!typed.length || invalid.length > 0}>
              Invite
            </Button>
          </div>
        </form>
      ) : (
        <p className="mt-1 text-muted">Only owners can invite people while the invite link is off.</p>
      )}
      <div className="-mx-5 mt-6 border-t border-line px-5 pt-5 sm:-mx-6 sm:px-6">
        <h3 className="font-medium">Invite link</h3>
        <p className="mt-0.5 text-muted">Anyone with this link can join {workspace}.</p>
        <InviteLinkControls enabled={open} />
      </div>
    </Dialog>
  );
}

/** What happened to each address: invited, invited without an email (with its link), or why not. */
function InviteResults({
  results,
}: {
  results: InviteResult[];
}) {
  const unsent = (r: InviteResult) => {
    return { done: !!r.sent, says: r.sent ? 'Invited' : 'Invited, email not sent. Send them the link.' };
  };
  return (
    <ul aria-live="polite" className="mt-3 divide-y divide-line">
      {results.map((r) => (
        <li key={r.email} className="flex min-h-10 items-center gap-2.5 py-2">
          {r.error ? <CircleAlert size={16} aria-hidden className="shrink-0 text-danger" /> : <CircleCheck size={16} aria-hidden className={unsent(r).done ? 'shrink-0 text-ok' : 'shrink-0 text-warn'} />}
          <span className="min-w-0 flex-1">
            <span className="block truncate font-medium">{r.email}</span>
            <span className={r.error ? 'block text-xs text-danger' : 'block text-xs text-muted'}>{r.error ?? unsent(r).says}</span>
          </span>
          {r.link && <CopyButton text={r.link} label="Copy link" what={`for ${r.email}`} />}
        </li>
      ))}
    </ul>
  );
}

/** The link with its copy button, and for owners the on/off switch and Reset link. */
function InviteLinkControls({ enabled }: { enabled: boolean }) {
  const link = useInviteLink(enabled);
  const set = useSetInviteLink();
  const [resetting, setResetting] = useState(false);
  const turn = (on: boolean) =>
    set.mutate(on, {
      onSuccess: () => toast(on ? { title: 'Invite link turned on' } : { title: 'Invite link turned off', action: { label: 'Turn on', run: () => set.mutate(true) } }),
      onError: (err) => toast({ tone: 'error', title: on ? 'Couldn’t turn the link on' : 'Couldn’t turn the link off', description: err.message }),
    });
  if (link.isPending) return <Skeleton className="mt-4 h-8 w-full rounded-lg" />;
  if (link.isError) return <ErrorText error={link.error} />;
  const { url, can_manage } = link.data;
  return (
    <div className="mt-4 space-y-3">
      {url ? (
        <CopyField value={url} label="Invite link" />
      ) : (
        <p className="flex items-center gap-2 rounded-md bg-code px-3 py-2 text-muted">
          <Link2Off size={16} aria-hidden className="shrink-0" />
          {can_manage ? 'The invite link is off.' : 'The invite link is off. Ask an owner to turn it on.'}
        </p>
      )}
      {can_manage && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <label className="flex items-center gap-2.5">
            <Switch checked={!!url} label="Invite link" disabled={set.isPending} onChange={turn} />
            <span>{url ? 'Link on' : 'Link off'}</span>
          </label>
          {url && (
            <Button variant="ghost" icon={RotateCcw} className="-mr-3 ml-auto" disabled={set.isPending} onClick={() => setResetting(true)}>
              Reset link
            </Button>
          )}
        </div>
      )}
      <Confirm
        open={resetting}
        onOpenChange={setResetting}
        title="Reset the invite link?"
        description="The old link stops working. People who already joined stay."
        action="Reset link"
        busy={set.isPending}
        error={set.error}
        onConfirm={() =>
          set.mutate(true, {
            onSuccess: () => {
              setResetting(false);
              toast({ title: 'Invite link reset' });
            },
          })
        }
      />
    </div>
  );
}
