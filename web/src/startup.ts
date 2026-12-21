
/** Takes a sign-in link's token (`/#token=prattle_...`) out of the address bar, so it isn't kept in history. */
export function takeLinkToken(): string | null {
  const token = new URLSearchParams(location.hash.slice(1)).get('token');
  if (token) history.replaceState(history.state, '', location.pathname + location.search);
  return token;
}

// Read once at load, before the router starts.
export const linkToken = takeLinkToken();

export const CONSENT = 'prattle:consent';

/** Signing out or deleting the account leaves nothing of it in this browser: everything the web view keeps is under `prattle:`. */
export function forgetBrowser() {
  try {
    for (const key of Object.keys(localStorage)) if (key.startsWith('prattle:')) localStorage.removeItem(key);
  } catch {}
}

/** After signing in elsewhere (GitHub, or a sign-in link in this tab), the consent page to come back to, for 10 minutes. */
export function pendingConsent(): string | null {
  try {
    const { to, at: since } = (JSON.parse(localStorage.getItem(CONSENT) ?? 'null') ?? {}) as { to?: unknown; at?: number };
    return typeof to === 'string' && (to.startsWith('/oauth/authorize?') || to.startsWith('/login?')) && Date.now() - (since ?? 0) < 10 * 60_000 ? to : null;
  } catch {
    return null;
  }
}

// The page's path, as the server's routes name it.
let here = location.pathname;

/** An invite: the workspace's link, `/join/<code>`. */
export const joinCode = linkToken ? null : (/^\/join\/([\w-]+)$/.exec(here)?.[1] ?? null);

/** An invitation by email, `/invite/<code>#<proof>`; the proof, which signs the invitee in, is taken out of the address bar. */
export const invitation = (() => {
  const code = /^\/invite\/(iv_[\w-]{22})$/.exec(here)?.[1];
  if (!code || linkToken) return null;
  const proof = location.hash.length > 1 ? decodeURIComponent(location.hash.slice(1)) : null;
  if (proof) history.replaceState(history.state, '', location.pathname + location.search);
  return { code, proof };
})();

/** An emailed sign-in link, `/signin/email#<token>`, taken out of the address bar like a sign-in link. */
export const emailLink = (() => {
  const pages = ['/signin/email'];
  if (linkToken || !pages.includes(here) || location.hash.length < 2) return null;
  const token = decodeURIComponent(location.hash.slice(1));
  history.replaceState(history.state, '', location.pathname + location.search);
  return token;
})();
