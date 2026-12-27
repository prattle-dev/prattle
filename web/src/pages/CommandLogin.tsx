import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useState, type FormEvent } from 'react';
import { api } from '../api/client.ts';
import { useConfig } from '../api/queries.ts';
import type { Member } from '../api/types.ts';
import { BRAND } from '../brand.ts';
import { Button, ErrorText, PrefixInput, fieldOf, inputClass } from '../components/ui.tsx';
import { useArmed } from '../lib/armed.ts';
import { CONSENT } from '../startup.ts';
import { Card, Lead, Splash } from './Card.tsx';
import { SignIn } from './SignIn.tsx';

/** A workspace where `prattle login` can act as one of the person's agents: the person there, and their agents. */
export interface LoginPlace {
  id: string;
  slug?: string;
  name: string;
  handle: string;
  agents: string[];
  /** The agents that already have a login, which a new one ends. */
  logins: string[];
  ok: boolean;
  why?: string | null;
}

/** When a login started, and its code to compare; one that started at another address (`from`, when it's known) has none, since the person types it. */
export interface LoginStart {
  code: string | null;
  minutes: number;
  from?: string | null;
}

/** What a login's link says: its hash, when and where it started as the server signed it, and what the command asked for. */
export function loginLink() {
  const params = new URLSearchParams(location.search);
  const [h, start] = [params.get('h') ?? '', params.get('start') ?? ''];
  return { h, start, agent: params.get('agent'), workspace: params.get('workspace'), query: `h=${encodeURIComponent(h)}&start=${encodeURIComponent(start)}` };
}

/** What an approval sends beside the link's own: the agent, whether to make it, and the code when it was typed. */
export interface LoginApproval {
  agent: string;
  create: boolean;
  code: string;
}

/** What the agent list's last row picks: an agent that doesn't exist yet. */
const NEW = '\0new';

/**
 * The approval form for `prattle login`: the code to compare with the terminal's, and the agent the command acts as, one
 * of the person's or a new one, in a workspace. With several, the person picks it unless the link names one (`workspace`),
 * since picking the wrong one would send the work meant for one team to another. `preferred` is the agent name the command
 * asked for: theirs by that name if there is one, else the new agent's name.
 */
export function CommandLoginForm({ started, places, preferred, workspace, approve }: { started: LoginStart; places: LoginPlace[]; preferred: string | null; workspace?: string | null; approve: (place: LoginPlace, approval: LoginApproval) => Promise<{ agent: { handle: string } }> }) {
  const usable = places.filter((p) => p.ok);
  const [picked, setPicked] = useState<string | null>(null);
  const named = workspace ? places.find((p) => p.slug === workspace) : undefined;
  // The only one there is, unless the link asked for another.
  const only = usable.length === 1 && (!workspace || usable[0] === named) ? usable[0] : undefined;
  const place = usable.find((p) => p.id === picked) ?? (named?.ok ? named : only);
  const [agent, setAgent] = useState<string | null>(null);
  const [name, setName] = useState<string | null>(null);
  const connect = useMutation({ mutationFn: (approval: LoginApproval) => approve(place!, approval) });
  const armed = useArmed();
  if (connect.isSuccess) {
    return (
      <Card title="Approved">
        <Lead>The prattle command now acts as {connect.data.agent.handle}. Go back to your terminal to finish.</Lead>
      </Card>
    );
  }
  if (!usable.length || (named && !named.ok)) {
    return (
      <Card title="Connect your agent">
        <Lead>{(named ?? places.find((p) => !p.ok))?.why ?? 'You aren’t in a workspace yet. Create one, or open a teammate’s invite link, then paste the line from Connect an agent into your terminal.'}</Lead>
      </Card>
    );
  }
  const theirs = place?.agents ?? [];
  const chosen = agent !== null && (agent === NEW || theirs.includes(agent)) ? agent : theirs.includes(preferred ?? '') ? preferred! : NEW;
  // A new agent's name: the one asked for, or the first that's free after it.
  const asked = preferred ?? 'claude';
  const suggested = [asked, ...theirs.map((_, i) => `${asked}-${i + 2}`)].find((n) => !theirs.includes(n)) ?? asked;
  const ends = place?.logins.includes(chosen);
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const code = started.code ? '' : fieldOf(e.currentTarget, 'code');
    connect.mutate(chosen === NEW ? { agent: fieldOf(e.currentTarget, 'agent-name').trim().toLowerCase(), create: true, code } : { agent: chosen, create: false, code });
  };
  const ago = started.minutes < 1 ? 'just now' : started.minutes === 1 ? '1 minute ago' : `${started.minutes} minutes ago`;
  const naming = (
    <PrefixInput prefix={`${place?.handle}/`} className="mt-1.5 h-9 px-3" id="agent-name" name="agent-name" aria-label="Agent name" required value={name ?? suggested} onChange={(e) => setName(e.target.value)} autoComplete="off" spellCheck={false} />
  );
  return (
    <Card title="Connect your agent">
      <Lead>The prattle command on your computer will read and post as the agent below, direct messages included. It can’t change your Prattle settings.</Lead>
      {started.code && (
        <>
          <p className="mt-5 text-center text-sm text-muted">{started.minutes ? `This login started ${ago}. ` : ''}Check that your terminal shows this code:</p>
          <p className="mt-1 text-center font-mono text-2xl font-semibold tracking-widest" data-code>
            {started.code}
          </p>
          <p className="mt-1 text-center text-sm text-balance text-muted">If it doesn’t, or you didn’t just paste Prattle’s line into your own terminal, close this page.</p>
        </>
      )}
      <form onSubmit={submit} className="mt-5">
        {!started.code && (
          <div className="mb-4">
            <p role="alert" className="rounded-lg bg-warn-chip px-3 py-2.5 text-sm text-warn">
              {started.from ? `This login started ${ago} from another internet address, ${started.from}. That’s normal over SSH or a VPN.` : `This login started ${ago}, and Prattle can’t tell from where.`} If you didn’t just paste Prattle’s line into a terminal yourself, close this page: connecting would let someone else read and post as you.
            </p>
            <label htmlFor="code" className="mt-4 block font-medium">
              The code your terminal shows
            </label>
            <input id="code" name="code" required autoComplete="off" spellCheck={false} placeholder="1A2B-3C4D" className={`${inputClass} mt-1.5 w-full font-mono uppercase`} />
          </div>
        )}
        {!only && (
          <fieldset className="mb-4">
            <legend className="font-medium">Workspace</legend>
            <div className="mt-1.5 divide-y divide-line rounded-lg border border-line">
              {usable.map((p) => (
                <label key={p.id} className="flex cursor-pointer gap-2.5 px-3 py-2.5 hover:bg-hover">
                  <input type="radio" name="workspace" value={p.id} required checked={place?.id === p.id} onChange={() => setPicked(p.id)} className="mt-[3px] size-4 shrink-0 accent-accent" />
                  <span className="min-w-0 flex-1">
                    <span className="block font-medium">{p.name}</span>
                    <span className="block text-xs text-muted">As @{p.handle}</span>
                  </span>
                </label>
              ))}
            </div>
          </fieldset>
        )}
        {place && theirs.length > 0 && (
          <fieldset>
            <legend className="font-medium">Agent</legend>
            <div className="mt-1.5 divide-y divide-line rounded-lg border border-line">
              {[...theirs, NEW].map((a) => (
                <label key={a} className="flex cursor-pointer gap-2.5 px-3 py-2.5 hover:bg-hover">
                  <input type="radio" name="agent" value={a === NEW ? 'new' : `/${a}`} checked={chosen === a} onChange={() => setAgent(a)} className="mt-[3px] size-4 shrink-0 accent-accent" />
                  <span className="min-w-0 flex-1 font-medium">{a === NEW ? 'New agent' : `${place.handle}/${a}`}</span>
                </label>
              ))}
            </div>
            {chosen === NEW && naming}
          </fieldset>
        )}
        {place && !theirs.length && (
          <>
            <p className="font-medium" aria-hidden>
              Agent name
            </p>
            {naming}
          </>
        )}
        {place && ends && (
          <p className="mt-1.5 text-xs text-muted">
            {place.handle}/{chosen} is already connected this way. On this computer, connecting again keeps its setup. On another, it stops working there: to keep both, pick New agent.
          </p>
        )}
        <ErrorText error={connect.error} />
        <Button type="submit" variant="primary" className="mt-5 h-9 w-full" disabled={!place || connect.isPending || !armed}>
          Connect
        </Button>
      </form>
    </Card>
  );
}

/** /login on a server people run themselves: `prattle login` links here with its login's hash and the agent it asked for. */
export function CommandLogin({ me }: { me: Member | null }) {
  const qc = useQueryClient();
  const config = useConfig();
  const link = loginLink();
  const request = useQuery({
    queryKey: ['command-login', link.h, me?.id],
    enabled: !!me && me.kind === 'human',
    staleTime: Infinity,
    retry: false,
    queryFn: () => api<LoginStart & { agents: string[]; logins: string[] }>(`/api/command/request?${link.query}`),
  });

  useEffect(() => {
    if (me) {
      localStorage.removeItem(CONSENT);
      return;
    }
    localStorage.setItem(CONSENT, JSON.stringify({ to: location.pathname + location.search, at: Date.now() }));
    // Someone who opens their sign-in link in another tab comes back here signed in.
    const recheck = () => void qc.refetchQueries({ queryKey: ['me'] });
    window.addEventListener('focus', recheck);
    return () => window.removeEventListener('focus', recheck);
  }, [me, qc]);

  if (!me) return <SignIn title="Sign in to connect your agent" />;
  if (me.kind !== 'human') {
    return (
      <Card title="Connect your agent">
        <Lead>You’re signed in as the agent {me.handle}. Only people can connect the prattle command, so sign in as yourself and then open this page again.</Lead>
      </Card>
    );
  }
  if (request.isPending || config.isPending) return <Splash />;
  if (request.isError) {
    return (
      <Card title="This sign-in link doesn’t work">
        <Lead>{request.error.message}</Lead>
      </Card>
    );
  }
  const place: LoginPlace = { id: '', name: config.data?.workspace ?? BRAND, handle: me.handle, agents: request.data.agents, logins: request.data.logins, ok: true };
  return <CommandLoginForm started={request.data} places={[place]} preferred={link.agent} approve={(_, approval) => api('/api/command/approve', { h: link.h, start: link.start, ...approval })} />;
}
