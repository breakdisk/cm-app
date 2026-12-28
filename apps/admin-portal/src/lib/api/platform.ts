/** The identity service's platform routes, for CargoMarket's own staff. */
import { authFetch, renewalUnavailable } from "@/lib/auth/auth-fetch";
import { signOut } from "@/lib/auth/sign-out";
import { refusalKind, type CompanyState, type Level, type Plan, type RefusalKind } from "@/lib/platform/view";

const BASE = `${process.env.NEXT_PUBLIC_API_URL ?? "http://localhost:8000"}/v1/platform`;

export interface Me { id: string; email: string; level: Level }

export interface CompanyRow {
  id: string;
  name: string;
  slug: string;
  region: string | null;
  state: CompanyState;
  plan: Plan;
  trial_ends_at: string | null;
  trial_ended: boolean;
  created_at: string;
  submitted_at: string | null;
  staff_count: number;
  /** Absent from an identity service that does not count them yet. */
  admin_count?: number;
}

export interface AdminInvitation {
  id: string;
  email: string;
  first_name: string;
  last_name: string;
  expires_at: string;
  /** `cancelled`: the address has become platform staff. */
  state: "open" | "expired" | "accepted" | "cancelled";
}

export interface InviteAdmin { email: string; first_name: string; last_name: string; reason: string }
/** The token is answered once, for the link. */
export interface IssuedAdminInvitation { invitation: AdminInvitation; token: string }

export interface Company extends CompanyRow {
  owner_email: string;
  currency: string | null;
  review_note: string | null;
  restriction_note: string | null;
}

export interface HistoryEntry {
  id: string;
  action: string;
  actor_email: string;
  old_value: Record<string, unknown> | null;
  new_value: Record<string, unknown> | null;
  reason: string | null;
  created_at: string;
}

export type CompanyDetail = Company & { admin_invitation?: AdminInvitation | null; history: HistoryEntry[] };
/** `in_effect: false` is saved, and applies within about a minute. */
export type Changed = Company & { in_effect: boolean };

export interface Person {
  id: string;
  email: string;
  level: Level;
  active: boolean;
  last_login_at: string | null;
  created_at: string;
}

export interface ApproveChoices { plan?: Plan; trial_ends_on?: string; currency?: string }
export interface Settings { review_new_companies: boolean }

export class PlatformRefusal extends Error {
  constructor(public status: number, public kind: RefusalKind, public code = "") {
    super(kind);
  }
}

function bodyCode(body: string): string {
  try {
    const code = JSON.parse(body)?.error?.code;
    return typeof code === "string" ? code : "";
  } catch {
    return "";
  }
}

let leaving = false;

/** The sign-in cookies are cleared first, so the sign-in page cannot send the person back here. */
function leave(): void {
  if (leaving) return;
  leaving = true;
  void signOut().then((ok) => { if (!ok) leaving = false; });
}

async function call<T>(path: string, method = "GET", body?: unknown): Promise<T> {
  let res: Response;
  try {
    res = await authFetch(`${BASE}${path}`, { method, body: body === undefined ? undefined : JSON.stringify(body) });
  } catch {
    throw new PlatformRefusal(0, "general");
  }
  const text = await res.text().catch(() => "");
  if (!res.ok) {
    let kind = refusalKind(res.status, text);
    if (res.status === 401 && renewalUnavailable()) kind = "general";
    if (kind === "ended") leave();
    throw new PlatformRefusal(res.status, kind, bodyCode(text));
  }
  return JSON.parse(text).data as T;
}

const company = (id: string) => `/companies/${encodeURIComponent(id)}`;

export const platformApi = {
  me: () => call<Me>("/me"),

  companies: ({ state, q }: { state?: CompanyState; q?: string } = {}) => {
    const query = new URLSearchParams({ limit: "100" });
    if (state) query.set("state", state);
    if (q) query.set("q", q);
    return call<CompanyRow[]>(`/companies?${query}`);
  },
  company: (id: string) => call<CompanyDetail>(company(id)),

  approve: (id: string, choices: ApproveChoices) => call<Changed>(`${company(id)}/approve`, "POST", choices),
  reject: (id: string, reason: string) => call<Changed>(`${company(id)}/reject`, "POST", { reason }),
  restrict: (id: string, reason: string) => call<Changed>(`${company(id)}/restrict`, "POST", { reason }),
  close: (id: string, reason: string, confirm_name: string) =>
    call<Changed>(`${company(id)}/close`, "POST", { reason, confirm_name }),
  reopen: (id: string, reason: string) => call<Changed>(`${company(id)}/reopen`, "POST", { reason }),
  setPlan: (id: string, body: { plan: Plan; trial_ends_on: string | null; reason: string }) =>
    call<Changed>(`${company(id)}/plan`, "PUT", body),

  inviteAdmin: (id: string, body: InviteAdmin) =>
    call<IssuedAdminInvitation>(`${company(id)}/admin-invitation`, "POST", body),
  renewAdminInvitation: (id: string) =>
    call<IssuedAdminInvitation>(`${company(id)}/admin-invitation/renew`, "POST"),
  cancelAdminInvitation: (id: string) => call<null>(`${company(id)}/admin-invitation`, "DELETE"),

  staff: () => call<Person[]>("/staff"),
  addStaff: (email: string, level: Level) => call<Person>("/staff", "POST", { email, level }),
  changeStaff: (id: string, level: Level, active: boolean) =>
    call<Person>(`/staff/${encodeURIComponent(id)}`, "PUT", { level, active }),

  settings: () => call<Settings>("/settings"),
  setSettings: (review_new_companies: boolean) => call<Settings>("/settings", "PUT", { review_new_companies }),
};
