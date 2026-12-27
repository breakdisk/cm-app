import { allowRefreshes, clearAuthCache, inPlatformArea, stopRefreshes } from "@/lib/auth/auth-fetch";
import { clearPermissionsCache } from "@/hooks/usePermissions";

/**
 * Ends the session. The sign-in cookies are httpOnly, so only the server can
 * clear them. Returns false, without leaving, when it could not: the person is
 * still signed in and must be told.
 */
export async function signOut(): Promise<boolean> {
  await stopRefreshes();

  // Base-path aware: this portal is served under `/admin` in prod.
  const match = window.location.pathname.match(/^\/(merchant|admin|customer|partner)(?=\/|$)/);
  const url = `${match ? match[0] : ""}/api/auth/signout`;

  if (!(await clearCookies(url)) && !(await clearCookies(url))) {
    allowRefreshes();
    return false;
  }

  clearPermissionsCache();
  clearAuthCache();
  // Full navigation to the landing login, so no client state survives.
  // Leaving the platform area, the next sign-in may be for the company: no portal preset.
  window.location.href = inPlatformArea(window.location.pathname) ? "/login" : "/login?role=admin";
  return true;
}

async function clearCookies(url: string): Promise<boolean> {
  try {
    const res = await fetch(url, {
      method:      "POST",
      credentials: "same-origin",
      cache:       "no-store",
      signal:      AbortSignal.timeout(10_000),
    });
    return res.ok;
  } catch {
    return false;
  }
}
