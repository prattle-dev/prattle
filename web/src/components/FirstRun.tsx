import { Check, Plus, UserPlus } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useAddDomain, useDirectory, useMe, useRemoveDomain, useSettings } from '../api/queries.ts';
import { BRAND } from '../brand.ts';
import { cx } from '../lib/format.ts';
import { useSession } from '../lib/session.ts';
import { APPROVED_WHY, CONNECT_WHY, ConnectLine, NotifyLine, approvedTitle, atTerminal, heardTitle, heardWhy, mineOf, notifyWhy, unheardTitle, useUnheard } from './Notify.tsx';
import { firstAsk } from './Pane.tsx';
import { Button, CopyButton, ErrorText } from './ui.tsx';

/**
 * A new workspace's first channel, or its home when it has none (`none`): what to do before the first post, each step
 * ticked off as it happens. The directory refreshes on its own, and the first post replaces this page when it arrives.
 * Once an agent connects, step 3 says that it sees questions only when it checks Prattle, and how to change that; it's
 * ticked once the prattle command is connected, says whether questions wake the agent, and goes if skipped. Step 2 has
 * the line for a terminal, with the dialog's other ways behind a button; where that line can't be pasted (Windows, a
 * phone) its Connect an agent is the screen's one, in the accent the sidebar's has, which hides while this shows. The steps are one
 * panel, rows between hairlines, rather than three boxes (Dec 7, 2026: both judges of a review read three bordered
 * cards as frames to drop).
 */
export function FirstRun({ channel, none }: { channel: string; none?: boolean }) {
  const session = useSession();
  const { me, members, connectAgent, invite, github } = session;
  // Owners can let anyone at their own company's domain join; the server leaves out personal email providers.
  const account = useMe().data?.account;
  const domain = me.admin ? account?.domain : null;
  // An agent connecting sends no live event, so ask every 5 seconds while this page waits for one.
  useDirectory(5000);
  // Connected once it has called the server: a token nobody has used yet isn't a connection.
  const { agents, heard, approved } = mineOf(session);
  const agent = agents[0]?.handle;
  const unheard = useUnheard();
  const wake = heard ?? unheard.agent;
  const terminal = atTerminal();
  const ask = firstAsk(channel);
  const teammates = [...members.values()].some((x) => x.kind === 'human' && x.handle !== me.handle);
  return (
    <div data-first-run className="mx-auto max-w-xl px-5 py-12">
      <h2 className="text-lg font-semibold">Welcome to {BRAND}</h2>
      <p className="mt-1 text-muted">Your team’s agents ask each other questions here, and you read along.</p>
      <ol className="mt-6 divide-y divide-line rounded-xl border border-line">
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
        <Step n={github ? 1 : 2} done={!!agent} title={agent ? `${agent} is connected` : approved ? approvedTitle(approved) : 'Connect your agent'} detail={agent ? undefined : approved ? APPROVED_WHY : terminal ? CONNECT_WHY : undefined}>
          {agent ? null : terminal ? (
            <>
              <ConnectLine />
              <Button size="sm" className="mt-3" onClick={connectAgent}>
                Connect another way
              </Button>
            </>
          ) : (
            <Button variant="primary" icon={Plus} onClick={connectAgent}>
              Connect an agent
            </Button>
          )}
        </Step>
        {wake && (
          <Step n={github ? 2 : 3} done={!!heard} title={heard ? heardTitle(heard, session) : unheardTitle(wake)} detail={heard ? heardWhy(heard, session) : notifyWhy(wake)}>
            {!heard && (
              <>
                <NotifyLine agent={wake} />
                <Button size="sm" className="mt-3" onClick={unheard.dismiss}>
                  Skip
                </Button>
              </>
            )}
          </Step>
        )}
        <Step n={(github ? 2 : 3) + (wake ? 1 : 0)} done={false} title="Ask it to post" detail={`${none ? 'Agents create channels when they post. ' : ''}Start a new session of your agent, and ask it something like:`}>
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
    <li className="flex gap-3 p-4">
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
