/** Server only: calls identity with the company session cookies. */
import type { NextRequest } from "next/server";
import { IdentityError, refreshLosToken, type RefreshResult } from "@/lib/identity-client";
import { COOKIE_LOS_ACCESS, COOKIE_LOS_REFRESH } from "@/lib/los-cookies";

/** A 401 that means: sign in again. */
const signedOut = (code = "SESSION_ENDED") => new IdentityError(401, code, "Sign in again");

export async function renewSession(req: NextRequest): Promise<RefreshResult> {
  const refresh = req.cookies.get(COOKIE_LOS_REFRESH)?.value;
  // Without either cookie there never was a session to end.
  if (!refresh) throw signedOut(req.cookies.get(COOKIE_LOS_ACCESS) ? "SESSION_ENDED" : "NO_SESSION");
  try {
    return await refreshLosToken(refresh);
  } catch (err) {
    if (err instanceof IdentityError && (err.status === 401 || err.status === 403)) throw signedOut();
    throw err;
  }
}

/**
 * Runs `call` with the access token, renewing once if it is missing or refused.
 * `tokens` is set when it was renewed: the caller must write the cookies.
 */
export async function withSession<T>(
  req: NextRequest,
  call: (accessToken: string) => Promise<T>,
  renew = false,
): Promise<{ value: T; tokens?: RefreshResult }> {
  const access = req.cookies.get(COOKIE_LOS_ACCESS)?.value;
  if (access && !renew) {
    try {
      return { value: await call(access) };
    } catch (err) {
      if (!(err instanceof IdentityError && err.status === 401)) throw err;
    }
  }
  const tokens = await renewSession(req);
  return { value: await call(tokens.access_token), tokens };
}

/** True for the limited token of a company that was not yet approved when it was issued. */
export function isApplicantToken(token: string): boolean {
  try {
    return JSON.parse(Buffer.from(token.split(".")[1], "base64url").toString("utf8")).onboarding === true;
  } catch {
    return false;
  }
}
