import { NextRequest, NextResponse } from "next/server";
import { COOKIE_LOS_REFRESH, clearAllAuthCookies } from "@/lib/auth/los-cookies";

const IDENTITY_URL =
  process.env.IDENTITY_SERVICE_URL ??
  process.env.IDENTITY_URL ??
  "http://localhost:8001";

/**
 * Ends the sign-in on the server too, so the refresh token stops renewing.
 * Best effort: the cookies are cleared whatever happens here.
 */
async function endServerSession(req: NextRequest): Promise<void> {
  const refreshToken = req.cookies.get(COOKIE_LOS_REFRESH)?.value;
  if (!refreshToken) return;

  try {
    const res = await fetch(`${IDENTITY_URL}/v1/auth/logout`, {
      method:  "POST",
      headers: { "Content-Type": "application/json" },
      body:    JSON.stringify({ refresh_token: refreshToken }),
      cache:   "no-store",
      signal:  AbortSignal.timeout(2000),
    });
    if (!res.ok) console.warn("[signout] identity logout failed", res.status);
  } catch (err) {
    console.warn("[signout] identity logout failed", (err as Error).name);
  }
}

/**
 * Portal-side signout. Ends the sign-in on the server and clears the three auth
 * cookies (`__session`, `__los_at`, `__los_rt`) on the shared domain so the
 * next page load lands on the landing app's login.
 * Mirrors `apps/landing/src/app/api/auth/signout` but runs on the portal
 * subtree — Next rewrites don't forward `/api/*` into the landing origin, so
 * each portal owns its own copy.
 */
export async function POST(req: NextRequest) {
  await endServerSession(req);

  const res = NextResponse.json({ ok: true });
  clearAllAuthCookies(res);
  return res;
}
