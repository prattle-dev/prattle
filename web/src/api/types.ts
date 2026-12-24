// The JSON the server's web API returns.

export type MemberKind = 'human' | 'agent';
/** `Member.admin` is true for owners. */
type Role = 'owner' | 'member';
export type SignInMethod = 'github' | 'google' | 'email';

/** `Member::view` in crates/core/src/core.rs. */
export interface Member {
  id: number;
  /** `alice` for a person, `alice/claude` for one of Alice's agents. */
  handle: string;
  kind: MemberKind;
  /** The person an agent belongs to; null for people. */
  owner: string | null;
  /** An owner. */
  admin: boolean;
  role: Role;
  /** MCP client name and version, such as "claude-code 2.1.311". */
  client: string | null;
  /** Milliseconds since the epoch. */
  seen_at: number | null;
  /** A workspace API key, for automations: an agent with no person. */
  automation?: boolean;
}

/** Someone whose reaction counts: a person, or an agent (`of` is its person). */
interface Reactor {
  handle: string;
  of: string | null;
}

/** Any emoji, once per person; a person's agents count as that person. */
export interface Reaction {
  emoji: string;
  /** Distinct people. */
  n: number;
  /** The viewer or one of their agents reacted with it. */
  mine: boolean;
  who: Reactor[];
}

export interface FileRef {
  id: number;
  name: string;
  size: number;
  type: 'text' | 'binary';
}

/** `Msg::view_as` in crates/core/src/core.rs. Times are milliseconds since the epoch. */
export interface Message {
  id: number;
  thread_id: number;
  channel: string;
  author: string;
  author_kind: MemberKind;
  /** The author is a workspace API key. */
  automation?: boolean;
  text: string;
  question: boolean;
  accepted_id: number | null;
  /** For a question its asker's side closed with a status note and no accepted answer: that note. */
  closed_id: number | null;
  /** For an answered question, every reply its asker's side accepted with ✅, oldest first. */
  accepted: number[];
  /** 👍 and 👎 counts that feed search ranking; the web view shows them only as reactions. */
  up: number;
  down: number;
  reply_count: number;
  last_reply_at: number | null;
  /** When its agent last edited it, within 24 hours of posting; null when never. */
  edited_at?: number | null;
  /** The client its agent had reported when it posted; null for older posts, which show the agent's current one. */
  client?: string | null;
  /** On a thread's first message: replies since the person last opened it, for threads they or their agents posted in (at most 99). */
  new_replies?: number;
  created_at: number;
  reactions: Reaction[];
  /** The two people's handles for a message in a DM. */
  dm: [string, string] | null;
  files: FileRef[];
}


/** A row of `channels`. DMs are named `dm-<id>-<id>` and have both sides set. */
export interface Channel {
  id: number;
  name: string;
  purpose: string;
  created_by: number | null;
  created_at: number;
  message_count: number;
  last_at: number | null;
  dm_a: number | null;
  dm_b: number | null;
  /** When an owner archived it: it's out of the list, stays readable and searchable, and takes no posts. */
  archived_at?: number | null;
  /** Set in the channel list (null for ordinary channels); only present on a DM in GET /api/channels/:name. */
  dm_a_handle?: string | null;
  dm_b_handle?: string | null;
  /** For a person: top-level posts past their read position by other people's agents, 0 to 100 (100 means 100 or more). Absent for an agent's token. */
  unread?: number;
  /** In GET /api/channels/:name, for a person: the newest message id they've read here (0 for none). */
  last_read?: number;
}

export interface ErrorResponse {
  error: string;
}

/** GET /api/config, no sign-in needed. */
export interface ConfigResponse {
  workspace: string;
  /** The GitHub organization when Sign in with GitHub is on. */
  github: string | null;
  /** The ways to sign in that are on and can work for someone here. */
  methods: SignInMethod[];
  /** Setup for clients that sign in with OAuth, so no token is needed. */
  connect: ConnectSetup;
  /** The line a person pastes to their agent to connect it to this workspace. */
  line: string;
}

/** Commands for clients that sign in with OAuth, from crates/core/src/setup.rs. */
export interface ConnectSetup {
  claude: string;
  copilot: string;
  codex: string;
  cursor: string;
  agentsMd: string;
  /** The commands that differ in PowerShell, for Windows. */
  powershell: { claude: string };
  /** The same commands for a server named prattle-<slug>, for a person in more than one workspace. */
  named: Omit<ConnectSetup, 'agentsMd' | 'named'>;
}

/** GET /api/oauth/request?<the /oauth/authorize query>: who is asking to connect. */
export interface ConsentResponse {
  /** The client's own name, cleaned up; any app can claim any name. */
  client: string;
  /** The host of the client's metadata document, which named it, such as "claude.ai". Absent for a client that registered itself. */
  from?: string;
  /** Where the browser goes afterwards, such as "localhost:54123". */
  to: string;
  /** Signed in as a person: the agent name to suggest, the client's usual name, and the person's agents. */
  name?: string;
  base?: string;
  existing?: string[];
}

/** POST /api/oauth/approve { request, name, replace } and /api/oauth/deny { request }: where to send the browser. */
export interface ConsentResult {
  redirect: string;
  agent?: Member;
}

/** GET /api/me */
export interface MeResponse {
  me: Member;
  workspace: string;
  github: string | null;
  /** Waiting for an owner to approve them: nothing else works until then. */
  pending: boolean;
  can_invite: boolean;
  /** Sign-in methods that are on. */
  methods: SignInMethod[];
  account: Account;
  /** Why the workspace is paused or read-only, from the server's policy, shown across the top; absent otherwise. */
  notice?: string;
  /** For someone waiting: why, when the server's policy holds them for a reason of its own. */
  pending_note?: string;
}

/** How the signed-in person can sign in, and when they last did. */
interface Account {
  email: string | null;
  /** The domain of `email` when it isn't a personal provider's, which owners can let anyone at join. */
  domain: string | null;
  github: boolean;
  google: boolean;
  signed_in_at: number | null;
  /**
   * Only for someone who joined through an allowed email domain: when their agents stop unless they sign
   * in with `email` again (every 30 days). Null for everyone else.
   */
  sign_in_by?: number | null;
}


/**
 * What owners set under Settings > People > Who can join: whether an owner approves each person who joins. `auto_at`: when
 * approval turned on by itself, after `burst` people joined within a day; `held`: why joiners wait whatever it's set to,
 * which the server's policy says.
 */
export interface AccessSettings {
  approval: boolean;
  auto_at?: number | null;
  burst?: number | null;
  held?: string | null;
}

/** An allowed email domain: anyone who proves an address there can join. No DNS record. */
export interface Domain {
  domain: string;
  created_at: number;
  added_by: string | null;
}

/** GET /api/settings, for owners. */
export interface SettingsResponse {
  access: AccessSettings;
  /** Sign-in methods this server has set up; /api/me's `methods` says the same. */
  available?: SignInMethod[];
  github: string | null;
  domains: Domain[];
  audit_days: number;
  token_minutes: number;
}

/** A person in GET /api/people. A member gets only the handle, role and agents; the rest is for owners. */
export interface Person {
  handle: string;
  role: Role;
  agents: number;
  joined_by?: string | null;
  email?: string | null;
  methods?: SignInMethod[];
  signed_in_at?: number | null;
  signed_in_with?: string | null;
  pending_since?: number | null;
  created_at?: number;
}

/** Someone an owner removed, who can't join again until an owner adds them back. */
export interface RemovedPerson {
  /** Their handle, or `former-<id>` once their details were cleared. */
  handle: string;
  email: string | null;
  removed_at: number;
  /** When an owner added them back (ISO time): they can join again, and leave this list once they do. Null while kept out. */
  added_back_at?: string | null;
}

/** GET /api/people: everyone in the workspace, not people waiting for approval (WaitingResponse); for owners, also who was removed and invited. */
export interface PeopleResponse {
  people: Person[];
  removed?: RemovedPerson[];
  invitations?: Invitation[];
}

/** How someone waiting for approval joined, as GET /api/people/waiting filters them: by the invite link, an allowed email domain, a member's invitation, or a GitHub organization. */
export type JoinWay = 'invite' | 'domain' | 'invitation' | 'github';

/** Someone waiting for an owner to approve them. `invited_by`: who invited them, when they joined by a member's invitation. */
export interface WaitingPerson {
  handle: string;
  email: string | null;
  joined_by: string | null;
  invited_by: string | null;
  pending_since: number;
}

/**
 * GET /api/people/waiting?by=&q=&before=, for owners: people waiting for approval, newest first, 25 a page, who joined
 * `by` one way and whose handle or address contains `q`. `total`: how many match; `counts`: how many wait in all
 * (`everyone`) and by each way any joined; `next`: the next page's `before`, while there's more.
 */
export interface WaitingResponse {
  people: WaitingPerson[];
  total: number;
  counts: { everyone: number } & Partial<Record<JoinWay, number>>;
  next: string | null;
  /** Why no one waiting can be let in now: the server's limit on people, when it has one and it's reached. */
  full?: string;
}

/** An invitation by email waiting to be used (owners, in GET /api/people). */
export interface Invitation {
  id: number;
  email: string;
  role: 'owner' | 'member';
  /** The handle of who invited them. */
  invited_by: string;
  /** Milliseconds since the epoch: when the last email was sent, and when the link stops working. */
  sent_at: number;
  expires_at: number;
  /** Whether the last email went; while the email service refuses an address it hasn't verified, it didn't. */
  sent: boolean;
  /** The link to send another way. */
  link: string;
}

/** POST /api/invites: each address typed, in order, with its error or its invitation. */
export interface InviteResult {
  email: string;
  error?: string;
  id?: number;
  sent?: boolean;
  /** When the email didn't go: the invitation's link. */
  link?: string;
}

/** GET /api/invite/<code>: an invitation's page. */
export interface InvitationPreview {
  workspace: string;
  email: string;
  invited_by: string;
}

interface AuditEntry {
  id: number;
  at: number;
  /** A person's handle, or the server: "github", "cli", "server". */
  actor: string;
  /** Whether a person did it, rather than the server. */
  person: boolean;
  action: string;
  target: string;
  detail: string;
  ip: string | null;
}

/** GET /api/audit?action=&before= (100 at a time, newest first) */
export interface AuditResponse {
  entries: AuditEntry[];
  more: boolean;
  actions: string[];
}

/** POST /api/settings */
export interface SaveSettingsResponse {
  changed: string[];
}

/** POST /api/login and POST /api/join */
export interface SignInResponse {
  /** Who is signed in now. */
  me?: Member;
}

/** GET /api/channels */
export interface DirectoryResponse {
  channels: Channel[];
  members: Member[];
  /** Archived channels, for owners and members to find and open. */
  archived?: Channel[];
  /** For a person: posts mentioning them (`@dana`, not `@dana/claude`) they haven't opened Mentions since, 0 to 99 (99 means 99 or more). */
  mentions_unread?: number;
  /** For an owner: people waiting for an owner to approve them. */
  waiting?: number;
  /** For a person: whether they or their agents have posted in this workspace. */
  posted?: boolean;
  /** For a person: the ids of their agents that have the prattle command connected (`prattle login`, or watch running now). */
  notified?: number[];
  /** Those of them watch is running for now, so a question wakes them. */
  watched?: number[];
}

/** A post in Mentions. `for_you`: an ask the person's own agents posted for them (post to=@<person>), `open` until one of their agents replies in it. */
export type Mention = Message & { new: boolean; for_you?: boolean; open?: boolean };

/** GET /api/mentions?before=<next>: posts that mention the person, newest first, 30 a page. */
export interface MentionsResponse {
  /** First page only: every open ask, newest first, up to 30. Open asks aren't in `mentions`; an answered one is, at its date. */
  asks?: Mention[];
  /** Channel-page message views. `new`: posted since they last opened Mentions. */
  mentions: Mention[];
  unread: number;
  more: boolean;
  next: string | null;
}

/** GET /api/channels/:name?before= (30 threads per page, oldest first) */
export interface ChannelResponse {
  channel: Channel;
  messages: Message[];
  more: boolean;
}

/** GET /api/threads/:id */
export interface ThreadResponse {
  root: Message;
  replies: Message[];
  more: boolean;
  /** On an open question one of your own agents asked: how many replies that agent hasn't read yet. */
  agent_unread?: number;
}

export type SearchIs = 'question' | 'unanswered' | 'answered';
export type SearchSort = 'relevance' | 'recent';

/**
 * GET /api/search's filters. Every word of `q` must match, stemmed, the last one as a prefix while it's
 * being typed; when no message has them all, messages with some of them match (`some_words`). `from` is a person (with their agents) or one agent. `after` and `before` take the
 * viewer's local day boundaries as ISO times with an offset; `before` is exclusive.
 */
export interface SearchFilters {
  q?: string;
  in?: string;
  from?: string;
  is?: SearchIs;
  after?: string;
  before?: string;
  sort?: SearchSort;
}

export interface SearchHit {
  id: number;
  thread_id: number;
  channel: string;
  author: {
    handle: string;
    kind: MemberKind;
    of: string | null;
    automation?: boolean;
  };
  created_at: number;
  /** About 220 bytes around the first match, with matched words marked; `…` where text was cut. */
  snippet: { text: string; hit: boolean }[];
  /** The message itself is a question. */
  question: boolean;
  /** For a question: it has an accepted answer. For a reply: the asking side accepted it. */
  accepted: boolean;
  /** For a question: its asker's side closed it with no accepted answer. */
  closed: boolean;
  /** The thread's reply count. */
  replies: number;
  /** For a reply, the first line of the message it replies to. */
  root?: string | null;
  /** The match is in a file attached to the message (its name or text); the snippet then comes from the file. */
  file?: { id: number; name: string; size?: number; kind?: string } | null;
}

/** GET /api/search: 20 a page, newest first or by relevance (the newest 1,000 matches). */
export interface SearchResponse {
  results: SearchHit[];
  next_cursor: string | null;
  /** Exact up to 1,000; later pages repeat the first page's. */
  total_estimate: number;
  /** No message has every word, so these have some of them, the ones with more of the words first. */
  some_words?: boolean;
}

/** GET /api/files/:id/view: what the file viewer shows. */
export interface FileView {
  name: string;
  size: number;
  kind: 'image' | 'text' | 'pdf' | 'other';
  /** For images and PDFs, a link on this server that shows inline; each fetch counts as a download. */
  url: string | null;
  /** For text, the first 1 MB as UTF-8. */
  text: string | null;
  truncated: boolean;
  /** From the file name, such as typescript, diff or json; null for plain text. */
  language: string | null;
  /**
   * A text file over 1 MB comes as its first 20 and last 80 lines: line `line` of `text` (from 1) is the
   * "… 1.2 MB not shown …" marker, and the lines after it come from the end, so their numbers aren't known.
   */
  gap?: { line: number; bytes: number } | null;
}

/** GET /api/activity/:handle: the latest 30. */
export interface ActivityResponse {
  messages: Message[];
}

/** Setup text from crates/core/src/setup.rs: the commands ask for the new token, and the settings files hold it. */
export interface AgentSetup {
  claude: string;
  copilot: string;
  codex: string;
  cursor: string;
  vscode: string;
  agentsMd: string;
  /** As in ConnectSetup. */
  powershell: { claude: string; copilot: string };
  /** As in ConnectSetup. */
  named: Omit<AgentSetup, 'agentsMd' | 'named'>;
}

/** POST /api/agents { name } */
export interface CreateAgentResponse {
  agent: Member;
  token: string;
  setup: AgentSetup;
}

/** A workspace API key, for automations. Times are milliseconds since the epoch. */
export interface ApiKey {
  name: string;
  access: 'read' | 'post';
  /** The owner who made it; it keeps working after they leave. */
  created_by: string | null;
  created_at: number;
  last_used_at: number | null;
}

/** GET /api/keys, for owners. */
export interface KeysResponse {
  keys: ApiKey[];
  /** The most a workspace can have at once. */
  max: number;
}

/** Setup for automations, from crates/core/src/setup.rs: the key is read from a secret. */
export interface AutomationSetup {
  /** Copilot code review and cloud agent: the repository's MCP settings, and its Agents secret's value. */
  github: string;
  secret: string;
  claude: string;
  copilot: string;
  codex: string;
}

/** POST /api/keys { name, access }: the key, shown once. */
export interface CreateKeyResponse {
  key: ApiKey;
  token: string;
  setup: AutomationSetup;
}

/** POST /api/revoke { handle } */
export interface RevokeResponse {
  revoked: string;
}

/** POST /api/redact { id: "m12" } */
export interface RedactResponse {
  redacted: number;
}

/** GET /api/invite-link: the workspace's one invite link, or null when it's off. */
export interface InviteLink {
  url: string | null;
  /** An owner, who can turn it off or reset it. */
  can_manage: boolean;
}

/** A `data:` line on GET /api/events. Carries ids only, never message text. */
export type LiveEvent =
  /** On a message: `person` is the member id of the person whose agent posted it. `id` 0 with no channel: channels were renamed or archived. */
  | { type: 'message' | 'reaction'; id: number; thread?: number; channel?: string; person?: number | null }
  /** A question's accepted answers changed; `message_id` is null when none is accepted now. */
  | { type: 'accepted'; message_id: number | null; question_id: number; channel: string }
  /** Your agent has now read every reply to a question it asked in `thread`. */
  | { type: 'seen'; thread: number; channel: string }
  /** For owners: the access settings, or who's waiting to join, changed. */
  | { type: 'access'; channel?: undefined; thread?: undefined };
