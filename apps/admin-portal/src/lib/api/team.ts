/** Team members and invitations, kept by the identity service. */
import { authFetch } from "@/lib/auth/auth-fetch";
import { refusalText } from "@/lib/team/view";

const BASE = process.env.NEXT_PUBLIC_API_URL ?? "http://localhost:8000";

export interface TeamMember {
  id: string;
  name: string;
  email: string;
  role: string;
  active: boolean;
  signed_in: boolean;
  last_login_at: string | null;
  is_me: boolean;
}

export interface Invitation {
  id: string;
  email: string;
  role: string;
  first_name?: string | null;
  last_name?: string | null;
  phone?: string | null;
  store_name?: string | null;
  expires_at?: string;
  state?: string;
}

export interface NewInvitation {
  email: string;
  role: string;
  first_name: string;
  last_name: string;
  phone?: string;
  store_name?: string;
}

export interface IssuedInvitation {
  invitation: Invitation;
  /** Given once, when creating or renewing. */
  token: string;
}

export class Refusal extends Error {
  constructor(public status: number, message: string) {
    super(message);
  }
}

/** Sends a request and returns the answer's `data`, or throws a Refusal in plain words. */
export async function call<T>(url: string, method = "GET", body?: unknown): Promise<T> {
  let res: Response;
  try {
    res = await authFetch(url, {
      method,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new Refusal(0, refusalText(0, ""));
  }
  const text = await res.text().catch(() => "");
  if (!res.ok) throw new Refusal(res.status, refusalText(res.status, text));
  if (!text) return undefined as T;
  const json = JSON.parse(text);
  return (json?.data ?? json) as T;
}

export const teamApi = {
  members: () => call<TeamMember[]>(`${BASE}/v1/team`),
  setRole: (id: string, role: string) => call<void>(`${BASE}/v1/team/${id}/role`, "PUT", { role }),
  setActive: (id: string, active: boolean) => call<void>(`${BASE}/v1/team/${id}/active`, "PUT", { active }),

  invitations: (kind: "staff" | "vendor") => call<Invitation[]>(`${BASE}/v1/invitations?kind=${kind}`),
  invite: (body: NewInvitation) => call<IssuedInvitation>(`${BASE}/v1/invitations`, "POST", body),
  renew: (id: string) => call<IssuedInvitation>(`${BASE}/v1/invitations/${id}/renew`, "POST"),
  cancel: (id: string) => call<void>(`${BASE}/v1/invitations/${id}`, "DELETE"),

  vendorSignup: () => call<{ enabled: boolean }>(`${BASE}/v1/tenants/me/vendor-signup`),
  setVendorSignup: (enabled: boolean) => call<unknown>(`${BASE}/v1/tenants/me/vendor-signup`, "PUT", { enabled }),
};
