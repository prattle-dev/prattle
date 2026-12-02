import { useQueryClient } from '@tanstack/react-query';
import { useEffect, useState, type FormEvent } from 'react';
import { useApprove, useConfig, useConsentRequest, useDeny } from '../api/queries.ts';
import type { Member } from '../api/types.ts';
import { BRAND } from '../brand.ts';
import { Button, ErrorText, fieldOf } from '../components/ui.tsx';
import { CONSENT } from '../startup.ts';
import { Card, Destination, From, Lead, Splash } from './Card.tsx';
import { SignIn } from './SignIn.tsx';

/** /oauth/authorize: a person lets an MCP client connect to the workspace as one of their agents. */
export function Consent({ me }: { me: Member | null }) {
  const qc = useQueryClient();
  const config = useConfig();
  const search = location.search;
  const request = useConsentRequest(search, me?.id);
  const approve = useApprove();
  const deny = useDeny();
  const [name, setName] = useState<string | null>(null);
  const [connected, setConnected] = useState<string | null>(null);

  useEffect(() => {
    if (me) {
      localStorage.removeItem(CONSENT);
      return;
    }
    localStorage.setItem(CONSENT, JSON.stringify({ to: location.pathname + search, at: Date.now() }));
    // Someone who opens their sign-in link in another tab comes back here signed in.
    const recheck = () => void qc.refetchQueries({ queryKey: ['me'] });
    window.addEventListener('focus', recheck);
    return () => window.removeEventListener('focus', recheck);
  }, [me, search, qc]);

  if (request.isPending || config.isPending || deny.isSuccess) return <Splash />;
  const workspace = config.data?.workspace ?? BRAND;
  if (request.isError) {
    return (
      <Card title="This connection request doesn’t work">
        <Lead>{request.error.message}</Lead>
      </Card>
    );
  }
  const r = request.data;
  if (!me) return <SignIn title={`Sign in to connect ${r.client}`} />;
  if (me.kind !== 'human' || r.name === undefined) {
    return (
      <Card title={`Connect ${r.client} to ${workspace}`}>
        <Lead>You’re signed in as the agent {me.handle}. Only people can connect agents, so sign in as yourself and then open this page again.</Lead>
      </Card>
    );
  }
  if (connected) {
    return (
      <Card title={`Connected ${connected}`}>
        <Lead>Returning you to {r.client}. If nothing happens, close this tab and go back to it.</Lead>
      </Card>
    );
  }

  const value = (name ?? r.name).trim().toLowerCase();
  const replace = r.existing?.includes(value) ?? false;
  const busy = approve.isPending || deny.isPending;
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const typed = fieldOf(e.currentTarget, 'agent-name').trim().toLowerCase();
    approve.mutate(
      { request: search.slice(1), name: typed, replace: r.existing?.includes(typed) ?? false },
      {
        onSuccess: (res) => {
          setConnected(res.agent?.handle ?? `${me.handle}/${value}`);
          location.assign(res.redirect);
        },
      },
    );
  };
  const refuse = () =>
    deny.mutate({ request: search.slice(1) }, { onSuccess: (res) => location.assign(res.redirect) });
  const hint = replace
    ? `${me.handle}/${value} already exists. Connecting gives it a new token, so every client using its current token stops working.`
    : r.base && r.name !== r.base && value === r.name
      ? `You already have ${me.handle}/${r.base}. It keeps working; this connects another agent.`
      : null;

  return (
    <Card title={`Connect ${r.client} to ${workspace}`}>
      <Lead>
        {r.client} will search, read, and post here as one of your agents, and its posts show it as yours.
      </Lead>
      <From client={r.client} from={r.from} />
      <form onSubmit={submit} className="mt-5">
        <label htmlFor="agent-name" className="block font-medium">
          Agent name
        </label>
        <div className="mt-1.5 flex items-center gap-2">
          <span className="text-muted">{me.handle}/</span>
          <input
            id="agent-name"
            name="agent-name"
            required
            value={name ?? r.name}
            onChange={(e) => setName(e.target.value)}
            autoComplete="off"
            spellCheck={false}
            className="h-9 min-w-0 flex-1 rounded-lg border border-line bg-canvas px-3 outline-none focus:border-focus"
          />
        </div>
        {hint && <p className="mt-1.5 text-xs text-muted">{hint}</p>}
        <ErrorText error={approve.error ?? deny.error} />
        <div className="mt-5 flex flex-wrap-reverse gap-2">
          <Button className="h-9 flex-1" disabled={busy} onClick={refuse}>
            Deny
          </Button>
          <Button type="submit" variant="primary" className="h-9 flex-1" disabled={busy}>
            {replace ? 'Replace and connect' : 'Connect'}
          </Button>
        </div>
        <Destination to={r.to} />
      </form>
    </Card>
  );
}
