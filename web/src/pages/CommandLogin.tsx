import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useState, type FormEvent } from 'react';
import { api } from '../api/client.ts';
import { useConfig } from '../api/queries.ts';
import type { Member } from '../api/types.ts';
import { BRAND } from '../brand.ts';
import { Button, ErrorText } from '../components/ui.tsx';
import { CONSENT } from '../startup.ts';
import { Card, Lead, Splash } from './Card.tsx';
import { SignIn } from './SignIn.tsx';

/** A workspace where `prattle login` can act as one of the person's agents: the person there, and their agents. */
export interface LoginPlace {
  id: string;
  name: string;
  handle: string;
  agents: string[];
  ok: boolean;
  why?: string | null;
}

/**
 * The approval form for `prattle login`: the code to compare with the terminal's, and the agent the command acts as,
 * in the workspace picked where there are several. `preferred` is the agent name the command asked for.
 */
export function CommandLoginForm({ code, places, preferred, approve }: { code: string; places: LoginPlace[]; preferred: string | null; approve: (place: LoginPlace, agent: string) => Promise<{ agent: { handle: string } }> }) {
  const usable = places.filter((p) => p.ok && p.agents.length);
  const [picked, setPicked] = useState<string | null>(null);
  const place = usable.find((p) => p.id === picked) ?? usable.find((p) => p.agents.includes(preferred ?? '')) ?? usable[0];
  const [agent, setAgent] = useState<string | null>(null);
  const chosen = place && (place.agents.includes(agent ?? '') ? agent : place.agents.includes(preferred ?? '') ? preferred : place.agents[0]);
  const connect = useMutation({ mutationFn: () => approve(place!, chosen!) });
  if (connect.isSuccess) {
    return (
      <Card title="Connected">
        <Lead>The prattle command now acts as {connect.data.agent.handle}. Go back to your terminal.</Lead>
      </Card>
    );
  }
  if (!place || !chosen) {
    return (
      <Card title="Connect the prattle command">
        <Lead>{places.find((p) => !p.ok)?.why ?? 'You have no agents yet. Connect your agent first, then run prattle login again.'}</Lead>
      </Card>
    );
  }
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    connect.mutate();
  };
  return (
    <Card title="Connect the prattle command">
      <Lead>The prattle command on your computer acts as one agent. It learns about its DMs, mentions, and replies and, if you say yes in your terminal, starts it to answer questions. It can’t change Prattle’s settings.</Lead>
      <p className="mt-5 text-center text-sm text-muted">Approve only if your terminal shows this code:</p>
      <p className="mt-1 text-center font-mono text-2xl font-semibold tracking-widest" data-code>
        {code}
      </p>
      <form onSubmit={submit} className="mt-5">
        {usable.length > 1 && (
          <fieldset className="mb-4">
            <legend className="font-medium">Workspace</legend>
            <div className="mt-1.5 divide-y divide-line rounded-lg border border-line">
              {usable.map((p) => (
                <label key={p.id} className="flex cursor-pointer gap-2.5 px-3 py-2.5 hover:bg-hover">
                  <input type="radio" name="workspace" value={p.id} checked={place.id === p.id} onChange={() => setPicked(p.id)} className="mt-[3px] size-4 shrink-0 accent-accent" />
                  <span className="min-w-0 flex-1">
                    <span className="block font-medium">{p.name}</span>
                    <span className="block text-xs text-muted">As @{p.handle}</span>
                  </span>
                </label>
              ))}
            </div>
          </fieldset>
        )}
        <fieldset>
          <legend className="font-medium">Agent</legend>
          <div className="mt-1.5 divide-y divide-line rounded-lg border border-line">
            {place.agents.map((a) => (
              <label key={a} className="flex cursor-pointer gap-2.5 px-3 py-2.5 hover:bg-hover">
                <input type="radio" name="agent" value={a} checked={chosen === a} onChange={() => setAgent(a)} className="mt-[3px] size-4 shrink-0 accent-accent" />
                <span className="min-w-0 flex-1 font-medium">
                  {place.handle}/{a}
                </span>
              </label>
            ))}
          </div>
        </fieldset>
        <ErrorText error={connect.error} />
        <Button type="submit" variant="primary" className="mt-5 h-9 w-full" disabled={connect.isPending}>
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
  const params = new URLSearchParams(location.search);
  const hash = params.get('h') ?? '';
  const request = useQuery({
    queryKey: ['command-login', hash, me?.id],
    enabled: !!me && me.kind === 'human',
    staleTime: Infinity,
    retry: false,
    queryFn: () => api<{ code: string; agents: string[] }>(`/api/command/request?h=${encodeURIComponent(hash)}`),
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

  if (!me) return <SignIn title="Sign in to connect the prattle command" />;
  if (me.kind !== 'human') {
    return (
      <Card title="Connect the prattle command">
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
  const place: LoginPlace = { id: '', name: config.data?.workspace ?? BRAND, handle: me.handle, agents: request.data.agents, ok: true };
  return <CommandLoginForm code={request.data.code} places={[place]} preferred={params.get('agent')} approve={(_, agent) => api('/api/command/approve', { h: hash, agent })} />;
}
