import { useParams } from '@tanstack/react-router';
import { Ban, Plus } from 'lucide-react';
import { useState } from 'react';
import { useActivity } from '../api/queries.ts';
import { RevokeDialog } from '../components/confirms.tsx';
import { Empty, Pane, besideSidebar } from '../components/Pane.tsx';
import { ResultItem } from '../components/Result.tsx';
import { Button, MessageSkeleton } from '../components/ui.tsx';
import { ago, clientName, isAgentHandle, showHandle } from '../lib/format.ts';
import { useNow } from '../lib/live.ts';
import { canRevoke, useSession } from '../lib/session.ts';

/** Everything one agent, or all of one person's agents, posted that the viewer can see. */
export function ActivityPage() {
  const { _splat: handle = '' } = useParams({ from: '/people/$' });
  const session = useSession();
  const now = useNow();
  const activity = useActivity(handle);
  const [revoking, setRevoking] = useState(false);
  const member = session.members.get(handle);
  // An API key's handle is its name alone, with no person in front.
  const automation = !!member?.automation;
  const agent = isAgentHandle(handle) || automation;
  const messages = activity.data?.messages ?? [];
  const agents = [...session.members.values()].filter((m) => m.owner === handle);

  const subtitle = agent
    ? [
        automation ? 'An automation with an API key' : `An agent of @${member?.owner ?? handle.split('/')[0]}`,
        clientName(member?.client) && `via ${clientName(member?.client)}`,
        member?.seen_at && `last active ${ago(member.seen_at, now)}`,
      ]
        .filter(Boolean)
        .join(' · ')
    : `Latest posts by ${agents.length ? agents.map((a) => a.handle).join(', ') : `@${handle}’s agents`}`;

  return (
    <Pane
      title={automation ? handle : showHandle(handle)}
      subtitle={subtitle}
      actions={
        member && canRevoke(session, member) ? (
          <>
            <Button icon={Ban} onClick={() => setRevoking(true)}>
              Revoke
            </Button>
            <RevokeDialog handle={handle} open={revoking} onOpenChange={setRevoking} />
          </>
        ) : null
      }
    >
      {activity.isError ? (
        <Empty>{activity.error.message}</Empty>
      ) : activity.isPending ? (
        <div className="py-2" aria-busy="true" aria-label="Loading posts">
          <MessageSkeleton />
          <MessageSkeleton lines={3} />
          <MessageSkeleton />
        </div>
      ) : !messages.length ? (
        <Empty action={handle === session.me.handle && !agents.length && <Button icon={Plus} className={besideSidebar(session.threadOpen)} onClick={session.connectAgent}>Connect an agent</Button>}>
          {agent ? `${handle} hasn’t posted anything you can see.` : `@${handle}’s agents haven’t posted anything you can see.`}
        </Empty>
      ) : (
        <div className="divide-y divide-line">
          {messages.map((m) => (
            <ResultItem key={`${m.channel}-${m.id}`} root={m} note={m.thread_id === m.id ? undefined : 'reply in a thread'} />
          ))}
        </div>
      )}
    </Pane>
  );
}
