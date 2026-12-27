import type { ErrorResponse } from './types.ts';

export class ApiError extends Error {
  readonly status: number;
  /** The answer's JSON, for routes that say more than `error`. */
  readonly body: unknown;
  constructor(message: string, status: number, body?: unknown) {
    super(message);
    this.status = status;
    this.body = body;
  }
}

let signedOut = () => {};
/** Called when a request finds the session gone (token revoked or cookie cleared). */
export function onSignedOut(handler: () => void) {
  signedOut = handler;
}

/** For a read that answers null when signed out: a 401 becomes null, and any other failure stays one. */
export function nullIfSignedOut(err: unknown): null {
  if (err instanceof ApiError && err.status === 401) return null;
  throw err;
}

/** GET when `body` is undefined, otherwise POST it as JSON, unless `method` says DELETE. Paths are the server's, as on a self-hosted server. */
export async function api<T>(path: string, body?: unknown, headers?: Record<string, string>, method?: 'DELETE'): Promise<T> {
  // A request that never got an answer is status 0; the browser's own words ("Failed to fetch") aren't for people.
  let url = path;
  const res = await fetch(url, {
    method: method ?? (body === undefined ? 'GET' : 'POST'),
    headers: { ...(body !== undefined && { 'content-type': 'application/json' }), ...headers },
    body: body === undefined ? undefined : JSON.stringify(body),
  }).catch(() => {
    throw new ApiError('Check your connection, then try again.', 0);
  });
  const data: unknown = await res.json().catch(() => ({}));
  if (!res.ok) {
    if (res.status === 401 && !headers && !['/api/me', '/api/login', '/api/join', '/api/email/verify'].includes(path)) signedOut();
    throw new ApiError((data as Partial<ErrorResponse>).error ?? 'Something went wrong. Try again in a moment.', res.status, data);
  }
  if (body !== undefined && JOINS.test(path) && (data as { me?: unknown }).me) sessionStorage.setItem(JOINED, '1');
  return data as T;
}

/** The ways of joining a workspace, and the note one leaves for the page it opens (justJoined). */
const JOINS = /\/api\/(join|invite\/[^/]+)$/;
const JOINED = 'prattle:joined';

/** Whether the person joined just before this page opened, once: the first thing to show them is how to connect their agent. */
export function justJoined(): boolean {
  const joined = sessionStorage.getItem(JOINED) === '1';
  sessionStorage.removeItem(JOINED);
  return joined;
}
