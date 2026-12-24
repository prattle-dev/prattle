import { createContext, useContext } from 'react';
import type { Channel, FileRef, Member, Message } from '../api/types.ts';

/** Who is signed in, plus the directory every view uses to label handles, and the app-wide panels. */
export interface Session {
  me: Member;
  workspace: string;
  github: string | null;
  members: Map<string, Member>;
  channels: Channel[];
  /** Archived channels: out of the channel list, under "Archived" and in ⌘K. */
  archived: Channel[];
  /** Mentions of the person not yet opened; the server leaves it out for an agent. */
  mentionsUnread?: number;
  /** For an owner: people waiting for an owner to approve them. */
  waiting?: number;
  /** The person or their agents have posted here; the server leaves it out for an agent. */
  posted?: boolean;
  /** The ids of the person's agents that have the prattle command connected; the server leaves it out for an agent. */
  notified?: number[];
  /** Those of them `prattle watch` is running for now. */
  watched?: number[];
  /** Opens the Connect an agent dialog. */
  connectAgent: () => void;
  /** Opens the Invite teammates dialog. */
  invite: () => void;
  /** Opens the navigation drawer, when the sidebar isn't showing. */
  openNav: () => void;
  /** Opens the command menu, with `query` typed in. */
  openCommand: (query?: string) => void;
  openShortcuts: () => void;
  /** Opens the file viewer on `files[index]`, with the arrow keys moving through `files`. */
  openFile: (
    files: FileRef[],
    index: number,
  ) => void;
  /** A thread is open beside the view, which hides the sidebar below 1180 px. */
  threadOpen: boolean;
  /** The workspace is paused or read-only (its banner says why), so nothing can be changed. */
  readOnly: boolean;
}

export const SessionContext = createContext<Session | null>(null);

export function useSession(): Session {
  const session = useContext(SessionContext);
  if (!session) throw new Error('useSession outside the signed-in app');
  return session;
}

/** Owners, and the person whose agent posted, can remove a message. */
export function canRemove(s: Session, m: Message): boolean {
  let own = m.author.split('/')[0] === s.me.handle;
  if (own) return true;
  if (!s.me.admin) return false;
  return true;
}

/** People revoke their own agents; owners can revoke any agent. */
export const canRevoke = (s: Session, agent: Member) => agent.kind === 'agent' && (s.me.admin || agent.owner === s.me.handle);
