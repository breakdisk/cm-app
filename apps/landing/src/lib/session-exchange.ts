/** Server only: turns a verified Firebase sign-in into the session route's answer. */
import {
  exchangeFirebaseToken,
  exchangePlatformToken,
  IdentityError,
  invitationsForEmail,
  isPlatformStaff,
  previewInvitation,
  type InvitationPreview,
  type RefreshResult,
} from "@/lib/identity-client";
import { joinedPath, portalForRole, signInSentence } from "@/lib/invitations";

export interface VerifiedUser {
  uid: string;
  email: string;
  emailVerified: boolean;
  claimRole?: string;
  provider?: string;
}

export interface SignInRequest {
  role: string;
  partnerSlug?: string;
  partnerSig?: string;
  invitationToken?: string;
  acceptInvitationId?: string;
  vendorCompany?: string;
  /** The answer of someone who was asked. Absent until then. */
  area?: "company" | "platform";
}

export interface SignInAnswer {
  status: number;
  body: Record<string, unknown>;
  /** Present only when the person is signed in. */
  tokens?: RefreshResult;
}

const refuse = (status: number, code: string, extra: Record<string, unknown> = {}): SignInAnswer => ({
  status,
  body: { error: code, code, ...extra },
});

const refusePlainly = (code: string): SignInAnswer => ({
  status: 403,
  body: { error: signInSentence(403, code), code },
});

const UNAVAILABLE = "Service temporarily unavailable. Please try again.";

const isOpen = (p: InvitationPreview | null) => p?.state.toLowerCase() === "open";

const REASONS = [
  "user_not_invited",
  "role_mismatch",
  "store_not_linked",
  "invitation_gone",
  "email_in_use",
  "signup_closed",
  "signup_busy",
  "company_closed",
];

export async function signIn(user: VerifiedUser, request: SignInRequest): Promise<SignInAnswer> {
  const { invitationToken, acceptInvitationId, vendorCompany } = request;
  const joining = Boolean(invitationToken || acceptInvitationId || vendorCompany);
  // Joining gives a new person a place in a company, so the address must be proven.
  if (joining && !user.emailVerified) return refuse(403, "EMAIL_NOT_VERIFIED");

  // Settled before the company exchange, which may create a company for the address.
  if (!joining) {
    const byGoogle = user.provider === "google.com" && user.emailVerified;
    if (request.area === "platform") return byGoogle ? enterPlatform(user) : refusePlainly("PLATFORM_REFUSED");
    if (!request.area && byGoogle && (await mayEnterPlatform(user.email))) return refuse(409, "CHOOSE_AREA");
  }

  try {
    let invitation: InvitationPreview | null = null;
    let role = vendorCompany ? "merchant" : request.role;
    if (invitationToken) {
      invitation = await previewInvitation(invitationToken);
      if (!invitation) return refuse(403, "INVITATION_GONE", { state: "unknown" });
      role = portalForRole(invitation.role);
    }

    // Enforce role claim matches requested portal (only if claim is already set)
    if (user.claimRole && user.claimRole !== role) {
      return { status: 403, body: { error: "Unauthorized role", code: "ROLE_MISMATCH" } };
    }

    const exchange = await exchangeFirebaseToken({
      firebase_uid:         user.uid,
      email:                user.email,
      email_verified:       user.emailVerified, // identity asks for it on a first sign-in
      role,
      partner_slug:         request.partnerSlug,
      partner_sig:          request.partnerSig,
      accept_invitation_id: invitation?.id ?? acceptInvitationId,
      vendor_company:       invitationToken || acceptInvitationId ? undefined : vendorCompany,
    });

    // Identity ignores the invitation for a sign-in that already has an account.
    if (invitationToken && isOpen(await previewInvitation(invitationToken).catch(() => null))) {
      return refuse(409, "NOT_JOINED");
    }

    return {
      status: 200,
      body: {
        ok: true,
        store_user:          exchange.user.roles.some((r) => r.startsWith("store_")),
        onboarding_required: exchange.user.onboarding_required,
        tenant_slug:         exchange.user.tenant_slug,
        ...(joining && { next: joinedPath(exchange.user.roles, invitation?.store_name) }),
      },
      tokens: exchange,
    };
  } catch (err) {
    return failure(err, user, invitationToken);
  }
}

/** A lookup that fails must not stop anyone signing in to their company. */
async function mayEnterPlatform(email: string): Promise<boolean> {
  try {
    return await isPlatformStaff(email);
  } catch (err) {
    console.error("[session] platform lookup failed", err);
    return false;
  }
}

async function enterPlatform(user: VerifiedUser): Promise<SignInAnswer> {
  try {
    const tokens = await exchangePlatformToken({
      firebase_uid:   user.uid,
      email:          user.email,
      email_verified: user.emailVerified,
      provider:       user.provider!,
    });
    return { status: 200, body: { ok: true, next: "/admin/platform" }, tokens };
  } catch (err) {
    console.error("[session] platform sign-in failed", err);
    if (err instanceof IdentityError && err.status === 403) return refusePlainly("PLATFORM_REFUSED");
    return { status: 502, body: { error: UNAVAILABLE } };
  }
}

async function failure(err: unknown, user: VerifiedUser, invitationToken?: string): Promise<SignInAnswer> {
  const unavailable = { status: 502, body: { error: UNAVAILABLE } };
  if (!(err instanceof IdentityError)) {
    console.error("[session] identity exchange threw", err);
    return unavailable;
  }
  console.error("[session] identity exchange failed", err.status, err.code, err.message);

  if (err.message.includes("email not verified")) {
    return { status: 401, body: { error: signInSentence(401, "EMAIL_NOT_VERIFIED"), code: "EMAIL_NOT_VERIFIED" } };
  }

  let code = err.code;
  if (err.status === 403) {
    if (err.message.includes("invitation_pending")) {
      if (!user.emailVerified) return refuse(403, "EMAIL_NOT_VERIFIED");
      try {
        const open = await invitationsForEmail(user.email);
        return refuse(409, "INVITATION_PENDING", {
          invitations: open.map(({ id, company, role }) => ({ id, company, role })),
        });
      } catch (listError) {
        console.error("[session] could not list invitations", listError);
        return unavailable;
      }
    }
    const reason = REASONS.find((r) => err.message.includes(r));
    if (reason) code = reason.toUpperCase();
    if (reason === "company_closed") return refusePlainly(code);

    // Identity says "gone" for another address too. Still open means it was the address.
    if (reason === "invitation_gone" && invitationToken) {
      const now = await previewInvitation(invitationToken).catch(() => null);
      if (isOpen(now)) return refuse(403, "WRONG_ADDRESS");
      return refuse(403, code, { state: now?.state.toLowerCase() });
    }
  }

  // Never forward raw internal errors (e.g., missing env vars) to the browser.
  const message = err.status >= 500 ? unavailable.body.error : err.message;
  return { status: err.status === 500 ? 502 : err.status, body: { error: message, code } };
}
