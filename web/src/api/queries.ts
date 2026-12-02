import { QueryClient, keepPreviousData, useInfiniteQuery, useMutation, useQuery, useQueryClient, type InfiniteData } from '@tanstack/react-query';
import { forgetBrowser } from '../startup.ts';
import { ApiError, api, nullIfSignedOut } from './client.ts';
import type {
  AccessSettings,
  ActivityResponse,
  AuditResponse,
  Channel,
  ChannelResponse,
  ConfigResponse,
  ConsentResponse,
  ConsentResult,
  CreateAgentResponse,
  CreateKeyResponse,
  DirectoryResponse,
  FileView,
  InviteLink,
  InviteResult,
  KeysResponse,
  LiveEvent,
  Member,
  Mention,
  MentionsResponse,
  Message,
  MeResponse,
  PeopleResponse,
  RedactResponse,
  RevokeResponse,
  SaveSettingsResponse,
  SearchFilters,
  SearchResponse,
  SettingsResponse,
  SignInResponse,
  ThreadResponse,
  WaitingResponse,
} from './types.ts';

export const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      staleTime: 30_000,
      // Other 4xx answers (not found, signed out) won't change by asking again. The browser's reads
      // count against the person's own limit of requests a minute in the web view, so a 429 waits. No
      // answer at all (status 0) is tried again, like a 5xx.
      retry: (count, err) => (err instanceof ApiError && err.status > 0 && err.status < 500 ? err.status === 429 && count < 3 : count < 2),
      retryDelay: (count, err) => (err instanceof ApiError && err.status === 429 ? 5000 * 2 ** count : 1000 * 2 ** count),
    },
  },
});

// The session, plus answers no message can change: a file's view and the invite link.
const SESSION = new Set(['me', 'config', 'link', 'workspaces', 'file', 'invite-link']);
/** Everything but the session: what an action can change. Only queries on screen refetch. */
export const refreshContent = (qc: QueryClient) =>
  qc.invalidateQueries({ predicate: (q) => !SESSION.has(String(q.queryKey[0])) });

/**
 * After live events, refetch only what they can have changed: their channels and threads, the
 * channel list for new messages, and lists that cut across channels. A removal names only the
 * message, so it refreshes everything.
 */
export function refreshAfter(qc: QueryClient, events: LiveEvent[]) {
  if (events.some((e) => !e.channel)) return refreshContent(qc);
  const channels = new Set(events.map((e) => e.channel));
  const threads = new Set(events.map((e) => (e.type === 'accepted' ? e.question_id : e.thread)));
  const posted = events.some((e) => e.type === 'message');
  // Only a post in the person's own asks channel (dm-<id>-<id>) opens or closes an ask.
  const asks = events.some((e) => /^dm-(\d+)-\1$/.test(e.channel ?? ''));
  return qc.invalidateQueries({
    predicate: ({ queryKey: [kind, key] }) =>
      kind === 'channel' ? channels.has(key as string) : kind === 'thread' ? threads.has(key as number) : kind === 'directory' ? posted : kind === 'asks' ? asks : !SESSION.has(String(kind)),
  });
}

export const useConfig = () =>
  useQuery({ queryKey: ['config'], queryFn: () => api<ConfigResponse>('/api/config'), staleTime: Infinity });

/** The signed-in person, or null when signed out. */
export const useMe = () => useQuery({ queryKey: ['me'], staleTime: Infinity, queryFn: () => api<MeResponse>('/api/me').catch(nullIfSignedOut) });

/** Channels, DMs and members, for the sidebar and for labeling handles. `poll` asks again every so many ms, while waiting for an agent to connect. */
export const useDirectory = (poll?: number) =>
  useQuery({
    queryKey: ['directory'],
    queryFn: async () => {
      const d = await api<DirectoryResponse>('/api/channels');
      return d;
    },
    refetchInterval: poll ?? false,
  });

// Thread reads sent from this tab, by thread: how many await the server's answer, and the request number when
// the last answer came. A channel page asked for before that may have been counted before the read and arrive
// after it cleared the mark (a thread opened by its link is read before its channel's page comes), so it shows
// no new replies there, as the read left them.
let requests = 0;
const threadReads = new Map<string, { waiting: number; answered: number }>();
function threadKey(
  id: number,
) {
  let key = `/${id}`;
  return key;
}
type AskedPage = ChannelResponse & { asked: number };

function withThreadReads(data: InfiniteData<AskedPage>): InfiniteData<AskedPage> {
  const counted = (p: AskedPage, m: Message) => {
    const read = threadReads.get(
      threadKey(
        m.id,
      ),
    );
    return !read || (!read.waiting && p.asked > read.answered);
  };
  return { ...data, pages: data.pages.map((p) => ({ ...p, messages: p.messages.map((m) => (m.new_replies && !counted(p, m) ? { ...m, new_replies: 0 } : m)) })) };
}

/** Newest page first; each page lists its threads oldest first. */
export const useChannel = (name: string) =>
  useInfiniteQuery({
    queryKey: ['channel', name],
    queryFn: ({ pageParam }) => {
      const asked = ++requests;
      return api<ChannelResponse>(`/api/channels/${encodeURIComponent(name)}${pageParam ? `?before=m${pageParam}` : ''}`).then((p): AskedPage => ({ ...p, asked }));
    },
    initialPageParam: 0,
    getNextPageParam: (last) => (last.more ? last.messages[0]?.id : undefined),
    select: withThreadReads,
  });

/** Thread `id`. */
export const useThread = (id: number | undefined) => {
  let path = `/api/threads/${id}`;
  return useQuery({
    queryKey: threadQueryKey(
      id,
    ),
    queryFn: () => api<ThreadResponse>(path),
    enabled: id !== undefined,
  });
};

/** A thread's query key. */
export const threadQueryKey = (
  id: number | undefined,
) => [
  'thread',
  id,
];

/** The query string for a search, leaving out empty filters. */
const searchQuery = (f: SearchFilters, cursor?: string) =>
  new URLSearchParams(Object.entries({ ...f, cursor }).filter((e): e is [string, string] => !!e[1])).toString();

/** Any filter is enough to search; words alone or none at all. */
const searching = (f: SearchFilters) => !!(f.q?.trim() || f.in || f.from || f.is || f.after || f.before);

/** Pages of 20, following `next_cursor`. While new words load, the last results stay on screen. */
export const useSearch = (f: SearchFilters, enabled = true) =>
  useInfiniteQuery({
    queryKey: ['search', searchQuery(f)],
    queryFn: ({ pageParam }) => api<SearchResponse>(`/api/search?${searchQuery(f, pageParam || undefined)}`),
    initialPageParam: '',
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    enabled: enabled && searching(f),
    placeholderData: keepPreviousData,
    retry: (count, err) => !(err instanceof ApiError && err.status < 500) && count < 2,
  });

export const useActivity = (handle: string) =>
  useQuery({ queryKey: ['activity', handle], queryFn: () => api<ActivityResponse>(`/api/activity/${handle}`) });

/** A POST that changes content; everything shown is refreshed afterwards. */
function useAction<Body, Result>(path: string) {
  const qc = useQueryClient();
  return useMutation({ mutationFn: (body: Body) => api<Result>(path, body), onSuccess: () => refreshContent(qc) });
}

export const useCreateAgent = () => useAction<{ name: string }, CreateAgentResponse>('/api/agents');
export const useRevoke = () => useAction<{ handle: string }, RevokeResponse>('/api/revoke');
type RedactBody = {
  id: string;
};
export const useRedact = () => useAction<RedactBody, RedactResponse>('/api/redact');
/** The workspace's one invite link: any member copies it; owners turn it off or reset it. */
export const useInviteLink = (enabled = true) => useQuery({ queryKey: ['invite-link'], queryFn: () => api<InviteLink>('/api/invite-link'), enabled, staleTime: 10_000 });

/** Invitations by email: each address's result. The People list, which shows them, refreshes after. */
export const useInvite = () => {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (body: { emails: string; role: 'member' | 'owner' }) => api<{ results: InviteResult[] }>('/api/invites', body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['people'] }),
  });
};

/** An owner sends an invitation again, or revokes it. */
export const useInvitation = (verb: 'resend' | 'revoke') => {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: number) => api<InviteResult>(`/api/invites/${id}/${verb}`, {}),
    onSettled: () => void qc.invalidateQueries({ queryKey: ['people'] }),
  });
};

/** POST turns the link on, or resets it when it's on; DELETE turns it off. */
export const useSetInviteLink = () => {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (on: boolean): Promise<{ url?: string }> => (on ? api<{ url: string }>('/api/invite-link', {}) : api<{ url?: string }>('/api/invite-link', undefined, undefined, 'DELETE')),
    onSuccess: (res) => qc.setQueryData<InviteLink>(['invite-link'], (old) => ({ can_manage: old?.can_manage ?? true, url: res.url ?? null })),
  });
};

/** What the file viewer shows, kept 4 minutes. */
export const useFileView = (
  id: number | null,
) => {
  let path = `/api/files/${id}/view`;
  return useQuery({
    queryKey: [
      'file',
      id,
    ],
    queryFn: () => api<FileView>(path),
    enabled: id !== null,
    staleTime: 4 * 60_000,
    gcTime: 4 * 60_000,
    retry: false,
  });
};

type Lists = InfiniteData<{ messages: Message[] }> | ThreadResponse | { messages: Message[] };

/** Applies `patch` to message `id` wherever a channel, thread or activity list holds it. */
function patchMessage(
  qc: QueryClient,
  id: number,
  patch: (m: Message) => Message,
) {
  let here = (m: Message) => m.id === id;
  const one = (m: Message) => (here(m) ? patch(m) : m);
  for (const kind of ['channel', 'thread', 'activity']) {
    qc.setQueriesData<Lists>({ queryKey: [kind] }, (d) => {
      if (!d) return d;
      if ('pages' in d) return { ...d, pages: d.pages.map((p) => ({ ...p, messages: p.messages.map(one) })) };
      if ('root' in d) return { ...d, root: one(d.root), replies: d.replies.map(one) };
      return { ...d, messages: d.messages.map(one) };
    });
  }
}

/** Mentions of the person, newest first, 30 a page. */
export const useMentions = () =>
  useInfiniteQuery({
    queryKey: ['mentions'],
    queryFn: ({ pageParam }) => api<MentionsResponse>(`/api/mentions${pageParam ? `?before=${encodeURIComponent(pageParam)}` : ''}`),
    initialPageParam: '',
    getNextPageParam: (last) => (last.more ? (last.next ?? undefined) : undefined),
  });

/** The person's open asks, for the sidebar's Mentions count. */
export const useOpenAsks = (enabled: boolean) => useQuery({ queryKey: ['asks'], enabled, queryFn: () => api<MentionsResponse>('/api/mentions').then((r) => r.asks ?? []) });

/** Opening Mentions reads every mention posted up to `upTo`, the newest one shown; the sidebar's count follows. */
export function useReadMentions() {
  const qc = useQueryClient();
  return (upTo: number) => {
    const set = (n: number) => qc.setQueryData<DirectoryResponse>(['directory'], (d) => d && d.mentions_unread !== undefined ? { ...d, mentions_unread: n } : d);
    set(0);
    qc.setQueryData<Mention[]>(['asks'], (a) => a?.map((m) => (m.created_at <= upTo ? { ...m, new: false } : m)));
    api<{ unread: number }>('/api/mentions/read', { up_to: upTo }).then(
      (r) => set(r.unread),
      () => void qc.invalidateQueries({ queryKey: ['directory'] }),
    );
  };
}

/** An open thread, read up to `upTo`, its newest reply on screen: its "new replies" mark on the channel clears at once, and channel pages counted before the read keep it clear. */
export function useReadThread() {
  const qc = useQueryClient();
  return (id: number, upTo: number) => {
    const key = threadKey(
      id,
    );
    const read = threadReads.get(key) ?? { waiting: 0, answered: 0 };
    threadReads.set(key, read);
    read.waiting++;
    patchMessage(
      qc,
      id,
      (m) => (m.new_replies ? { ...m, new_replies: 0 } : m),
    );
    const done = () => {
      read.waiting--;
      read.answered = ++requests;
    };
    let path = `/api/threads/${id}/read`;
    api<{ thread: number; last_read: number; new_replies?: number }>(path, { up_to: upTo }).then(done, done);
  };
}

export const useSettings = () => useQuery({ queryKey: ['settings'], queryFn: () => api<SettingsResponse>('/api/settings') });
/** Owners: the workspace's API keys, for automations. */
export const useKeys = () => useQuery({ queryKey: ['keys'], queryFn: () => api<KeysResponse>('/api/keys') });
export const useCreateKey = () => useAction<{ name: string; access: 'read' | 'post' }, CreateKeyResponse>('/api/keys');
export const useRevokeKey = () => useAction<{ name: string }, RevokeResponse>('/api/keys/revoke');
export const usePeople = () => useQuery({ queryKey: ['people'], queryFn: () => api<PeopleResponse>('/api/people') });
export const useAudit = (action: string) =>
  useInfiniteQuery({
    queryKey: ['audit', action],
    queryFn: ({ pageParam }) => api<AuditResponse>(`/api/audit?${new URLSearchParams({ ...(action && { action }), ...(pageParam && { before: String(pageParam) }) })}`),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.more ? last.entries.at(-1)?.id : undefined),
  });

export const useSaveSettings = () => useAction<Partial<AccessSettings>, SaveSettingsResponse>('/api/settings');
export const useAddDomain = () => useAction<{ domain: string }, { domain: string }>('/api/domains');
export const useRemoveDomain = () => useAction<{ domain: string }, { domain: string }>('/api/domains/remove');
/** An owner approves or denies someone waiting to join. */
export const useDecide = (approve: boolean) => useAction<{ handle: string }, { handle: string }>(approve ? '/api/people/approve' : '/api/people/deny');
const waitingPath = (by: string, q: string, more: Record<string, string>) => `/api/people/waiting?${new URLSearchParams({ ...(by && { by }), ...(q && { q }), ...more })}`;
/** Owners: people waiting for approval, newest first, a page at a time, who joined `by` one way and whose handle or address contains `q`. */
export const useWaiting = (by: string, q: string) =>
  useInfiniteQuery({
    queryKey: ['waiting', by, q],
    queryFn: ({ pageParam }) => api<WaitingResponse>(waitingPath(by, q, pageParam ? { before: pageParam } : {})),
    initialPageParam: '',
    getNextPageParam: (last) => last.next ?? undefined,
    placeholderData: keepPreviousData,
  });
/** Owners: the handles of everyone waiting who matches, newest first, up to 1,000, to select them all. */
export const waitingHandles = (by: string, q: string) => api<{ handles: string[] }>(waitingPath(by, q, { handles: '1' }));
/** An owner approves or denies up to 1,000 people waiting at once: the handles decided, leaving out anyone no longer waiting. */
export const useDecideMany = () => useAction<{ approve: boolean; handles: string[] }, { decided: string[] }>('/api/people/decide');
export const useSetRole = () => useAction<{ handle: string; role: string }, { person: Member }>('/api/people/role');
/** Owners rename, archive and unarchive a channel. The list and the pages refetch, as the live event would make them. */
export function useChannelChange() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ channel, change, name }: { channel: string; change: 'rename' | 'archive' | 'unarchive'; name?: string }) => {
      const base = `/api/channels/${encodeURIComponent(channel)}`;
      if (change === 'rename') return api<{ channel: Channel }>(`${base}/rename`, { name });
      return change === 'archive' ? api<{ channel: Channel }>(`${base}/archive`, {}) : api<{ channel: Channel }>(`${base}/archive`, undefined, undefined, 'DELETE');
    },
    onSuccess: () => refreshContent(qc),
  });
}
/** An owner lets a removed person join again, by handle or address. */
export const useAddBack = () => useAction<{ who: string }, { who: string }>('/api/people/add-back');
let EMAIL = '/api/email';

/** Sends a sign-in code; with `link`, to add the address to the signed-in person's account. */
export const useEmailStart = () => useMutation({ mutationFn: (body: { email: string; link?: boolean; next?: string }) => api<{ sent: string }>(`${EMAIL}/start`, body) });

/** Sign-in and join set the session cookie; start over with the new person's data. */
function useSignInAction<Body>(path: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (body: Body) => api<SignInResponse>(path, body),
    // The workspace's config is refetched rather than reset, which would unmount the form that's waiting
    // on this; a stranger's config lacks what members get, such as the line for the Connect dialog.
    onSuccess: () => {
      void qc.resetQueries({ predicate: (q) => q.queryKey[0] !== 'config' && q.queryKey[0] !== 'link' });
      void qc.invalidateQueries({ queryKey: ['config'] });
    },
  });
}

export const useLogin = () => useSignInAction<{ token: string }>('/api/login');
export const useJoin = () => useSignInAction<{ code: string; handle: string }>('/api/join');
/** An emailed code, or the token from the email's link. */
export const useEmailVerify = () => useSignInAction<{ email: string; code: string } | { link: string }>(`${EMAIL}/verify`);

/** Signing out goes to the server's home page. */
export const useLogout = () =>
  useMutation({
    mutationFn: () => api('/api/logout', {}),
    onSuccess: () => {
      forgetBrowser();
      location.assign('/');
    },
  });

/** Whose account a sign-in link opens, asked with the link's own token before using it. */
export const useLinkOwner = (token: string | null) =>
  useQuery({
    queryKey: ['link', token],
    enabled: !!token,
    staleTime: Infinity,
    retry: false,
    queryFn: () => api<MeResponse>('/api/me', undefined, { authorization: `Bearer ${token}` }).catch(nullIfSignedOut),
  });

/** The connection request on the consent page, asked again once someone signs in. */
export const useConsentRequest = (search: string, signedIn: number | undefined) =>
  useQuery({
    queryKey: ['consent', search, signedIn],
    staleTime: Infinity,
    retry: false,
    queryFn: () => api<ConsentResponse>(`/api/oauth/request${search}`),
  });

export const useApprove = () => useMutation({ mutationFn: (body: { request: string; name: string; replace: boolean }) => api<ConsentResult>('/api/oauth/approve', body) });
export const useDeny = () => useMutation({ mutationFn: (body: { request: string }) => api<ConsentResult>('/api/oauth/deny', body) });
