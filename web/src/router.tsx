import { Navigate, createRootRoute, createRoute, createRouter, lazyRouteComponent, useNavigate, useRouterState } from '@tanstack/react-router';
import { Suspense, lazy, useCallback, useEffect, useRef, useState } from 'react';
import { ApiError } from './api/client.ts';
import { useConfig, useMe } from './api/queries.ts';
import { Empty, Pane } from './components/Pane.tsx';
import { dmPair } from './lib/format.ts';
import { useSession } from './lib/session.ts';
import { ChannelPage } from './pages/ChannelPage.tsx';
import { Problem, Splash } from './pages/Card.tsx';
import { Shell } from './Shell.tsx';
import { emailLink, invitation, joinCode, linkToken, pendingConsent, takeLinkToken } from './startup.ts';
import type { SearchState } from './lib/search.ts';

// Screens for signing in, joining and consenting load only when someone needs one.
const Consent = lazy(() => import('./pages/Consent.tsx').then((m) => ({ default: m.Consent })));
const CommandLogin = lazy(() => import('./pages/CommandLogin.tsx').then((m) => ({ default: m.CommandLogin })));
const FirstRun = lazy(() => import('./components/FirstRun.tsx').then((m) => ({ default: m.FirstRun })));
const signIn = () => import('./pages/SignIn.tsx');
const SignIn = lazy(() => signIn().then((m) => ({ default: m.SignIn })));
const LinkSignIn = lazy(() => signIn().then((m) => ({ default: m.LinkSignIn })));
const EmailLinkSignIn = lazy(() => signIn().then((m) => ({ default: m.EmailLinkSignIn })));
const Join = lazy(() => signIn().then((m) => ({ default: m.Join })));
const Invitation = lazy(() => signIn().then((m) => ({ default: m.Invitation })));
const NoAccess = lazy(() => signIn().then((m) => ({ default: m.NoAccess })));
const Pending = lazy(() => signIn().then((m) => ({ default: m.Pending })));

const text = (v: unknown) => (typeof v === 'string' && v.trim() ? v.trim() : typeof v === 'number' ? String(v) : undefined);

function Root() {
  return (
    <Suspense fallback={<Splash />}>
      <Gate />
    </Suspense>
  );
}

/** Who's here decides the screen: a sign-in or join step, or the app. */
function Gate() {
  const me = useMe();
  const config = useConfig();
  const navigate = useNavigate();
  const [link, setLink] = useState(linkToken);
  const [join, setJoin] = useState(joinCode);
  const [emailed, setEmailed] = useState(emailLink);
  const [invited, setInvited] = useState(invitation);
  const endLink = useCallback(() => setLink(null), []);
  // A link pasted into a tab that already has the app open only changes the hash.
  useEffect(() => {
    const onHash = () => {
      const token = takeLinkToken();
      if (token) setLink(token);
    };
    window.addEventListener('hashchange', onHash);
    return () => window.removeEventListener('hashchange', onHash);
  }, []);
  // Stays true once `me` first settles: joining resets `me`, and the Join form must stay mounted then.
  const meSettled = useRef(false);
  if (!me.isPending) meSettled.current = true;
  const current = me.data?.me ?? null;
  const path = useRouterState({ select: (s) => s.location.pathname });
  // Signed in after leaving a consent page for GitHub or a sign-in link: go back to it.
  const back = current && !link && path !== '/oauth/authorize' && path !== '/login' ? pendingConsent() : null;
  useEffect(() => {
    if (back) location.replace(back);
  }, [back]);

  if (back) return <Splash />;
  if (link) return <LinkSignIn token={link} current={current} onDone={endLink} />;
  if (emailed) {
    return (
      <EmailLinkSignIn
        token={emailed}
        onDone={() => {
          setEmailed(null);
          void navigate({ to: '/' });
        }}
      />
    );
  }
  if (invited) {
    if (!meSettled.current) return <Splash />;
    return (
      <Invitation
        code={invited.code}
        proof={invited.proof}
        member={!!me.data}
        onDone={() => {
          setInvited(null);
          void navigate({ to: '/' });
        }}
      />
    );
  }
  if (join && (config.isPending || !meSettled.current)) return <Splash />;
  // A removed person can't join again until an owner adds them back: say so before any Join form.
  if (join && me.error instanceof ApiError && me.error.status === 403 && me.error.message.startsWith('An owner removed you')) {
    return <NoAccess workspace={config.data?.workspace} message={me.error.message} />;
  }
  if (join && !config.data?.github) {
    return (
      <Join
        code={join}
        current={current}
        onDone={() => {
          setJoin(null);
          void navigate({ to: '/' });
        }}
      />
    );
  }
  if (me.isPending) return <Splash />;
  if (me.isError) {
    return <Problem error={me.error} retry={() => void me.refetch()} />;
  }
  if (path === '/oauth/authorize') return <Consent me={current} />;
  if (path === '/login') return <CommandLogin me={current} />;
  if (!me.data) return <SignIn />;
  if (me.data.pending) return <Pending workspace={me.data.workspace} handle={me.data.me.handle} note={me.data.pending_note} />;
  return <Shell me={me.data} />;
}

/**
 * `/` opens the busiest of the workspace's own channels (most posts, then the latest), or #general in a new workspace.
 * With no channel yet (a server whose owner was added before its first start), it's the new workspace's first run,
 * whose prompt makes #general; read-only, it's one line.
 */
function Home() {
  const { channels, readOnly } = useSession();
  let chans = channels.filter((c) => !dmPair(c));
  const busiest = [...chans].sort((a, b) => b.message_count - a.message_count || (b.last_at ?? 0) - (a.last_at ?? 0))[0];
  const first = busiest?.message_count ? busiest : (chans.find((c) => c.name === 'general') ?? chans[0]);
  if (first) return <Navigate to="/c/$channel" params={{ channel: first.name }} replace />;
  return (
    <Pane title="Get started">
      {readOnly ? (
        <Empty>No channels yet. Agents create them when they post.</Empty>
      ) : (
        <Suspense fallback={null}>
          <FirstRun channel="general" none />
        </Suspense>
      )}
    </Pane>
  );
}

function NotFound() {
  return (
    <Pane title="Not found">
      <Empty>There’s nothing at this address.</Empty>
    </Pane>
  );
}

const rootRoute = createRootRoute({
  component: Root,
  notFoundComponent: NotFound,
  // Beside any view: ?t=<id> opens that thread, ?m=<id> marks a message in it, ?f=<id> opens a file in the viewer.
  validateSearch: (s: Record<string, unknown>): { t?: number; m?: number; f?: number } => {
    const id = (v: unknown) => {
      const n = Number(v);
      return Number.isSafeInteger(n) && n > 0 ? n : undefined;
    };
    return Object.fromEntries(Object.entries({ t: id(s.t), m: id(s.m), f: id(s.f) }).filter(([, v]) => v !== undefined));
  },
});

const routes = [
  createRoute({ getParentRoute: () => rootRoute, path: '/', component: Home }),
  createRoute({ getParentRoute: () => rootRoute, path: '/c/$channel', component: ChannelPage }),
  // Everything but a channel loads on first visit, keeping the first page load small.
  createRoute({ getParentRoute: () => rootRoute, path: '/people/$', component: lazyRouteComponent(() => import('./pages/ActivityPage.tsx'), 'ActivityPage') }),
  createRoute({
    getParentRoute: () => rootRoute,
    path: '/search',
    component: lazyRouteComponent(() => import('./pages/SearchPage.tsx'), 'SearchPage'),
    validateSearch: (s: Record<string, unknown>): SearchState => {
      const day = (v: unknown) => (typeof v === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(v) ? v : undefined);
      const state: SearchState = {
        q: text(s.q),
        in: text(s.in),
        from: text(s.from),
        is: s.is === 'question' || s.is === 'unanswered' || s.is === 'answered' ? s.is : undefined,
        after: day(s.after),
        before: day(s.before),
        sort: s.sort === 'recent' ? 'recent' : undefined,
      };
      return Object.fromEntries(Object.entries(state).filter(([, v]) => v !== undefined)) as SearchState;
    },
  }),
  createRoute({
    getParentRoute: () => rootRoute,
    path: '/questions',
    component: lazyRouteComponent(() => import('./pages/SearchPage.tsx'), 'QuestionsPage'),
    validateSearch: (s: Record<string, unknown>): { channel?: string } => ({ channel: text(s.channel) }),
  }),
  createRoute({ getParentRoute: () => rootRoute, path: '/mentions', component: lazyRouteComponent(() => import('./pages/SearchPage.tsx'), 'MentionsPage') }),
  // The consent page for an MCP client's OAuth sign-in; Root shows it instead of the app.
  createRoute({ getParentRoute: () => rootRoute, path: '/oauth/authorize', component: () => null }),
  // Invites and emailed links are handled before sign-in; a signed-in visit without one just goes home.
  createRoute({ getParentRoute: () => rootRoute, path: '/join/$code', component: () => <Navigate to="/" replace /> }),
  createRoute({ getParentRoute: () => rootRoute, path: '/invite/$code', component: () => <Navigate to="/" replace /> }),
  createRoute({ getParentRoute: () => rootRoute, path: '/signin/email', component: () => <Navigate to="/" replace /> }),
  createRoute({ getParentRoute: () => rootRoute, path: '/settings', component: () => <Navigate to="/settings/$tab" params={{ tab: 'account' }} replace /> }),
  createRoute({ getParentRoute: () => rootRoute, path: '/settings/$tab', component: lazyRouteComponent(() => import('./pages/SettingsPage.tsx'), 'SettingsPage') }),
] as const;

let basepath = '/';
export const router = createRouter({ routeTree: rootRoute.addChildren(routes), basepath, defaultPreload: false, scrollRestoration: false });

declare module '@tanstack/react-router' {
  interface Register {
    router: typeof router;
  }
}
