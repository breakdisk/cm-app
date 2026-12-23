import { clearAuthCache } from "@/lib/auth/auth-fetch";
import { clearPermissionsCache } from "@/hooks/usePermissions";

/**
 * Ends the session. The sign-in cookies are httpOnly, so only the server can
 * clear them; going to the login page alone leaves the next person signed in.
 */
export async function signOut(): Promise<void> {
  // Base-path aware: this portal is served under `/admin` in prod.
  const match = window.location.pathname.match(/^\/(merchant|admin|customer|partner)(?=\/|$)/);
  const url = `${match ? match[0] : ""}/api/auth/signout`;
  const clearCookies = () =>
    fetch(url, { method: "POST", credentials: "same-origin", cache: "no-store" });

  try {
    if (!(await clearCookies()).ok) await clearCookies();
  } catch {
    // Still leave: staying on the dashboard helps nobody.
  }

  clearPermissionsCache();
  clearAuthCache();
  // Full navigation to the landing login, so no client state survives.
  window.location.href = "/login?role=admin";
}
