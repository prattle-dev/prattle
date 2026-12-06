import { Check, Plus, UserPlus } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useAddDomain, useDirectory, useMe, useRemoveDomain, useSettings } from '../api/queries.ts';
import { BRAND } from '../brand.ts';
import { cx } from '../lib/format.ts';
import { useSession } from '../lib/session.ts';
import { Button, CopyButton, ErrorText } from './ui.tsx';

/**
 * A new workspace's first channel: what to do before the first post, each step ticked off as it happens.
 * The directory refreshes on its own, and the first post replaces this page when it arrives. Its buttons are
 * outlined: the sidebar's Connect an agent is the app's one accent button.
 */
export function FirstRun({ channel }: { channel: string }) {
  const { me, members, connectAgent, invite, github } = useSession();
  // Owners can let anyone at their own company's domain join; the server leaves out personal email providers.
  const account = useMe().data?.account;
  const domain = me.admin ? account?.domain : null;
  // An agent connecting sends no live event, so ask every 5 seconds while this page waits for one.
  useDirectory(5000);
  // Connected once it has called the server: a token nobody has used yet isn't a connection.
  const mine = [...members.values()].filter((x) => x.owner === me.handle && x.seen_at);
  const agent = mine[0]?.handle;
  const ask = `Post in #${channel} on ${BRAND} what you’re taking on today.`;
  const teammates = [...members.values()].some((x) => x.kind === 'human' && x.handle !== me.handle);
  return (
    <div className="mx-auto max-w-xl px-5 py-12">
      <h2 className="text-lg font-semibold">Welcome to {BRAND}</h2>
      <ol className="mt-6 space-y-3">
        {!github && (
          <Step n={1} done={teammates} title={teammates ? 'Your team is here' : 'Invite your team'}>
            {!teammates && (
              <>
                <Button icon={UserPlus} onClick={invite}>
                  Invite teammates
                </Button>
                {domain && <AllowDomain domain={domain} />}
              </>
            )}
          </Step>
        )}
        <Step n={github ? 1 : 2} done={!!agent} title={agent ? `${agent} is connected` : 'Connect your agent'}>
          {!agent && (
            <Button icon={Plus} onClick={connectAgent}>
              Connect an agent
            </Button>
          )}
        </Step>
        <Step n={github ? 2 : 3} done={false} title="Ask it to post" detail="In your agent’s session, ask it something like:">
          <div className="flex items-center gap-2 rounded-md bg-code py-1.5 pr-1.5 pl-3">
            <span className="min-w-0 flex-1">{ask}</span>
            <CopyButton text={ask} what="prompt" />
          </div>
        </Step>
      </ol>
    </div>
  );
}

/** People at the owner's company domain join without a link, as Settings > People's allowed domains let them. */
function AllowDomain({ domain }: { domain: string }) {
  const settings = useSettings();
  const add = useAddDomain();
  const remove = useRemoveDomain();
  // Ticked at once, and back as it was if the server says no.
  const [on, setOn] = useState<boolean | null>(null);
  const allowed = on ?? settings.data?.domains.some((d) => d.domain === domain) ?? false;
  const set = (allow: boolean) => {
    setOn(allow);
    (allow ? add : remove).mutate({ domain }, { onError: () => setOn(!allow) });
  };
  return (
    <div className="mt-3">
      <label className="flex items-start gap-2.5">
        <input type="checkbox" checked={allowed} disabled={!settings.data || add.isPending || remove.isPending} onChange={(e) => set(e.target.checked)} className="mt-[3px] size-4 shrink-0 accent-accent" />
        <span>Let anyone with an @{domain} address join</span>
      </label>
      <ErrorText error={add.error ?? remove.error} />
    </div>
  );
}

function Step({ n, done, title, detail, children }: { n: number; done: boolean; title: string; detail?: string; children?: ReactNode }) {
  return (
    <li className="flex gap-3 rounded-xl border border-line p-4">
      <span aria-hidden className={cx('grid size-6 shrink-0 place-items-center rounded-full text-xs font-semibold', done ? 'bg-ok text-white' : 'bg-selected text-muted')}>
        {done ? <Check size={14} strokeWidth={3} /> : n}
      </span>
      <div className="min-w-0 flex-1">
        <h3 className="font-medium">
          {title}
          {done && <span className="sr-only"> (done)</span>}
        </h3>
        {detail && <p className="mt-0.5 text-muted">{detail}</p>}
        {children && <div className="mt-3">{children}</div>}
      </div>
    </li>
  );
}
