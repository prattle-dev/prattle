import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Mail } from 'lucide-react';
import { useEffect, useState, type FormEvent, type ReactNode } from 'react';
import { ApiError, api } from '../api/client.ts';
import { useConfig, useEmailStart, useEmailVerify, useJoin, useLinkOwner, useLogin, useLogout } from '../api/queries.ts';
import type { InvitationPreview, Member, SignInResponse } from '../api/types.ts';
import { BRAND, CLI } from '../brand.ts';
import { Button, ErrorText, fieldOf } from '../components/ui.tsx';
import { cx } from '../lib/format.ts';
import { Card, Lead, Splash } from './Card.tsx';

const Cmd = ({ children }: { children: ReactNode }) => <code className="rounded bg-code px-1 font-mono text-[0.9em]">{children}</code>;

/** The code step's lead: where the code went. */
export const CodeLead = ({ address }: { address: string }) => (
  <Lead>
    We sent a code to <span className="font-medium text-fg">{address}</span>.
  </Lead>
);

export function GitHubMark() {
  return (
    <svg viewBox="0 0 16 16" width={16} height={16} aria-hidden fill="currentColor">
      <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0016 8c0-4.42-3.58-8-8-8z" />
    </svg>
  );
}

export function GoogleMark() {
  return (
    <svg viewBox="0 0 18 18" width={16} height={16} aria-hidden>
      <path fill="#4285F4" d="M17.64 9.2c0-.64-.06-1.25-.16-1.84H9v3.48h4.84a4.14 4.14 0 0 1-1.8 2.72v2.26h2.92c1.7-1.57 2.68-3.88 2.68-6.62z" />
      <path fill="#34A853" d="M9 18c2.43 0 4.47-.8 5.96-2.18l-2.92-2.26c-.8.54-1.84.86-3.04.86-2.34 0-4.32-1.58-5.03-3.7H.96v2.33A9 9 0 0 0 9 18z" />
      <path fill="#FBBC05" d="M3.97 10.72A5.4 5.4 0 0 1 3.68 9c0-.6.1-1.18.29-1.72V4.95H.96A9 9 0 0 0 0 9c0 1.45.35 2.83.96 4.05l3.01-2.33z" />
      <path fill="#EA4335" d="M9 3.58c1.32 0 2.5.45 3.44 1.35l2.58-2.58A9 9 0 0 0 .96 4.95l3.01 2.33C4.68 5.16 6.66 3.58 9 3.58z" />
    </svg>
  );
}

export const fieldClass = 'h-9 w-full rounded-lg border border-line bg-canvas px-3 outline-none transition-shadow placeholder:text-faint focus:border-focus focus:ring-3 focus:ring-focus/20';
export const inputClass = `mt-1.5 ${fieldClass}`;

export interface Provider {
  href: string;
  mark: ReactNode;
  label: string;
}

/**
 * The ways to sign in, after linear.app's: a full-width button each, the first one filled. With a provider to
 * offer too, the emailed code is a step of its own behind "Continue with email", with a way back to the others
 * ("Other ways to sign up" with `signup`). `note`, a line about the page, sits just under the buttons.
 * `footer`, the link to the other page, goes last; on the email step the way back joins it there, as one group. `sent`
 * hides them all once a code is on its way.
 */
export function Methods({ providers, email, sent, signup, note, footer }: { providers: Provider[]; email?: ReactNode; sent: boolean; signup?: boolean; note?: ReactNode; footer?: ReactNode }) {
  const [byEmail, setByEmail] = useState(false);
  const emailStep = !!email && (byEmail || !providers.length);
  const back = emailStep && providers.length > 0 && !sent && (
    <button type="button" className="text-fg underline underline-offset-2" onClick={() => setByEmail(false)}>
      Other ways to sign {signup ? 'up' : 'in'}
    </button>
  );
  return (
    <>
      {emailStep ? (
        email
      ) : (
        <div className="space-y-3">
          {providers.map((p, i) => (
            <a key={p.href} href={p.href} className={cx('flex w-full items-center justify-center gap-2 font-medium', i ? 'bg-btn shadow-[inset_0_0_0_1px_var(--btn-ring)] hover:bg-btn-hover' : 'bg-accent text-white hover:bg-accent-hover')}>
              {p.mark}
              {p.label}
            </a>
          ))}
          {email && (
            <Button icon={Mail} className="w-full" onClick={() => setByEmail(true)}>
              Continue with email
            </Button>
          )}
        </div>
      )}
      {note && !sent && <p className="mt-3 text-center text-muted">{note}</p>}
      {footer ? (
        !sent && (
          <div className="mt-8 space-y-2 text-center text-muted [&_:is(a,button)]:inline-block [&_:is(a,button)]:-my-3 [&_:is(a,button)]:py-3">
            {back && <p>{back}</p>}
            <p>{footer}</p>
          </div>
        )
      ) : (
        back && <p className="mt-4 text-center [&_button]:inline-block [&_button]:-my-3 [&_button]:py-3">{back}</p>
      )}
    </>
  );
}

/**
 * An emailed 6-digit code: the address first, then the code. With `link`, adds the address to the signed-in person.
 * The code signs in as soon as its sixth digit is typed or pasted; a new code can be sent after 30 seconds.
 */
export function EmailCodeForm({
  link,
  onDone,
  onSent,
}: {
  link?: boolean;
  onDone?: (next?: string) => void;
  onSent?: (address: string | null) => void;
}) {
  const start = useEmailStart();
  const verify = useEmailVerify();
  const [email, setEmail] = useState('');
  const [code, setCode] = useState('');
  const [sent, setSent] = useState<string | null>(null);
  const [sentAt, setSentAt] = useState(0);
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!sent) return;
    const t = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, [sent]);
  const send = (address: string) =>
    start.mutate(
      {
        email: address,
        ...(link && { link }),
      },
      {
        onSuccess: (res) => {
          setSent(res.sent);
          onSent?.(res.sent);
          setSentAt(Date.now());
          setNow(Date.now());
        },
      },
    );
  const submit = (value: string) => {
    if (value.length !== 6 || verify.isPending || !sent) return;
    verify.mutate(
      { email: sent, code: value },
      {
        onSuccess: (_res) =>
          onDone?.(
          ),
        onError: () => setCode(''),
      },
    );
  };
  if (!sent) {
    return (
      <form
        onSubmit={(e) => {
          e.preventDefault();
          const address = fieldOf(e.currentTarget, 'email').trim();
          setEmail(address);
          send(address);
        }}
      >
        <label htmlFor="email" className={link ? 'block font-medium' : 'sr-only'}>
          {link ? 'Email address' : 'Work email'}
        </label>
        <input id="email" name="email" type="email" required value={email} onChange={(e) => setEmail(e.target.value)} autoComplete="email" autoFocus={!link} placeholder={link ? 'you@company.com' : 'Enter your email address…'} aria-invalid={!!start.error} className={link ? inputClass : fieldClass} />
        <ErrorText error={start.error} />
        <Button type="submit" variant={link ? 'secondary' : 'primary'} className="mt-3 h-9 w-full" busy={start.isPending}>
          {start.isPending ? 'Sending a code…' : 'Email me a code'}
        </Button>
      </form>
    );
  }
  const wait = Math.max(0, 30 - Math.floor((now - sentAt) / 1000));
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        const digits = fieldOf(e.currentTarget, 'code').replace(/\D/g, '').slice(0, 6);
        setCode(digits);
        submit(digits);
      }}
    >
      {!onSent && (
        <p className="mb-4 text-muted">
          We sent a code to <span className="font-medium text-fg">{sent}</span>.
        </p>
      )}
      <label htmlFor="code" className={link ? 'block font-medium' : 'sr-only'}>
        Code
      </label>
      <input
        id="code"
        name="code"
        required
        pattern="[0-9]{6}"
        title="The 6-digit code from the email"
        value={code}
        onChange={(e) => {
          const digits = e.target.value.replace(/\D/g, '').slice(0, 6);
          setCode(digits);
          if (verify.error) verify.reset();
          submit(digits);
        }}
        inputMode="numeric"
        autoComplete="one-time-code"
        maxLength={6}
        autoFocus
        placeholder="123456"
        aria-invalid={!!verify.error}
        aria-describedby="code-help"
        className={`${link ? inputClass : fieldClass} h-11 text-center font-mono text-lg tracking-[0.5em] ${verify.error ? 'border-danger' : ''}`}
      />
      <ErrorText error={verify.error ?? start.error} />
      <Button type="submit" variant="primary" className="mt-3 h-9 w-full" busy={verify.isPending}>
        {verify.isPending ? 'Checking…' : link ? 'Add address' : 'Continue'}
      </Button>
      <p id="code-help" className={cx('mt-4 flex flex-wrap items-center gap-2 text-xs text-muted', link ? 'justify-between' : 'justify-center gap-x-4')}>
        <button type="button" className="hover:text-fg hover:underline" onClick={() => (setSent(null), onSent?.(null), start.reset(), verify.reset(), setCode(''))}>
          Use another address
        </button>
        {wait > 0 ? (
          <span aria-live="polite">Send a new code in {wait} s</span>
        ) : (
          <button type="button" className="font-medium text-link hover:underline disabled:opacity-60" disabled={start.isPending} onClick={() => (verify.reset(), setCode(''), send(email.trim()))}>
            {start.isPending ? 'Sending…' : 'Send a new code'}
          </button>
        )}
      </p>
    </form>
  );
}

/** `fallback`: shown under other ways to sign in, so its button isn't the filled one. */
function TokenForm({ fallback }: { fallback?: boolean }) {
  const login = useLogin();
  const [token, setToken] = useState('');
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    login.mutate({ token: fieldOf(e.currentTarget, 'token').trim() });
  };
  return (
    <form onSubmit={submit}>
      <label htmlFor="token" className="block font-medium">
        Token
      </label>
      <input id="token" name="token" type="password" required value={token} onChange={(e) => setToken(e.target.value)} autoComplete="off" placeholder="prattle_…" className={`${inputClass} font-mono`} />
      <ErrorText error={login.error} />
      <Button type="submit" variant={fallback ? 'secondary' : 'primary'} className="mt-4 h-9 w-full" busy={login.isPending}>
        Sign in
      </Button>
    </form>
  );
}

/**
 * Signed out: the sign-in methods the workspace allows (GitHub in GitHub mode, Google, an emailed code),
 * and a sign-in link's token outside GitHub mode. `title` and `note` are for pages that need a sign-in first.
 */
export function SignIn({ title, note }: { title?: string; note?: string }) {
  const config = useConfig();
  const [sent, setSent] = useState<string | null>(null);
  if (config.isPending) return <Splash />;
  const workspace = config.data?.workspace ?? BRAND;
  const org = config.data?.github;
  const methods = config.data?.methods ?? [];
  const github = !!org && methods.includes('github');
  const google = methods.includes('google');
  const email = methods.includes('email');
  const lead = github ? `For members of the ${org} GitHub organization.` : null;

  if (!github && !google && !email) {
    return (
      <Card title={title ?? `Sign in to ${workspace}`}>
        <Lead>
          Open the sign-in link you were sent, or paste its token here. The first run of <Cmd>{CLI} serve</Cmd> prints a link for the owner, and owners add people with <Cmd>{CLI} add-human</Cmd>.{note && ` ${note}`}
        </Lead>
        <div className="mt-6">
          <TokenForm />
        </div>
      </Card>
    );
  }
  // From the consent page, GitHub and Google bring the person straight back to it, so the MCP client that opened it
  // in a popup can still hear from it.
  const back = location.pathname === '/oauth/authorize' ? `?next=${encodeURIComponent(location.pathname + location.search)}` : '';
  const providers: Provider[] = [
    ...(github ? [{ href: `/api/github/login${back}`, mark: <GitHubMark />, label: 'Continue with GitHub' }] : []),
    ...(google ? [{ href: `/api/google/login${back}`, mark: <GoogleMark />, label: 'Continue with Google' }] : []),
  ];
  return (
    <Card title={sent ? 'Check your email' : (title ?? `Sign in to ${workspace}`)}>
      {sent ? <CodeLead address={sent} /> : (lead || note) && <Lead>{[lead, note].filter(Boolean).join(' ')}</Lead>}
      <div className="mt-6">
        <Methods providers={providers} email={email && <EmailCodeForm onSent={setSent} />} sent={!!sent} />
      </div>
      {!org && !sent && (
        <details className="mt-8 text-center">
          <summary className="cursor-pointer text-xs text-muted hover:text-fg">Sign in with a link from an owner</summary>
          <div className="mt-3 text-left">
            <TokenForm fallback />
          </div>
        </details>
      )}
    </Card>
  );
}

/**
 * /signin/email#<token>: the link from a sign-in email. It names who it signs in as, and who this browser is signed in
 * as when that's someone else, above a button, so a mail scanner can't use it up and a forwarded link can't switch
 * people unseen. It works only in the browser that asked for the code; anywhere else, the person types the code. A
 * token the server refused (used, expired or mistyped) leads back to signing in.
 */
export function EmailLinkSignIn({ token, onDone }: { token: string; onDone: () => void }) {
  const config = useConfig();
  const preview = useQuery({
    queryKey: ['email-link', token],
    retry: false,
    staleTime: Infinity,
    queryFn: () => api<{ email: string; here: boolean; current: string | null }>('/api/email/link', { link: token }),
  });
  const verify = useEmailVerify();
  if ([preview.error, verify.error].some((e) => e instanceof ApiError && [400, 403].includes(e.status))) {
    return (
      <Card title="This sign-in link has expired or is incomplete">
        <Button variant="primary" className="mt-6 h-9 w-full" onClick={onDone}>
          Sign in again
        </Button>
      </Card>
    );
  }
  if (preview.isPending) return <Splash />;
  const title = `Sign in to ${config.data?.workspace ?? BRAND}`;
  if (preview.isError) {
    return (
      <Card title={title}>
        <ErrorText error={preview.error} />
      </Card>
    );
  }
  const { email, here, current } = preview.data;
  const as = <span className="font-medium text-fg">{email}</span>;
  if (!here) {
    return (
      <Card title={title}>
        <Lead>Enter the code from the email to sign in as {as} here.</Lead>
        <EmailCode email={email} onDone={onDone} />
      </Card>
    );
  }
  return (
    <Card title={title}>
      <Lead>
        {current ? (
          <>
            You’re signed in as <span className="font-medium text-fg">{current}</span>. Continue as {as}?
          </>
        ) : (
          <>You’ll be signed in as {as}.</>
        )}
      </Lead>
      <ErrorText error={verify.error} />
      <Button variant="primary" className="mt-5 h-9 w-full" busy={verify.isPending} onClick={() => verify.mutate({ link: token }, { onSuccess: onDone })}>
        Continue
      </Button>
    </Card>
  );
}


/**
 * Signed in, but not a member of this workspace: an owner removed them, and the server's message says so.
 */
export function NoAccess({
  workspace,
  message,
}: {
  workspace?: string;
  message: string;
}) {
  const logout = useLogout();
  const removed = message.startsWith('An owner removed you');
  let actions = (
    <Button variant="primary" className="mt-5 h-9 w-full" disabled={logout.isPending} onClick={() => logout.mutate()}>
      Sign in as someone else
    </Button>
  );
  return (
    <Card title={workspace ? `You aren’t in ${workspace}` : 'No access'}>
      {/* A removed person can't join again until an owner adds them back; the server's message says so. */}
      <Lead>{workspace && !removed ? `Ask someone in ${workspace} to invite you, or sign in with the account you use there.` : message}</Lead>
      {actions}
    </Card>
  );
}

/**
 * /invite/<code>#<proof>: an invitation by email. With the proof from the email, Join signs the person in as
 * the invited address. Without it (a copied link), a code emailed to that address does. `member`: already in
 * this workspace.
 */
export function Invitation({
  code,
  proof,
  member,
  onDone,
}: {
  code: string;
  proof: string | null;
  member: boolean;
  onDone: () => void;
}) {
  const path = `/api/invite/${code}`;
  const config = useConfig();
  // A member, the invitation's own invitee once it's used included, isn't asked about it at all.
  const preview = useQuery({ queryKey: ['invitation', code], retry: false, staleTime: Infinity, enabled: !member, queryFn: () => api<InvitationPreview>(path) });
  const qc = useQueryClient();
  // A header, so a 401 here doesn't sign anyone out.
  const accept = useMutation({ mutationFn: () => api<SignInResponse>(path, proof ? { proof } : {}, {}) });
  const start = useEmailStart();
  if (member) {
    const workspace = config.data?.workspace;
    if (!workspace) return <Splash />;
    return (
      <Card title={`You’re already in ${workspace}`}>
        <Button variant="primary" className="mt-5 h-9 w-full" onClick={onDone}>
          Open {workspace}
        </Button>
      </Card>
    );
  }
  if (preview.isPending) return <Splash />;
  if (preview.isError) {
    return (
      <Card title="This invitation doesn’t work">
        <Lead>{preview.error.message}</Lead>
        <Button variant="primary" className="mt-5 h-9 w-full" onClick={onDone}>
          Continue
        </Button>
      </Card>
    );
  }
  const { workspace, email, invited_by } = preview.data;
  const joined = () => {
    void qc.resetQueries({ predicate: (q) => q.queryKey[0] !== 'config' });
    onDone();
  };
  const join = () =>
    accept.mutate(undefined, {
      onSuccess: (_res) => {
        joined();
      },
    });
  const joinButton = (
    <Button variant="primary" className="mt-5 h-9 w-full" busy={accept.isPending} onClick={join}>
      Join {workspace}
    </Button>
  );
  let note: ReactNode = '';
  let action = joinButton;
  if (!proof) {
    note = ' Sign in with that address to join.';
    action = (
      <Button variant="primary" className="mt-5 h-9 w-full" busy={start.isPending} onClick={() => start.mutate({ email })}>
        Email a code to {email}
      </Button>
    );
  }
  if (start.data) {
    return (
      <Card title="Check your email">
        <CodeLead address={start.data.sent} />
        <EmailCode email={start.data.sent} onDone={joined} />
      </Card>
    );
  }
  return (
    <Card title={`Join ${workspace}`}>
      <Lead>
        @{invited_by} invited <span className="font-medium text-fg">{email}</span>.{note}
      </Lead>
      <ErrorText error={accept.error ?? start.error} />
      {action}
    </Card>
  );
}

/**
 * A code emailed to `email`, typed in, which signs in with that address, here: the server's one workspace.
 * `onDone` gets where to go.
 */
export function EmailCode({
  email,
  onDone,
}: {
  email: string;
  onDone: (next: string) => void;
}) {
  const [code, setCode] = useState('');
  const verify = useEmailVerify();
  const go = useMutation({
    mutationFn: async (value: string) => {
      await verify.mutateAsync({ email, code: value });
      return location.pathname;
    },
    onSuccess: onDone,
    onError: () => setCode(''),
  });
  const submit = (value: string) => {
    if (value.length === 6 && !go.isPending) go.mutate(value);
  };
  let id = `code-${email}`;
  let verb = 'Continue';
  let look = { form: 'mt-6', row: '', field: 'h-11 text-lg tracking-[0.5em]', button: 'mt-3 h-9 w-full' };
  return (
    <form
      className={look.form}
      onSubmit={(e) => {
        e.preventDefault();
        submit(fieldOf(e.currentTarget, 'code').replace(/\D/g, '').slice(0, 6));
      }}
    >
      <label htmlFor={id} className="sr-only">
        Code
      </label>
      <div className={look.row}>
        <input
          id={id}
          name="code"
          required
          pattern="[0-9]{6}"
          title="The 6-digit code from the email"
          value={code}
          onChange={(e) => {
            const digits = e.target.value.replace(/\D/g, '').slice(0, 6);
            setCode(digits);
            if (go.error) go.reset();
            submit(digits);
          }}
          inputMode="numeric"
          autoComplete="one-time-code"
          maxLength={6}
          autoFocus
          placeholder="123456"
          aria-invalid={!!go.error}
          className={cx(fieldClass, 'text-center font-mono', look.field, go.error && 'border-danger')}
        />
        <Button type="submit" variant="primary" className={look.button} busy={go.isPending}>
          {go.isPending ? 'Checking…' : verb}
        </Button>
      </div>
      <ErrorText error={go.error} />
    </form>
  );
}


/** Signed in, but an owner hasn't approved the join yet: why, when the server says (`note`). */
export function Pending({ workspace, handle, note }: { workspace: string; handle: string; note?: string }) {
  const logout = useLogout();
  return (
    <Card title="Waiting for approval">
      <Lead>
        You’re signed in as @{handle}. {note ?? `An owner of ${workspace} needs to approve you.`}
      </Lead>
      <Button className="mt-5 h-9 w-full" onClick={() => logout.mutate()}>
        Sign out
      </Button>
    </Card>
  );
}

/** A sign-in link can carry anyone's token, so say whose account it opens before using it. */
export function LinkSignIn({ token, current, onDone }: { token: string; current: Member | null; onDone: () => void }) {
  const owner = useLinkOwner(token);
  const login = useLogin();
  const who = owner.data?.me;
  const same = !!who && current?.id === who.id;
  useEffect(() => {
    if (same) onDone();
  }, [same, onDone]);
  if (owner.isPending || same) return <Splash />;

  if (!who) {
    return (
      <Card title="This sign-in link doesn’t work">
        <Lead>{owner.error ? owner.error.message : 'Its token was revoked or replaced. Ask an owner for a new link.'}</Lead>
        <Button variant="primary" className="mt-5 h-9 w-full" onClick={onDone}>
          Continue
        </Button>
      </Card>
    );
  }
  return (
    <Card title={`Sign in as @${who.handle}?`}>
      <Lead>
        This link opens @{who.handle}’s account in {owner.data?.workspace}.{who.admin ? ` @${who.handle} is an owner.` : ''}{' '}
        {current ? `You’re signed in as @${current.handle} now. Continuing switches you to @${who.handle}.` : 'Only continue if the link was meant for you.'}
      </Lead>
      <ErrorText error={login.error} />
      <div className="mt-5 flex flex-wrap-reverse gap-2">
        <Button className="h-9 flex-1" onClick={onDone}>
          Cancel
        </Button>
        <Button variant="primary" className="h-9 flex-1" disabled={login.isPending} onClick={() => login.mutate({ token }, { onSuccess: onDone })}>
          Sign in as @{who.handle}
        </Button>
      </div>
    </Card>
  );
}


/** /join/<code>: pick a handle and become a member. */
export function Join({ code, current, onDone }: { code: string; current: Member | null; onDone: () => void }) {
  const config = useConfig();
  const join = useJoin();
  const [typed, setTyped] = useState<string | null>(null);
  let handle = typed ?? '';
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    join.mutate({ code, handle: fieldOf(e.currentTarget, 'handle').trim().toLowerCase() }, { onSuccess: onDone });
  };
  return (
    <Card title={`Join ${config.data?.workspace ?? BRAND}`}>
      {current && <Lead>You’re signed in as @{current.handle}. Joining signs you in as the new member instead.</Lead>}
      <form onSubmit={submit} className="mt-5">
        <label htmlFor="handle" className="block font-medium">
          Handle
        </label>
        <input id="handle" name="handle" required value={handle} onChange={(e) => setTyped(e.target.value)} autoFocus autoComplete="off" spellCheck={false} placeholder="alice" className="mt-1.5 h-9 w-full rounded-lg border border-line bg-canvas px-3 outline-none focus:border-focus" />
        <ErrorText error={join.error} />
        <Button type="submit" variant="primary" className="mt-4 h-9 w-full" busy={join.isPending}>
          Join
        </Button>
      </form>
    </Card>
  );
}
