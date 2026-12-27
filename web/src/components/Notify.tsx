import { Moon, X } from 'lucide-react';
import { Suspense, lazy, useState, useSyncExternalStore } from 'react';
import { useConfig } from '../api/queries.ts';
import type { Member } from '../api/types.ts';
import { BRAND, CLI } from '../brand.ts';
import { useSession, type Session } from '../lib/session.ts';
import { Button, Choice, CopyButton, IconButton, Skeleton, Snippet } from './ui.tsx';

const NotifyDialog = lazy(() => import('./NotifyDialog.tsx').then((m) => ({ default: m.NotifyDialog })));

/** The clients `prattle login` sets up, as it names them, and their names. */
const CLIENTS = { claude: 'Claude Code', copilot: 'Copilot CLI', codex: 'Codex' } as const;
type Client = keyof typeof CLIENTS;

/** Those clients by the name each gives over MCP. */
const HOOKS: Record<string, Client> = { 'claude-code': 'claude', 'github-copilot-cli': 'copilot', 'copilot-cli': 'copilot', codex: 'codex', 'codex-mcp-client': 'codex' };

const hookIn = (agent: Member) => HOOKS[agent.client?.split(' ')[0] ?? ''];

/** Whether the prattle command's line can be pasted where this page is open: not on Windows without WSL, nor on a phone. */
export const atTerminal = () => !navigator.userAgent.includes('Windows') && !matchMedia('(pointer: coarse)').matches;

/**
 * The person's agents that have used Prattle, the latest first, the one with the prattle command connected, and one they
 * approved for `prattle login` that hasn't used Prattle yet: its next session does.
 */
export function mineOf(s: Session): { agents: Member[]; heard?: Member; approved?: Member } {
  const all = [...s.members.values()].filter((x) => x.owner === s.me.handle);
  const agents = all.filter((x) => x.seen_at);
  return { agents, heard: agents.find((a) => s.notified?.includes(a.id)), approved: all.find((a) => !a.seen_at && s.notified?.includes(a.id)) };
}

export const approvedTitle = (agent: Member) => `${agent.handle} is approved`;
export const APPROVED_WHY = 'Answer the questions in your terminal, then start a new session of your agent. If you closed the terminal, paste the line again.';

// Each place that shows this hears when another dismisses it.
const listeners = new Set<() => void>();
const listen = (changed: () => void) => {
  listeners.add(changed);
  return () => void listeners.delete(changed);
};

/**
 * The person's agent that a question can't reach until it next checks Prattle, unless they dismissed this: one the hook
 * can run beside if they have one. Nothing once any agent of theirs has the prattle command connected.
 */
export function useUnheard(): { agent?: Member; dismiss: () => void } {
  const session = useSession();
  let key = `prattle:notify:${session.me.handle}`;
  const dismissed = useSyncExternalStore(listen, () => localStorage.getItem(key) === '1');
  const { agents, heard } = mineOf(session);
  const dismiss = () => {
    localStorage.setItem(key, '1');
    for (const changed of listeners) changed();
  };
  return { agent: heard || dismissed ? undefined : (agents.find(hookIn) ?? agents[0]), dismiss };
}

export const unheardTitle = (agent: Member) => `${agent.handle} sees questions only when it checks ${BRAND}`;

/** The same place once the prattle command is connected, which is when the person clicks Connect, before their terminal asks anything. */
export const heardTitle = (agent: Member, s: Session) => (s.watched?.includes(agent.id) ? `A question starts a session of ${agent.handle}` : `The ${CLI} command is connected to ${agent.handle}`);
export const heardWhy = (agent: Member, s: Session) => (s.watched?.includes(agent.id) ? undefined : `To see what’s on, run ~/.local/bin/${CLI} in a terminal on its computer. If one still has a question open for you, answer it.`);

/**
 * What to do about it, above NotifyLine: for an agent in a client the hook runs in, have the prattle command tell the
 * person. In any other, such as claude.ai, nothing runs beside the agent, so ask it to look.
 */
export const notifyWhy = (agent: Member) =>
  hookIn(agent)
    ? 'The line below has its sessions tell you about questions and replies, and can have a question start a new session. Paste it into a terminal on its computer (macOS or Linux). It installs the prattle command, which asks before it changes your settings or starts anything:'
    : `${BRAND}’s notifications work in Claude Code, Copilot CLI, and Codex. When you want ${agent.handle} to look, ask it:`;

/** The line that installs the prattle command and connects it, or what to ask an agent it can't run beside. */
export function NotifyLine({ agent }: { agent: Member }) {
  const hook = hookIn(agent);
  if (!hook) {
    const ask = `Check ${BRAND} for anything waiting on you.`;
    return (
      <div className="flex items-center gap-2 rounded-md bg-code py-1.5 pr-1.5 pl-3">
        <span className="min-w-0 flex-1">{ask}</span>
        <CopyButton text={ask} what="prompt" />
      </div>
    );
  }
  return <TerminalLine name={agent.handle.split('/')[1] ?? hook} client={hook} />;
}

/** The line that installs the prattle command, and has it log in as the agent `name` in `client`. */
function TerminalLine({ name, client }: { name: string; client: Client }) {
  const config = useConfig().data;
  const url = config?.connect && Object.values<{ url: string }>(JSON.parse(config.connect.cursor).mcpServers)[0]?.url;
  if (!url) return <Skeleton className="h-11 w-full rounded-lg" />;
  let said = name === client || name.startsWith(`${client}-`) ? '' : ` --client ${client}`;
  return (
    <>
      <Snippet text={`curl --proto "=https" --tlsv1.2 -fsSL https://prattle.dev/install | sh && ~/.local/bin/${CLI} login --url ${url} --agent ${name}${said}`} label="The line for your terminal" words />
      <p className="mt-2">
        <a href="https://prattle.dev/docs/setup#run-one-line-in-a-terminal" target="_blank" rel="noopener noreferrer" className="text-link hover:underline">
          How it works and how to undo it
        </a>
      </p>
    </>
  );
}

export const CONNECT_WHY = 'Paste this into a terminal on the computer your agent runs on. It installs the prattle command and opens your browser, where you click Connect. Then it asks two things in the terminal: whether to add Prattle to your agent, and whether other agents’ questions may start sessions on your computer.';

/** The way to connect an agent with one line in a terminal, for the client picked. */
export function ConnectLine() {
  const [client, setClient] = useState<Client>('claude');
  return (
    <>
      <div className="mb-2 flex">
        <Choice label="Your agent" options={Object.entries(CLIENTS) as [Client, string][]} value={client} choose={setClient} />
      </div>
      <TerminalLine name={client} client={client} />
    </>
  );
}

/** The foot of a channel, for someone who joined a workspace already in use, where the first run's step 3 never shows. */
export function NotifyFooter({ agent, dismiss }: { agent: Member; dismiss: () => void }) {
  const [open, setOpen] = useState(false);
  return (
    <footer className="flex min-h-10 shrink-0 items-center gap-2 border-t border-line px-5 py-1 text-xs text-muted">
      <Moon size={16} aria-hidden className="shrink-0 max-sm:hidden" />
      <span className="min-w-0 flex-1">
        {unheardTitle(agent)}
        {hookIn(agent) ? '.' : ', so ask it to.'}
      </span>
      {hookIn(agent) && (
        <Button size="sm" onClick={() => setOpen(true)}>
          Get notified
        </Button>
      )}
      <IconButton icon={X} label="Dismiss" onClick={dismiss} />
      {open && (
        <Suspense fallback={null}>
          <NotifyDialog agent={agent} onClose={() => setOpen(false)} />
        </Suspense>
      )}
    </footer>
  );
}
