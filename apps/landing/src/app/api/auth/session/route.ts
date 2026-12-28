import { NextRequest, NextResponse } from "next/server";
import { verifySession } from "@/lib/firebase/admin";
import { setLosCookies, setSessionCookie } from "@/lib/los-cookies";
import { asPortal } from "@/lib/return-path";
import { signIn, type SignInRequest } from "@/lib/session-exchange";

/**
 * Server-side sign-in handoff.
 *
 * Flow:
 *   1. Client (login page) finishes Firebase sign-in, gets an `idToken`.
 *   2. Client POSTs {idToken, role, partnerSlug?, partnerSig?} here, plus
 *      {invitationToken | acceptInvitationId} to join or {vendorCompany} to apply.
 *      Platform staff are answered CHOOSE_AREA and send it again with {area}.
 *   3. We verify the idToken against Firebase Admin.
 *   4. We hit identity `/v1/internal/auth/exchange-firebase` with the verified
 *      user context to mint a LogisticOS JWT pair. Identity handles lazy
 *      draft-tenant provisioning for first-time merchants.
 *   5. We set three cookies on the landing domain: `__session` (Firebase),
 *      `__los_at` (LogisticOS access), `__los_rt` (LogisticOS refresh).
 *   6. We return `{ ok, onboarding_required, tenant_slug }` so the client can
 *      decide whether to redirect to `/setup` or the portal home.
 *
 * The LogisticOS tokens are httpOnly — portals read them via their own
 * `/api/token` route that proxies to the refresh path if expired.
 */

interface Body extends SignInRequest {
  idToken: string;
}

export async function POST(req: NextRequest) {
  const body = (await req.json()) as Body;

  // With an invitation token the portal comes from the invitation, not the request.
  if (!body.idToken || (!body.invitationToken && !asPortal(body.role))) {
    return NextResponse.json({ error: "Missing idToken or unknown role" }, { status: 400 });
  }

  const session = await verifySession(body.idToken);
  if (!session) {
    return NextResponse.json({ error: "Invalid token" }, { status: 401 });
  }
  if (session.expired) {
    return NextResponse.json({ error: "Token expired" }, { status: 401 });
  }

  if (!session.email) {
    return NextResponse.json({ error: "Firebase account missing email" }, { status: 400 });
  }

  const { idToken, ...request } = body;
  const out = await signIn(
    { uid: session.uid, email: session.email, emailVerified: session.emailVerified, claimRole: session.role, provider: session.provider },
    request,
  );
  const res = NextResponse.json(out.body, { status: out.status });
  if (out.tokens) {
    setSessionCookie(res, idToken);
    setLosCookies(res, out.tokens);
  }
  return res;
}
