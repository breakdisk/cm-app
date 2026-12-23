import { NextRequest, NextResponse } from "next/server";
import { COOKIE_LOS_REFRESH, clearAllAuthCookies } from "@/lib/los-cookies";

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

export async function POST(req: NextRequest) {
  await endServerSession(req);

  const baseUrl =
    process.env.NODE_ENV === "production"
      ? "https://os.cargomarket.net"
      : "http://localhost:3004";

  // 303 so the browser follows a form POST with a GET; the default 307 would POST again.
  const res = NextResponse.redirect(new URL("/", baseUrl), 303);
  clearAllAuthCookies(res);
  return res;
}
