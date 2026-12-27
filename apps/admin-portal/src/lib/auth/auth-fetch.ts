/**
 * Browser-side authenticated fetch helper.
 *
 * Flow:
 *   1. Fetch `/api/token` (basePath-aware) to read the current access JWT
 *      from the httpOnly `__los_at` cookie. Cached in-memory until it 401s.
 *   2. Call the upstream request with `Authorization: Bearer <token>` and
 *      the `X-LogisticOS-Client: web` CSRF header.
 *   3. On 401, POST `/api/auth/refresh` to rotate the cookies, then retry.
 *   4. If refresh fails, redirect the tab to `/login?error=expired` — the
 *      landing app's login page knows how to handle that. Not when the
 *      renewal only could not be answered (5xx): the session is kept.
 *   5. On a 403 saying the company is under review, refresh once and retry;
 *      if it still says so, go to the landing app's application page.
 *
 * The token cache is a single module-level promise: every concurrent caller
 * awaits the same inflight fetch, so we never spam `/api/token` or kick off
 * parallel refreshes.
 */

const CLIENT_HEADER_NAME  = "X-LogisticOS-Client";
const CLIENT_HEADER_VALUE = "web";

let cachedTokenPromise: Promise<string | null> | null = null;
let refreshInFlight: Promise<string | null> | null = null;
let refreshAbort: AbortController | null = null;
let refreshStopped = false;
let refreshUnavailable = false;
const restrictedListeners = new Set<() => void>();

/**
 * Returns the Next.js basePath prefix for the current portal
 * (e.g. "/admin", "/merchant", "/customer", "/partner").
 *
 * Exported so component code can prefix internal Next.js API route
 * paths (e.g. `${basePathPrefix()}/api/pops?...`) — required because
 * bare relative paths like `/api/pops` resolve to the document root,
 * bypassing the basePath mount point and returning 404.
 * Only meaningful on the client; returns "" during SSR.
 */
export function basePathPrefix(): string {
  // basePath is set in next.config — prefer the runtime-exposed value so
  // helpers work across all four portals without per-app edits.
  if (typeof window === "undefined") return "";
  // Next exposes basePath on the `__NEXT_DATA__` global in SSR'd pages, but
  // for client-side routing the simplest source of truth is the path prefix
  // we're currently living under.
  const { pathname } = window.location;
  const match = pathname.match(/^\/(merchant|admin|customer|partner)(?=\/|$)/);
  return match ? match[0] : "";
}

async function fetchTokenFromCookie(): Promise<string | null> {
  const res = await fetch(`${basePathPrefix()}/api/token`, {
    method:      "GET",
    credentials: "same-origin",
    cache:       "no-store",
  });
  if (!res.ok) return null;
  const body = (await res.json()) as { access_token?: string };
  return body.access_token ?? null;
}

async function runRefresh(): Promise<string | null> {
  if (refreshStopped) return null;
  if (!refreshInFlight) {
    refreshAbort = new AbortController();
    refreshInFlight = fetch(`${basePathPrefix()}/api/auth/refresh`, {
      method:      "POST",
      credentials: "same-origin",
      cache:       "no-store",
      signal:      refreshAbort.signal,
    })
      .then(async (res) => {
        refreshUnavailable = res.status >= 500;
        if (!res.ok) return null;
        const body = (await res.json()) as { access_token?: string };
        return body.access_token ?? null;
      })
      .catch(() => {
        refreshUnavailable = true;
        return null;
      })
      .finally(() => {
        refreshInFlight = null;
      });
  }
  return refreshInFlight;
}

/**
 * Return the current LogisticOS access JWT, refreshing from the cookie jar
 * via `/api/token` (or `/api/auth/refresh` if expired) as needed. Exposed for
 * axios clients and other non-`fetch` transports that still need to stamp
 * an `Authorization` header themselves.
 */
export async function getAccessToken(forceRefresh = false): Promise<string | null> {
  if (refreshStopped) return null;
  if (!forceRefresh && cachedTokenPromise) {
    const t = await cachedTokenPromise;
    if (t) return t;
  }
  if (forceRefresh) {
    cachedTokenPromise = runRefresh();
  } else {
    cachedTokenPromise = fetchTokenFromCookie();
  }
  return cachedTokenPromise;
}

export const inPlatformArea = (pathname: string): boolean => /^(\/admin)?\/platform(\/|$)/.test(pathname);

function redirectToLogin(): void {
  if (typeof window === "undefined") return;
  const { pathname, search } = window.location;
  // From the platform area no portal is preset and no page kept: signing in again may choose the company.
  window.location.href = inPlatformArea(pathname)
    ? "/login?error=expired"
    : `/login?error=expired&returnTo=${encodeURIComponent(pathname + search)}`;
}

export interface AuthFetchOptions extends RequestInit {
  /** Skip the 401 → refresh retry dance. Used internally to avoid loops. */
  _noRetry?: boolean;
}

/** The last renewal failed for a reason that may pass. */
export const renewalUnavailable = (): boolean => refreshUnavailable;

/**
 * The token to retry with after a refusal of `sent`: a newer one if another
 * request already renewed it, otherwise a renewed one.
 */
export async function tokenAfter(sent: string | null): Promise<string | null> {
  const current = await getAccessToken();
  return current && current !== sent ? current : getAccessToken(true);
}

/** The code of a gateway refusal, such as `COMPANY_RESTRICTED`. */
export const refusalCode = (status: number | undefined, body: unknown): string | undefined =>
  status === 403 ? (body as { error?: { code?: string } } | null)?.error?.code : undefined;

export const isUnderReview = (status: number | undefined, body: unknown): boolean =>
  refusalCode(status, body) === "COMPANY_UNDER_REVIEW";

/** Tells the restricted notice that a request was refused for it. */
export function noteRestriction(status: number | undefined, body: unknown): void {
  if (refusalCode(status, body) === "COMPANY_RESTRICTED") restrictedListeners.forEach((heard) => heard());
}

export function onRestricted(heard: () => void): () => void {
  restrictedListeners.add(heard);
  return () => { restrictedListeners.delete(heard); };
}

/** The application page belongs to the landing app, so no basePath: a full load. */
export function goToApplication(): void {
  if (typeof window !== "undefined" && !refreshStopped) window.location.assign("/setup?role=admin");
}

const bodyOf = async (res: Response): Promise<unknown> =>
  res.status === 403 ? res.clone().json().catch(() => null) : null;

/**
 * Drop-in replacement for `fetch` that stamps the LogisticOS access JWT and
 * CSRF header, refreshing once on 401. Call this for every API request
 * against LogisticOS services.
 */
export async function authFetch(input: RequestInfo | URL, init: AuthFetchOptions = {}): Promise<Response> {
  const sent = await getAccessToken();
  const res = await fetchWithSession(input, init);
  const body = await bodyOf(res);
  noteRestriction(res.status, body);
  if (!isUnderReview(res.status, body)) return res;

  // The company may have been approved since this token was issued.
  const fresh = await tokenAfter(sent);
  const again = fresh ? await fetchWithSession(input, init) : res;
  if (isUnderReview(again.status, await bodyOf(again))) goToApplication();
  return again;
}

async function fetchWithSession(input: RequestInfo | URL, init: AuthFetchOptions): Promise<Response> {
  const token = await getAccessToken();

  const headers = new Headers(init.headers);
  if (token) headers.set("Authorization", `Bearer ${token}`);
  headers.set(CLIENT_HEADER_NAME, CLIENT_HEADER_VALUE);
  if (!headers.has("Content-Type") && init.body && !(init.body instanceof FormData)) {
    headers.set("Content-Type", "application/json");
  }

  const res = await fetch(input, { ...init, headers, credentials: "same-origin" });

  if (res.status !== 401 || init._noRetry) return res;

  // Token expired mid-flight — refresh once and retry.
  const refreshed = await getAccessToken(true);
  if (!refreshed) {
    // While signing out there is no token on purpose: the session has not expired.
    if (!refreshStopped && !refreshUnavailable) redirectToLogin();
    return res;
  }

  const retryHeaders = new Headers(init.headers);
  retryHeaders.set("Authorization", `Bearer ${refreshed}`);
  retryHeaders.set(CLIENT_HEADER_NAME, CLIENT_HEADER_VALUE);
  if (!retryHeaders.has("Content-Type") && init.body && !(init.body instanceof FormData)) {
    retryHeaders.set("Content-Type", "application/json");
  }
  return fetch(input, { ...init, headers: retryHeaders, credentials: "same-origin", _noRetry: true } as AuthFetchOptions);
}

/**
 * Call before sign-out. A refresh answered after the cookies are cleared would
 * set them again, so none may start from here on, and one already under way is
 * waited for (and aborted after 10 s, so it cannot hold sign-out up).
 */
export async function stopRefreshes(): Promise<void> {
  refreshStopped = true;
  const giveUp = setTimeout(() => refreshAbort?.abort(), 10_000);
  await refreshInFlight;
  clearTimeout(giveUp);
}

/** Call when sign-out failed: the session is still live. */
export function allowRefreshes(): void {
  refreshStopped = false;
}

/** Clear the in-memory token cache. Call after signout. */
export function clearAuthCache(): void {
  cachedTokenPromise = null;
  refreshInFlight    = null;
  refreshUnavailable = false;
}
