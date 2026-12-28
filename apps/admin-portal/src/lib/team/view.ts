/** Words, links and list states for the team and vendor invitations. */

/** The roles a person can be invited to from the Team tab. */
export const STAFF_ROLES = ["tenant_admin", "dispatcher", "finance", "readonly", "hub_scanner"] as const;

const ROLES: Record<string, { label: string; description: string }> = {
  tenant_admin: { label: "Admin", description: "Everything in this company" },
  admin: { label: "Admin", description: "Everything in this company" },
  dispatcher: { label: "Dispatcher", description: "Orders, drivers and routes" },
  finance: { label: "Finance", description: "Money and reports" },
  readonly: { label: "Read only", description: "Looks, changes nothing" },
  hub_scanner: { label: "Hub staff", description: "Parcels at the hub" },
  vendor: { label: "Vendor", description: "Runs one store" },
};

export function roleLabel(role: string): string {
  return ROLES[role]?.label ?? role.replace(/_/g, " ").replace(/^\w/, (c) => c.toUpperCase());
}

export function roleDescription(role: string): string {
  return ROLES[role]?.description ?? "";
}

export function joinLink(origin: string, token: string): string {
  return `${origin}/join?token=${encodeURIComponent(token)}`;
}

export function sellLink(origin: string, slug: string): string {
  return `${origin}/sell/${encodeURIComponent(slug)}`;
}

export interface MessageInput {
  firstName: string;
  company: string;
  role: string;
  email: string;
  link: string;
}

/** The text to paste into WhatsApp. */
export function inviteMessage({ firstName, company, role, email, link }: MessageInput): string {
  const hello = firstName.trim() ? `Hi ${firstName.trim()},` : "Hi,";
  const as = role === "vendor" ? "to sell with us" : `to join as ${roleLabel(role)}`;
  return `${hello} ${company || "our company"} invited you ${as}. Open this link and sign in with ${email}: ${link} The link works for 7 days.`;
}

export type PersonState = "Invited" | "Invitation expired" | "Active" | "Off";

export function memberState(member: { active: boolean }): PersonState {
  return member.active ? "Active" : "Off";
}

export function inviteState(invite: { state?: string; expires_at?: string }, now = new Date()): PersonState {
  const expired = invite.state?.toLowerCase() === "expired"
    || (!!invite.expires_at && new Date(invite.expires_at).getTime() <= now.getTime());
  return expired ? "Invitation expired" : "Invited";
}

export type ListState = "loading" | "unavailable" | "failed" | "empty" | "ready";

/** What a list shows. A 404 means the server does not have this yet. */
export function listState(input: { loading: boolean; status?: number | null; count: number }): ListState {
  if (input.status === 404) return "unavailable";
  if (input.status !== undefined && input.status !== null) return input.count ? "ready" : "failed";
  if (input.count) return "ready";
  return input.loading ? "loading" : "empty";
}

const GENERAL = "Something went wrong. Try again.";

function sentence(text: string): string {
  const s = text.charAt(0).toUpperCase() + text.slice(1);
  return /[.!?]$/.test(s) ? s : `${s}.`;
}

/** The gateway's own sentence for a company that cannot take new orders. */
function restrictedSentence(body: string): string | null {
  try {
    const error = JSON.parse(body)?.error;
    return error?.code === "COMPANY_RESTRICTED" ? error.message ?? null : null;
  } catch {
    return null;
  }
}

/** A refused request in plain words. The server answers JSON or plain text. */
export function refusalText(status: number, body: string): string {
  if (status === 403) return restrictedSentence(body) ?? "You don't have permission to do this.";
  if (status === 404) return "That is no longer there. Refresh and try again.";
  if (status === 422) return "Check what you typed and try again.";
  if (status === 429) return "Too many tries. Wait a while, then try again.";
  if (status === 0 || status >= 500) return GENERAL;
  let said = body;
  try {
    const json = JSON.parse(body);
    const found = json?.error?.message ?? json?.message ?? json?.error;
    said = typeof found === "string" ? found : "";
  } catch {
    // Plain words already.
  }
  said = said.replace(/^(Conflict|Business rule violation|Validation failed|Unauthorized):\s*/i, "").trim();
  if (/already invited/i.test(said)) return "This person is already invited.";
  return said && !said.startsWith("<") ? sentence(said) : GENERAL;
}
