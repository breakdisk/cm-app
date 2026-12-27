/** Words and answers for joining a company, used by the pages and the session route. */

const ROLE_LABELS: Record<string, string> = {
  tenant_admin: "Admin",
  admin:        "Admin",
  dispatcher:   "Dispatcher",
  finance:      "Finance",
  readonly:     "Read only",
  hub_scanner:  "Hub staff",
  vendor:       "Vendor",
};

export const roleLabel = (role: string) => ROLE_LABELS[role] ?? "Team member";

export const portalForRole = (role: string): "merchant" | "admin" => (role === "vendor" ? "merchant" : "admin");

/** Where someone goes right after joining or applying. */
export function joinedPath(roles: string[], storeName?: string | null): string {
  if (!roles.includes("vendor")) return "/admin";
  return storeName ? `/merchant/storefront?${new URLSearchParams({ name: storeName })}` : "/merchant/storefront";
}

export interface InvitationView {
  company: string;
  role: string;
  email_hint: string;
  store_name: string | null;
  state: string;
}

export type InvitationPage =
  | { kind: "open"; title: string; hint: string }
  | { kind: "gone"; sentence: string };

const ASK = "Ask the person who invited you to send a new link.";

const GONE: Record<string, string> = {
  expired:   `This invitation has expired. ${ASK}`,
  accepted:  `This invitation has already been used. ${ASK}`,
  cancelled: `This invitation was cancelled. ${ASK}`,
  unknown:   `We do not recognise this invitation link. ${ASK}`,
};

export const goneSentence = (state: string) => GONE[state.toLowerCase()] ?? GONE.unknown;

export function invitationPage(view: InvitationView | null): InvitationPage {
  if (!view) return { kind: "gone", sentence: GONE.unknown };
  if (view.state.toLowerCase() !== "open") return { kind: "gone", sentence: goneSentence(view.state) };
  return {
    kind:  "open",
    title: `${view.company} invited you as ${roleLabel(view.role)}`,
    hint:  `This invitation was sent to ${view.email_hint}. Sign in with that address.`,
  };
}

export const SELL_CLOSED = "This company is not taking new sellers here.";

const SENTENCES: Record<string, string> = {
  WRONG_ADDRESS:      "Sign in with the address the invitation was sent to.",
  NOT_JOINED:         "This sign-in already has an account, so you have not joined. Sign in with the address the invitation was sent to.",
  EMAIL_IN_USE:       "This email address is already in use. Use a different one.",
  EMAIL_NOT_VERIFIED: "We could not confirm this email address. Sign in with Google or an email link.",
  INVITATION_GONE:    `This invitation can no longer be used. ${ASK}`,
  SIGNUP_CLOSED:      SELL_CLOSED,
  SIGNUP_BUSY:        "Many people are applying right now. Please try again in an hour.",
  COMPANY_CLOSED:     "This company's account is closed. Contact CargoMarket.",
  PLATFORM_REFUSED:   "This account cannot open the platform. Choose My company, or use a different account.",
};

export function signInSentence(status: number, code?: string): string {
  if (code && SENTENCES[code]) return SENTENCES[code];
  if (status === 403) return "This account cannot be used here. Sign in with a different address.";
  if (status >= 500) return "The service is not available right now. Please try again in a moment.";
  return "Sign-in did not work. Please try again.";
}

export interface PendingInvitation {
  id: string;
  company: string;
  role: string;
}

export interface Pending {
  idToken: string;
  invitations: PendingInvitation[];
}

export type SessionOutcome =
  | { kind: "in"; next: string }
  | { kind: "pending"; pending: Pending }
  | { kind: "refused"; sentence: string; state?: string };

/** Send a sign-in that joins or applies, and say what the page should do next. */
export async function postSession(body: { idToken: string } & Record<string, string>): Promise<SessionOutcome> {
  try {
    const res = await fetch("/api/auth/session", {
      method:  "POST",
      headers: { "Content-Type": "application/json" },
      body:    JSON.stringify(body),
    });
    const answer = (await res.json().catch(() => ({}))) as {
      next?: string; code?: string; state?: string; invitations?: PendingInvitation[];
    };
    if (res.ok) return { kind: "in", next: answer.next ?? "/" };
    if (answer.code === "INVITATION_PENDING") {
      return { kind: "pending", pending: { idToken: body.idToken, invitations: answer.invitations ?? [] } };
    }
    return { kind: "refused", sentence: signInSentence(res.status, answer.code), state: answer.state };
  } catch {
    return { kind: "refused", sentence: signInSentence(503) };
  }
}
