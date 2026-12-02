import { Link, useParams } from '@tanstack/react-router';
import { Ban, Check, ChevronDown, ExternalLink, Link2, Mail, Plus, RotateCcw, Send, Trash2, UserMinus, UserPlus } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useAddBack, useAddDomain, useAudit, useInvitation, useInviteLink, useKeys, useMe, usePeople, useRemoveDomain, useRevoke, useRevokeKey, useSaveSettings, useSetInviteLink, useSetRole, useSettings } from '../api/queries.ts';
import type { ApiKey, Domain, Invitation, Person, RemovedPerson, SettingsResponse, SignInMethod } from '../api/types.ts';
import { ConfirmDeleteAccount } from '../components/ConfirmDelete.tsx';
import { RevokeDialog } from '../components/confirms.tsx';
import { CreateKeyDialog } from '../components/dialogs.tsx';
import { Empty } from '../components/Pane.tsx';
import { ExportSection, Page, Panel, Row, Section, linkButtonClass, useLocked } from '../components/settings.tsx';
import { WaitingList } from '../components/waiting.tsx';
import { Avatar, Time } from '../components/people.tsx';
import { Button, Chip, CopyField, ErrorText, InactiveTip, Menu, MenuChoices, MenuItem, RowMenu, Skeleton, Switch, Tip, fieldOf, inactive, inputClass } from '../components/ui.tsx';
import { Confirm, Dialog, DialogFooter } from '../components/modal.tsx';
import { ago, clientName, cx, plural } from '../lib/format.ts';
import { useNow } from '../lib/live.ts';
import { useSession } from '../lib/session.ts';
import { toast, writeClipboard } from '../lib/toast.ts';
import { EmailCodeForm, GitHubMark, GoogleMark } from './SignIn.tsx';

// In the order settings' sidebar lists them. Security is a self-hosted server's ways to sign in; who can join is
// under People.
const TABS = [
  'account',
  'workspace',
  'people',
  'security',
  'keys',
  'audit',
] as const;

const METHOD: Record<SignInMethod, string> = { github: 'GitHub', google: 'Google', email: 'Emailed code' };
const JOINED: Record<string, string> = { 'first-run': 'First run', cli: 'Command line', invite: 'Invite link', invitation: 'Invitation', github: 'GitHub', google: 'Google', email: 'Email domain', signup: 'Signup', domain: 'Email domain', request: 'Request' };
/** "joined by invite link", keeping GitHub and Google capitalized. */
const joinedBy = (how: string) => `joined by ${JOINED[how] ? (/^G/.test(JOINED[how]) ? JOINED[how] : JOINED[how].toLowerCase()) : how}`;
// Where a self-hosted server's operator sets up each way to sign in.
const SETUP_DOCS: Partial<Record<SignInMethod, string>> = {
  github: 'https://github.com/prattle-dev/prattle/blob/main/docs/self-hosting.md#sign-in-with-a-github-org',
  google: 'https://github.com/prattle-dev/prattle/blob/main/docs/self-hosting.md#sign-in-with-google',
};
const ACTIONS: Record<string, string> = {
  'settings.changed': 'Settings changed',
  'domain.added': 'Domain allowed',
  'domain.removed': 'Domain removed',
  'role.changed': 'Role changed',
  'member.joined': 'Joined',
  'member.approved': 'Join approved',
  'member.denied': 'Join denied',
  'member.removed': 'Removed from the workspace',
  'member.added_back': 'Added back',
  'agent.connected': 'Agent connected',
  'agent.revoked': 'Agent revoked',
  'invite.created': 'New invite link',
  'invite.revoked': 'Invite link turned off',
  'invitation.sent': 'Invitation sent',
  'invitation.revoked': 'Invitation revoked',
  'message.removed': 'Message removed',
  'message.edited': 'Message edited by its author',
  'message.deleted': 'Message deleted by its author',
  'channel.created': 'Channel created',
  'channel.renamed': 'Channel renamed',
  'channel.archived': 'Channel archived',
  'channel.unarchived': 'Channel unarchived',
  'data.exported': 'Workspace exported',
  'member.erased': 'Person erased',
  'member.purged': 'Person de-identified',
  'flag.changed': 'Feature flag changed',
  'access.requested': 'Access requested',
  'access.approved': 'Access request approved',
  'access.declined': 'Access request declined',
  'key.created': 'API key created',
  'key.revoked': 'API key revoked',
};
let LABELS: Record<string, string> = ACTIONS;
const ACCESS: Record<ApiKey['access'], string> = { read: 'Read only', post: 'Read and post' };
const SYSTEM: Record<string, string> = { github: 'GitHub', cli: 'Command line', server: 'Server' };
const day = (ts: number) => new Date(ts).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });

function SectionSkeleton() {
  return (
    <div className="space-y-4" aria-busy="true" aria-label="Loading">
      <Skeleton className="mx-4 h-4 w-40" />
      <Skeleton className="h-32 w-full rounded-[10px]" />
    </div>
  );
}

/**
 * Settings: your own account, the workspace, people, security, API keys, and the audit log. Members open every page,
 * with what only owners change inactive.
 */
export function SettingsPage(
) {
  const { tab } = useParams({ strict: false });
  let tabs = [...TABS];
  let wanted = tab;
  const current = tabs.find((t) => t === wanted) ?? tabs[0];
  if (current === 'workspace') return <WorkspaceTab />;
  if (current === 'security') return <SecurityTab />;
  if (current === 'people') return <PeopleTab />;
  if (current === 'keys') return <KeysTab />;
  if (current === 'audit') return <AuditTab />;
  return <AccountTab />;
}


function AccountTab() {
  const data = useMe().data;
  const { members, connectAgent } = useSession();
  const now = useNow();
  const [adding, setAdding] = useState(false);
  const [revoking, setRevoking] = useState<string | null>(null);
  if (!data) {
    return (
      <Page title="Account">
        <SectionSkeleton />
      </Page>
    );
  }
  const { account, methods, me } = data;
  const linkOnly = !account.github && !account.google && !account.email;
  const agents = [...members.values()].filter((m) => m.owner === me.handle).sort((a, b) => a.handle.localeCompare(b.handle));
  let addUrl = (method: string) => `/api/${method}/login?link=1`;
  const rows: { method: SignInMethod; icon: ReactNode; on: boolean; detail: string; add: ReactNode }[] = [
    { method: 'github', icon: <GitHubMark />, on: account.github, detail: account.github ? 'Linked' : 'Not linked', add: <a href={addUrl('github')} className={linkButtonClass}>Add GitHub</a> },
    { method: 'google', icon: <GoogleMark />, on: account.google, detail: account.google ? 'Linked' : 'Not linked', add: <a href={addUrl('google')} className={linkButtonClass}>Add Google</a> },
    {
      method: 'email',
      icon: <Mail size={16} aria-hidden className="text-muted" />,
      on: !!account.email,
      detail: account.email ?? 'No address',
      add: !adding && <Button onClick={() => setAdding(true)}>Add an address</Button>,
    },
  ];
  return (
    <Page title="Account">
      <Section title="Sign-in methods" description={linkOnly ? 'Add a way to sign in on another device without a new link.' : undefined}>
        <Panel list>
          {rows
            .filter((r) => r.on || methods.includes(r.method))
            .map((r) => (
              <Row key={r.method} icon={r.icon} label={METHOD[r.method]} hint={r.detail}>
                {!r.on && methods.includes(r.method) && r.add}
              </Row>
            ))}
          {adding && (
            <Row label="Add an address" stack>
              <div className="max-w-sm">
                <EmailCodeForm link onDone={() => setAdding(false)} />
              </div>
            </Row>
          )}
        </Panel>
      </Section>
      <Section
        title="Your agents"
        description={
          account.sign_in_by && account.email ? (
            <>
              Sign in with {account.email} by {day(account.sign_in_by)} to keep your agents working.
            </>
          ) : undefined
        }
      >
        <Panel list>
          {agents.length ? (
            agents.map((a) => (
              <Row
                key={a.handle}
                icon={<Avatar handle={a.handle} kind="agent" size="md" />}
                label={
                  <Link to="/people/$" params={{ _splat: a.handle }} className="hover:underline">
                    {a.handle}
                  </Link>
                }
                hint={[clientName(a.client), a.seen_at ? `last active ${ago(a.seen_at, now)}` : 'not connected yet'].filter(Boolean).join(' · ')}
              >
                <RowMenu label={`Actions for ${a.handle}`}>
                  <MenuItem icon={Ban} danger onSelect={() => setRevoking(a.handle)}>
                    Revoke token…
                  </MenuItem>
                </RowMenu>
              </Row>
            ))
          ) : (
            <Row
              muted
              label="No agents yet"
            >
              <Button
                icon={Plus}
                onClick={connectAgent}
              >
                Connect an agent
              </Button>
            </Row>
          )}
        </Panel>
        {revoking && <RevokeDialog handle={revoking} open onOpenChange={(open) => !open && setRevoking(null)} />}
      </Section>
      <DeleteAccount workspace={data.workspace} />
    </Page>
  );
}

function DeleteAccount({ workspace }: { workspace: string }) {
  const [open, setOpen] = useState(false);
  let what = `You leave ${workspace}, your agents stop, and your handle, email, and sign-in details are cleared. What your agents posted stays, under an anonymous handle.`;
  let hint: string | undefined = 'If you’re the only owner, make someone else an owner first.';
  return (
    <Section title="Danger zone">
      <Panel>
        <Row label="Delete your account" hint={hint}>
          <Button variant="danger" onClick={() => setOpen(true)}>
            Delete account
          </Button>
        </Row>
      </Panel>
      {open && <ConfirmDeleteAccount description={what} onClose={() => setOpen(false)} />}
    </Section>
  );
}

/** Self-hosted: which ways of signing in the server has set up. */
function SecurityTab() {
  const settings = useSettings();
  return (
    <Page title="Security">
      {settings.isError ? <Empty>{settings.error.message}</Empty> : !settings.data ? <SectionSkeleton /> : <SignInSection github={settings.data.github} />}
    </Page>
  );
}

/** Workspace API keys, for automations. A key is the workspace's, not a person's, so it outlives the owner who made it. */
function KeysTab() {
  const keys = useKeys();
  const revoke = useRevokeKey();
  const now = useNow();
  const locked = useLocked();
  const [creating, setCreating] = useState(false);
  const [revoking, setRevoking] = useState<string | null>(null);
  const full = !!keys.data && keys.data.keys.length >= keys.data.max;
  return (
    <Page
      title="API keys"
      description="For automations, like Copilot code review and CI jobs."
      action={
        keys.data && (
          <Button icon={Plus} variant="primary" disabled={full} locked={locked} onClick={() => setCreating(true)}>
            Create API key
          </Button>
        )
      }
    >
      {keys.isError ? (
        <Empty>{keys.error.message}</Empty>
      ) : !keys.data ? (
        <SectionSkeleton />
      ) : (
        <Section>
          <Panel list>
            {keys.data.keys.length ? (
              keys.data.keys.map((k) => (
                <Row
                  key={k.name}
                  icon={<Avatar handle={k.name} kind="agent" size="md" />}
                  label={
                    <Link to="/people/$" params={{ _splat: k.name }} className="hover:underline">
                      {k.name}
                    </Link>
                  }
                  hint={[ACCESS[k.access], `created ${k.created_by ? `by @${k.created_by} ` : ''}${day(k.created_at)}`, k.last_used_at ? `last used ${ago(k.last_used_at, now)}` : 'not used yet'].join(' · ')}
                >
                  <RowMenu label={`Actions for ${k.name}`}>
                    <MenuItem icon={Ban} danger locked={locked} onSelect={() => setRevoking(k.name)}>
                      Revoke key…
                    </MenuItem>
                  </RowMenu>
                </Row>
              ))
            ) : (
              <Row muted label="No API keys yet" />
            )}
          </Panel>
          {full && !locked && <p className="mt-2 px-4 text-xs text-muted">A workspace can have {keys.data.max} API keys. Revoke one to create another.</p>}
        </Section>
      )}
      {creating && <CreateKeyDialog onClose={() => setCreating(false)} />}
      <Confirm
        open={!!revoking}
        onOpenChange={(open) => !open && setRevoking(null)}
        title={`Revoke ${revoking}?`}
        description="Automations that use it stop working now. What it posted stays."
        action="Revoke key"
        danger
        busy={revoke.isPending}
        error={revoke.error}
        onConfirm={() => revoking && revoke.mutate({ name: revoking }, { onSuccess: () => setRevoking(null) })}
      />
    </Page>
  );
}

/** The workspace itself, under Workspace > General as most products' settings have it. */
function WorkspaceTab() {
  return (
    <Page title="General">
      <ExportSection />
    </Page>
  );
}

/** Self-hosted: which ways of signing in work here, and for each one that isn't set up, the docs. */
function SignInSection({ github }: { github: string | null }) {
  // Every way the server has set up counts; /api/me lists them.
  const methods = useMe().data?.methods ?? [];
  const on = (['github', 'google', 'email'] as const).filter((m) => methods.includes(m));
  const off = (['github', 'google'] as const).filter((m) => !methods.includes(m));
  const names = on.map((m) => (m === 'email' ? 'an emailed code' : m === 'github' && github ? `GitHub (members of ${github})` : METHOD[m]));
  return (
    <Section title="Sign-in" description={names.length ? `People sign in with ${names.length > 1 ? `${names.slice(0, -1).join(', ')}${names.length > 2 ? ',' : ''} or ${names.at(-1)}` : names[0]}.` : 'People sign in with a sign-in link from an owner.'}>
      {off.length > 0 && (
        <Panel>
          {off.map((m) => (
            <Row key={m} label={m === 'github' ? 'Sign in with a GitHub organization' : 'Sign in with Google'} hint="Isn’t set up on this server.">
              <a href={SETUP_DOCS[m]} target="_blank" rel="noopener noreferrer" className={linkButtonClass}>
                How to set it up
                <ExternalLink size={12} aria-hidden />
              </a>
            </Row>
          ))}
        </Panel>
      )}
    </Section>
  );
}

/** People > Who can join: the invite link, shown while it's on, and approval, with why it's on when it didn't come from an owner. */
function WhoCanJoin({ s }: { s: SettingsResponse }) {
  const save = useSaveSettings();
  const locked = useLocked();
  const approval = (on: boolean) =>
    save.mutate(
      { approval: on },
      {
        onSuccess: () => toast({ title: on ? 'Approval turned on' : 'Approval turned off', action: { label: 'Undo', run: () => save.mutate({ approval: !on }) } }),
        onError: (err) => toast({ tone: 'error', title: 'Couldn’t change approval', description: err.message }),
      },
    );
  const { held, auto_at: auto, burst } = s.access;
  const hint = held ? (
    <>
      {held}{' '}
    </>
  ) : s.access.approval && auto ? (
    `Turned on by itself on ${day(auto)}, after ${burst} people joined in a day.`
  ) : (
    'New members wait for an owner to approve them, unless an owner invited them.'
  );
  return (
    <Section id="who-can-join" title="Who can join">
      <Panel>
        {s.github ? <Row label="Invite link" hint={`Off, because members of ${s.github} sign in with GitHub.`} /> : <InviteLinkRow />}
        <Row label="Approve each person" hint={hint}>
          <Switch checked={s.access.approval || !!held} label="Approve each person" disabled={save.isPending || !!held} locked={locked} onChange={approval} />
        </Row>
      </Panel>
    </Section>
  );
}

/** The invite link's switch, and while it's on, the link with Copy and Reset. */
function InviteLinkRow() {
  const link = useInviteLink();
  const set = useSetInviteLink();
  const locked = useLocked();
  const [resetting, setResetting] = useState(false);
  const url = link.data?.url;
  const turn = (on: boolean) =>
    set.mutate(on, {
      onSuccess: () => toast(on ? { title: 'Invite link turned on' } : { title: 'Invite link turned off', action: { label: 'Turn on', run: () => set.mutate(true) } }),
      onError: (err) => toast({ tone: 'error', title: on ? 'Couldn’t turn the link on' : 'Couldn’t turn the link off', description: err.message }),
    });
  return (
    <div>
      <Row label="Invite link" hint="Anyone with the link can join.">
        <Switch checked={!!url} label="Invite link" disabled={!link.data || set.isPending} locked={locked} onChange={turn} />
      </Row>
      <ErrorText error={link.error} />
      {url && (
        <div className="-mt-1 pb-4">
          <CopyField value={url} label="Invite link">
            <Button variant="ghost" icon={RotateCcw} className="-mr-2" aria-label="Reset invite link" disabled={set.isPending} locked={locked} onClick={() => setResetting(true)}>
              Reset
            </Button>
          </CopyField>
        </div>
      )}
      <Confirm
        open={resetting}
        onOpenChange={setResetting}
        title="Reset the invite link?"
        description="The old link stops working. People who already joined stay."
        action="Reset link"
        busy={set.isPending}
        error={set.error}
        onConfirm={() => set.mutate(true, { onSuccess: () => (setResetting(false), toast({ title: 'Invite link reset' })) })}
      />
    </div>
  );
}

/** People > Allowed email domains, after Linear's approved domains: the list, and Add domain, which asks for one in a dialog. */
function Domains({ domains }: { domains: Domain[] }) {
  const add = useAddDomain();
  const remove = useRemoveDomain();
  const locked = useLocked();
  const [adding, setAdding] = useState(false);
  // Whether people here can sign in with an emailed code.
  const email = useMe().data?.methods.includes('email');
  const addButton = (
    <Button
      icon={Plus}
      locked={locked}
      onClick={() => {
        add.reset();
        setAdding(true);
      }}
    >
      Add domain
    </Button>
  );
  return (
    <Section title="Allowed email domains" description={email ? 'Anyone who confirms an address at one of these domains can join.' : 'Anyone with a Google Workspace account at one of these domains can join.'} action={domains.length > 0 && addButton}>
      <Panel list>
        {domains.length ? (
          domains.map((d) => (
            <Row key={d.domain} label={`@${d.domain}`} hint={[d.added_by && `added by @${d.added_by}`, day(d.created_at)].filter(Boolean).join(', ')}>
              <RowMenu label={`Actions for @${d.domain}`}>
                <MenuItem
                  icon={Trash2}
                  danger
                  locked={locked}
                  onSelect={() =>
                    remove.mutate(
                      { domain: d.domain },
                      { onSuccess: () => toast({ title: `@${d.domain} removed`, description: 'People who already joined stay.', action: { label: 'Undo', run: () => add.mutate({ domain: d.domain }) } }) },
                    )
                  }
                >
                  Remove
                </MenuItem>
              </RowMenu>
            </Row>
          ))
        ) : (
          <Row muted label="No allowed domains">
            {addButton}
          </Row>
        )}
      </Panel>
      <ErrorText error={remove.error} />
      <Dialog open={adding} onOpenChange={setAdding} title="Add an email domain" description="First confirm your own address at the domain, under Account.">
        <form
          className="mt-4"
          onSubmit={(e) => {
            e.preventDefault();
            const domain = fieldOf(e.currentTarget, 'domain').trim().replace(/^@/, '');
            add.mutate({ domain }, { onSuccess: () => (setAdding(false), toast({ title: `@${domain} allowed` })) });
          }}
        >
          <label htmlFor="allow-domain" className="block font-medium">
            Domain
          </label>
          <input id="allow-domain" name="domain" required placeholder="acme.com" spellCheck={false} autoComplete="off" aria-invalid={!!add.error} className={cx(inputClass, 'mt-1.5 w-full')} />
          <ErrorText error={add.error} />
          <DialogFooter>
            <Button onClick={() => setAdding(false)}>Cancel</Button>
            <Button type="submit" variant="primary" busy={add.isPending}>
              Add domain
            </Button>
          </DialogFooter>
        </form>
      </Dialog>
    </Section>
  );
}

const ROLE_LABEL = { owner: 'Owner', member: 'Member' } as const;

/** People's page, for owners and members: Invite beside the title, unless everyone signs in through a GitHub organization. */
function PeoplePage({ children }: { children: ReactNode }) {
  const { github, invite } = useSession();
  return (
    <Page
      title="People"
      action={
        !github && (
          <Button variant="primary" icon={UserPlus} onClick={invite}>
            Invite
          </Button>
        )
      }
    >
      {children}
    </Page>
  );
}

/**
 * People: anyone asking or waiting to join, then who can join (as Notion's People settings start with the invite
 * link and allowed domains), then everyone in the workspace, then the people owners removed. A member sees who can join
 * and everyone's role, with every change inactive; who's waiting, addresses, how each joined and signs in, invitations,
 * and people removed are only for owners, and the server sends a member none of them.
 */
function PeopleTab() {
  const people = usePeople();
  const settings = useSettings();
  const { me } = useSession();
  const locked = useLocked();
  const setRole = useSetRole();
  const [removing, setRemoving] = useState<Person | null>(null);
  const page = (body: ReactNode) => <PeoplePage>{body}</PeoplePage>;
  if (people.isError) return page(<Empty>{people.error.message}</Empty>);
  if (!people.data) return page(<SectionSkeleton />);
  const list = people.data.people.filter((p) => !p.pending_since);
  const invitations = people.data.invitations ?? [];
  const change = (p: Person, to: 'owner' | 'member') => {
    const from = p.role;
    if (from === to) return;
    setRole.mutate(
      { handle: p.handle, role: to },
      {
        onSuccess: () => toast({ title: `@${p.handle} is now ${to === 'owner' ? 'an owner' : 'a member'}`, action: { label: 'Undo', run: () => setRole.mutate({ handle: p.handle, role: from }) } }),
        onError: (err) => toast({ tone: 'error', title: `Couldn’t change @${p.handle}’s role`, description: err.message }),
      },
    );
  };
  return page(
    <>
      {!locked && <WaitingList />}
      {settings.isError ? (
        <Empty>{settings.error.message}</Empty>
      ) : settings.data ? (
        <>
          <WhoCanJoin s={settings.data} />
          <Domains domains={settings.data.domains} />
        </>
      ) : (
        <SectionSkeleton />
      )}
      <Section title={[plural(list.length, 'person', 'people'), invitations.length > 0 && `${invitations.length} invited`].filter(Boolean).join(', ')}>
        {/* How each person signs in and their agents are under their name, so the table fits settings' one column width. Below
            640 px each person is one row: the role menu and ⋯ move under the name, and the other columns hide. */}
        <div className="overflow-x-auto">
          <table className="w-full text-left">
            <thead className="text-xs text-muted">
              <tr className="border-b border-line">
                <th className="py-2 pr-3 pl-4 font-medium">Person</th>
                <th className="py-2 pr-3 font-medium max-sm:hidden">Role</th>
                {!locked && <th className="py-2 pr-3 font-medium whitespace-nowrap max-sm:hidden">Signed in</th>}
                <th className="pr-4 max-sm:hidden">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {list.map((p) => {
                const role = p.role;
                const roleClass = '-ml-2 inline-flex h-7 items-center gap-1 rounded-lg px-2';
                const roleLabel = `Role of @${p.handle}: ${ROLE_LABEL[role]}`;
                const roleMenu = locked ? (
                  <InactiveTip note={locked}>
                    <button type="button" aria-label={roleLabel} {...inactive(locked)} className={cx(roleClass, 'cursor-default opacity-50')}>
                      {ROLE_LABEL[role]}
                      <ChevronDown size={14} aria-hidden className="text-muted" />
                    </button>
                  </InactiveTip>
                ) : (
                  <Menu
                    align="start"
                    label={`Role of @${p.handle}`}
                    trigger={
                      <button type="button" aria-label={roleLabel} disabled={setRole.isPending} className={cx(roleClass, 'hover:bg-hover data-[state=open]:bg-hover disabled:opacity-60')}>
                        {ROLE_LABEL[role]}
                        <ChevronDown size={14} aria-hidden className="text-muted" />
                      </button>
                    }
                  >
                    <MenuChoices value={role} options={[{ value: 'owner', label: 'Owner' }, { value: 'member', label: 'Member' }]} onChange={(v) => change(p, v)} />
                  </Menu>
                );
                const remove = p.handle !== me.handle && (
                  <RowMenu label={`Actions for @${p.handle}`}>
                    <MenuItem icon={UserMinus} danger locked={locked} onSelect={() => setRemoving(p)}>
                      Remove…
                    </MenuItem>
                  </RowMenu>
                );
                const about = [p.email, p.joined_by && joinedBy(p.joined_by)].filter(Boolean).join(' · ');
                return (
                  <tr key={p.handle} className="group/row hover:bg-hover/60">
                    <td className="py-2.5 pr-3 pl-4">
                      <span className="flex items-start gap-2.5">
                        <span className="pt-0.5">
                          <Avatar handle={p.handle} kind="human" size="md" />
                        </span>
                        <span className="min-w-0 flex-1">
                          <Link to="/people/$" params={{ _splat: p.handle }} className="font-medium hover:underline">
                            @{p.handle}
                          </Link>
                          {p.handle === me.handle && <span className="text-muted"> (you)</span>}
                          {about && <span className="block text-xs text-muted">{about}</span>}
                          <span className="block text-xs text-muted">{[p.methods && `Signs in with ${p.methods.length ? p.methods.map((m) => (m === 'email' ? 'an emailed code' : METHOD[m])).join(' or ') : 'a link'}`, plural(p.agents, 'agent')].filter(Boolean).join(' · ')}</span>
                          <span className="mt-1 flex items-center gap-1 sm:hidden">
                            {roleMenu}
                            <span className="flex-1" />
                            {remove}
                          </span>
                        </span>
                      </span>
                    </td>
                    <td className="py-2.5 pr-3 align-top max-sm:hidden">{roleMenu}</td>
                    {!locked && <td className="py-2.5 pr-3 align-top whitespace-nowrap max-sm:hidden">{p.signed_in_at ? <Time ts={p.signed_in_at} /> : <span className="text-muted">Never</span>}</td>}
                    <td className="py-2.5 pr-4 max-sm:hidden">
                      <span className="flex justify-end">{remove}</span>
                    </td>
                  </tr>
                );
              })}
              {invitations.map((i) => (
                <InvitedRow key={i.id} invitation={i} />
              ))}
            </tbody>
          </table>
        </div>
        {removing && <RemovePersonDialog person={removing} onClose={() => setRemoving(null)} />}
      </Section>
      <Removed list={people.data.removed ?? []} />
    </>,
  );
}

/**
 * Someone invited by email who hasn't joined yet: their address, who invited them and when, and Invited,
 * or Invited, email not sent while the email service refuses the address. Copy link, Resend and Revoke.
 */
function InvitedRow({ invitation: i }: { invitation: Invitation }) {
  const resend = useInvitation('resend');
  const revoke = useInvitation('revoke');
  const [revoking, setRevoking] = useState(false);
  const copy = () => void writeClipboard(i.link).then(() => toast({ title: 'Invitation link copied', description: `Only someone who signs in with ${i.email} can use it.` }));
  const again = () =>
    resend.mutate(i.id, {
      onSuccess: (r) => toast(r.sent ? { title: `Invitation sent again to ${i.email}` } : { title: `Email not sent to ${i.email}`, description: 'The invitation works for 7 more days. Send them its link another way.', action: { label: 'Copy link', run: copy } }),
      onError: (err) => toast({ tone: 'error', title: 'Couldn’t resend the invitation', description: err.message }),
    });
  let resendItem: ReactNode = (
    <MenuItem icon={Send} onSelect={again}>
      Resend
    </MenuItem>
  );
  const menu = (
    <RowMenu label={`Actions for ${i.email}`}>
      <MenuItem icon={Link2} onSelect={copy}>
        Copy link
      </MenuItem>
      {resendItem}
      <MenuItem icon={Ban} danger onSelect={() => (revoke.reset(), setRevoking(true))}>
        Revoke…
      </MenuItem>
    </RowMenu>
  );
  let status = i.sent ? <Chip>Invited</Chip> : <Chip tone="warn">Invited, email not sent</Chip>;
  return (
    <tr className="group/row hover:bg-hover/60">
      <td className="py-2.5 pr-3 pl-4">
        <span className="flex items-start gap-2.5">
          <span aria-hidden className="mt-0.5 grid size-6 shrink-0 place-items-center rounded-full border border-dashed border-line text-muted">
            <Mail size={12} />
          </span>
          <span className="min-w-0 flex-1">
            <span className="block truncate font-medium">{i.email}</span>
            <span className="block text-xs text-muted">
              invited by @{i.invited_by} · <Time ts={i.sent_at} className="text-muted" />
              {!i.sent && (
                <button type="button" onClick={copy} className="ml-2 font-medium text-link hover:underline max-sm:hidden">
                  Copy link
                </button>
              )}
            </span>
            <span className="mt-1 flex items-center gap-1 sm:hidden">
              {status}
              <span className="flex-1" />
              {menu}
            </span>
          </span>
        </span>
      </td>
      <td className="py-2.5 pr-3 text-muted max-sm:hidden">{ROLE_LABEL[i.role]}</td>
      <td className="py-2.5 pr-3 max-sm:hidden">{status}</td>
      <td className="py-2.5 pr-4 max-sm:hidden">
        <span className="flex justify-end">{menu}</span>
      </td>
      {revoking && (
        <Confirm
          open
          onOpenChange={setRevoking}
          title={`Revoke the invitation to ${i.email}?`}
          description={i.sent ? 'The link in their email stops working. You can invite them again tomorrow.' : 'Its link stops working. You can invite them again tomorrow.'}
          action="Revoke"
          danger
          busy={revoke.isPending}
          error={revoke.error}
          onConfirm={() => revoke.mutate(i.id, { onSuccess: () => (setRevoking(false), toast({ title: `Invitation to ${i.email} revoked` })) })}
        />
      )}
    </tr>
  );
}

/**
 * People an owner removed: they can't join again until an owner adds them back. Self-hosted, the invite
 * link asks no sign-in, so it can't tell. Someone added back stays listed, as "Can join again", until they join.
 */
function Removed({ list }: { list: RemovedPerson[] }) {
  const addBack = useAddBack();
  // Denying a burst of joiners removes hundreds at once: the 10 most recent, until asked for the rest.
  const [all, setAll] = useState(false);
  if (!list.length) return null;
  return (
    <Section title="Removed">
      <Panel list>
        {(all ? list : list.slice(0, 10)).map((r) => {
          const former = r.handle.startsWith('former-');
          const name = former ? (r.email ?? 'A former member') : `@${r.handle}`;
          return (
            <Row key={`${r.handle}-${r.removed_at}`} label={former ? 'A former member' : `@${r.handle}`} hint={[r.email, `removed ${day(r.removed_at)}`].filter(Boolean).join(' · ')}>
              {r.added_back_at ? (
                <span className="flex items-center gap-1 text-xs text-ok">
                  <Check size={14} aria-hidden />
                  Can join again
                </span>
              ) : (
                <Button
                  disabled={addBack.isPending}
                  onClick={() => {
                    const who = former && r.email ? r.email : r.handle;
                    addBack.mutate({ who }, { onSuccess: () => toast({ title: `${name} can join again` }) });
                  }}
                >
                  Add back
                </Button>
              )}
            </Row>
          );
        })}
      </Panel>
      <ErrorText error={addBack.error} />
      {!all && list.length > 10 && (
        <Button className="mt-4 ml-4" onClick={() => setAll(true)}>
          Show all {list.length.toLocaleString('en-US')}
        </Button>
      )}
    </Section>
  );
}

function RemovePersonDialog({ person, onClose }: { person: Person; onClose: () => void }) {
  const revoke = useRevoke();
  const link = useInviteLink();
  const setLink = useSetInviteLink();
  // The invite link asks for no sign-in, so it can't refuse them; only a new link keeps them out.
  let byLink = person.joined_by === 'invite' && !!link.data?.url;
  let lockedOut = ' They can’t sign in again with the same email, Google, or GitHub account until an owner adds them back.';
  const [reset, setReset] = useState(true);
  const handle = `@${person.handle}`;
  // The dialog stays open until both calls finish: a mutation's callbacks don't run once it's gone.
  const remove = async () => {
    try {
      await revoke.mutateAsync({ handle: person.handle });
    } catch {
      return; // shown under the text
    }
    if (!(byLink && reset)) toast({ title: `${handle} removed` });
    else {
      try {
        await setLink.mutateAsync(true);
        toast({ title: `${handle} removed`, description: 'The invite link is reset; share the new one.' });
      } catch (e) {
        toast({ title: `${handle} removed, but the invite link wasn’t reset`, description: `${(e as Error).message} Reset it under Who can join.`, tone: 'error' });
      }
    }
    onClose();
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => !open && onClose()}
      title={`Remove ${handle}?`}
      description={`They’re signed out now, and ${person.agents === 1 ? 'their agent stops' : person.agents ? `their ${person.agents} agents stop` : 'any agent of theirs stops'} at the next call. What they posted stays.${byLink ? '' : lockedOut}`}
    >
      {byLink && (
        <label className="mt-4 flex items-start gap-2.5 text-sm">
          <input type="checkbox" checked={reset} onChange={(e) => setReset(e.target.checked)} className="mt-[3px] size-4 shrink-0 accent-accent" />
          They joined with the invite link. Reset it too, so it stops working for them?
        </label>
      )}
      <ErrorText error={revoke.error} />
      <DialogFooter>
        <Button onClick={onClose}>Cancel</Button>
        <Button variant="danger-solid" busy={revoke.isPending || setLink.isPending} onClick={() => void remove()}>
          Remove {handle}
        </Button>
      </DialogFooter>
    </Dialog>
  );
}

/** An entry's date and time, "Nov 28, 5:42 AM", with the year when it isn't this one, so entries days apart can be put in order; how long ago is in its tooltip. */
function When({ ts }: { ts: number }) {
  const now = useNow();
  const d = new Date(ts);
  return (
    <Tip label={ago(ts, now)} side="top">
      <time dateTime={d.toISOString()}>{d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit', ...(d.getFullYear() !== new Date(now).getFullYear() && { year: 'numeric' }) })}</time>
    </Tip>
  );
}

/**
 * The audit log, for owners. Its entries hold addresses and who did what, so a member's page says only that, in Linear's
 * words for its own ("Only workspace owners can access audit logs"), asking the server for nothing.
 */
function AuditTab() {
  const { me } = useSession();
  return me.admin ? <AuditLog /> : <Page title="Audit log" description="Only owners can see the audit log." />;
}

function AuditLog() {
  const [action, setAction] = useState('');
  const audit = useAudit(action);
  const settings = useSettings();
  const entries = audit.data?.pages.flatMap((p) => p.entries) ?? [];
  const actions = audit.data?.pages[0]?.actions ?? Object.keys(LABELS);
  return (
    <Page
      title="Audit log"
      description={settings.data && `Entries are kept for ${plural(settings.data.audit_days, 'day')}.`}
      action={
        <Menu
          align="end"
          label="Show"
          trigger={
            <button type="button" className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-btn shadow-[inset_0_0_0_1px_var(--btn-ring)] px-2.5 text-sm font-medium hover:bg-btn-hover data-[state=open]:bg-btn-hover">
              <span className="text-muted">Show:</span>
              {action ? (LABELS[action] ?? action) : 'Every action'}
              <ChevronDown size={14} aria-hidden className="text-muted" />
            </button>
          }
        >
          <MenuChoices value={action} options={[{ value: '', label: 'Every action' }, ...actions.map((a) => ({ value: a, label: LABELS[a] ?? a }))]} onChange={setAction} />
        </Menu>
      }
    >
      <div>
      {audit.isError ? (
        <Empty>{audit.error.message}</Empty>
      ) : !audit.data ? (
        <SectionSkeleton />
      ) : !entries.length ? (
        <Panel>
          <Row muted label="Nothing recorded yet." />
        </Panel>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full text-left">
            <thead className="text-xs text-muted">
              <tr className="border-b border-line">
                <th className="py-2 pr-3 pl-4 font-medium">When</th>
                <th className="py-2 pr-3 font-medium">Who</th>
                <th className="py-2 pr-4 font-medium">What</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line align-top">
              {entries.map((e) => (
                <tr key={e.id}>
                  <td className="py-2.5 pr-3 pl-4 whitespace-nowrap">
                    <When ts={e.at} />
                  </td>
                  {/* The IP address goes under who, so the log fits settings' column, as Linear's does. */}
                  <td className="py-2.5 pr-3 whitespace-nowrap">
                    {e.person ? `@${e.actor}` : (SYSTEM[e.actor] ?? e.actor)}
                    {e.ip && <span className="block font-mono text-xs text-muted">{e.ip}</span>}
                  </td>
                  <td className="py-2.5 pr-4">
                    {LABELS[e.action] ?? e.action}
                    {e.target && <span className="font-medium"> {e.action.startsWith('member.') || e.action === 'role.changed' || e.action === 'access.approved' ? `@${e.target}` : e.target}</span>}
                    {/* A join's detail is how they joined, named as People names it. */}
                    {e.detail && <span className="block text-muted">{e.action === 'member.joined' && JOINED[e.detail] ? joinedBy(e.detail) : e.detail}</span>}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {audit.hasNextPage && (
        <Button className="mt-4 ml-4" busy={audit.isFetchingNextPage} onClick={() => void audit.fetchNextPage()}>
          Show older
        </Button>
      )}
      </div>
    </Page>
  );
}
