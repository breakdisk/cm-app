import type { NextResponse } from "next/server";

/**
 * Mirror of landing's cookie names — portals read & rewrite the same three
 * cookies via their own `/api/token` and `/api/auth/refresh` routes.
 */
export const COOKIE_SESSION     = "__session";
export const COOKIE_LOS_ACCESS  = "__los_at";
export const COOKIE_LOS_REFRESH = "__los_rt";

const THIRTY_DAYS = 60 * 60 * 24 * 30;

export interface LosTokenPair {
  access_token: string;
  refresh_token: string;
  expires_in: number;
}

/** A platform sign-in ends within hours, so its cookie ends with it. */
function refreshMaxAge(token: string): number {
  try {
    const claims = JSON.parse(Buffer.from(token.split(".")[1], "base64url").toString("utf8"));
    if (claims.platform === true && typeof claims.exp === "number") {
      return Math.max(0, claims.exp - Math.floor(Date.now() / 1000));
    }
  } catch {
    // Not a token we can read: keep it as usual. Identity decides whether it still works.
  }
  return THIRTY_DAYS;
}

export function setLosCookies(res: NextResponse, tokens: LosTokenPair): void {
  const secure = process.env.NODE_ENV === "production";
  res.cookies.set(COOKIE_LOS_ACCESS, tokens.access_token, {
    httpOnly: true,
    secure,
    sameSite: "lax",
    maxAge:   tokens.expires_in,
    path:     "/",
  });
  res.cookies.set(COOKIE_LOS_REFRESH, tokens.refresh_token, {
    httpOnly: true,
    secure,
    sameSite: "lax",
    maxAge:   refreshMaxAge(tokens.refresh_token),
    path:     "/",
  });
}

export function clearAllAuthCookies(res: NextResponse): void {
  for (const name of [COOKIE_SESSION, COOKIE_LOS_ACCESS, COOKIE_LOS_REFRESH]) {
    res.cookies.set(name, "", { maxAge: 0, path: "/" });
  }
}
