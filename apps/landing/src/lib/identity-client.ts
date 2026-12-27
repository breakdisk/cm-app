/**
 * Server-only client for the LogisticOS identity service.
 *
 * Used by the landing app's auth routes to convert a Firebase-authenticated
 * caller into a LogisticOS JWT pair. The exchange endpoint lives behind the
 * identity service's `/internal` router and requires `X-Internal-Secret`;
 * `/v1/auth/refresh` is public. Neither call ever leaves the backend mesh —
 * the browser only ever sees the cookies we write in response.
 */

import type { IdentityCompany } from "@/lib/application";

const IDENTITY_URL =
  process.env.IDENTITY_SERVICE_URL ??
  process.env.IDENTITY_URL ??
  "http://localhost:8001";

interface ExchangeBody {
  firebase_uid: string;
  email: string;
  email_verified: boolean;
  role: string;
  display_name?: string;
  partner_slug?: string;
  partner_sig?: string;
  accept_invitation_id?: string;
  vendor_company?: string;
}

export interface ExchangeResult {
  access_token: string;
  refresh_token: string;
  expires_in: number;
  token_type: string;
  user: {
    id: string;
    tenant_id: string;
    tenant_slug: string;
    email: string;
    roles: string[];
    onboarding_required: boolean;
  };
}

export interface RefreshResult {
  access_token: string;
  refresh_token: string;
  expires_in: number;
  token_type: string;
}

export class IdentityError extends Error {
  constructor(public status: number, public code: string, message: string) {
    super(message);
    this.name = "IdentityError";
  }
}

export async function exchangeFirebaseToken(body: ExchangeBody): Promise<ExchangeResult> {
  const secret = process.env.LOGISTICOS_INTERNAL_SECRET;
  if (!secret) {
    throw new IdentityError(
      500,
      "INTERNAL_SECRET_MISSING",
      "LOGISTICOS_INTERNAL_SECRET is not set",
    );
  }

  const res = await fetch(`${IDENTITY_URL}/v1/internal/auth/exchange-firebase`, {
    method:  "POST",
    headers: {
      "Content-Type":     "application/json",
      "X-Internal-Secret": secret,
    },
    body: JSON.stringify(body),
    // Never let Next cache a mutation.
    cache: "no-store",
  });

  if (!res.ok) {
    const payload = await safeJson(res);
    throw new IdentityError(
      res.status,
      payload?.error?.code ?? "EXCHANGE_FAILED",
      payload?.error?.message ?? `Identity exchange returned ${res.status}`,
    );
  }

  const payload = (await res.json()) as { data: ExchangeResult } | ExchangeResult;
  // Identity wraps successful responses in { data: ... }
  return ("data" in payload ? payload.data : payload) as ExchangeResult;
}

export interface InvitationPreview {
  id: string;
  company: string;
  role: string;
  email_hint: string;
  store_name: string | null;
  state: string;
}

export async function isPlatformStaff(email: string): Promise<boolean> {
  return (await internal<{ staff: boolean }>("/platform/lookup", { email }))?.staff === true;
}

/** Tokens for platform staff: no company, and no user block in the answer. */
export async function exchangePlatformToken(body: {
  firebase_uid: string;
  email: string;
  email_verified: boolean;
  provider: string;
}): Promise<RefreshResult> {
  const tokens = await internal<RefreshResult>("/auth/exchange-platform", body);
  if (!tokens) throw new IdentityError(404, "IDENTITY_FAILED", "No platform sign-in route");
  return tokens;
}

/** Null when no invitation has this token. */
export function previewInvitation(token: string): Promise<InvitationPreview | null> {
  return internal<InvitationPreview>("/invitations/preview", { token });
}

export async function invitationsForEmail(email: string): Promise<{ id: string; company: string; role: string }[]> {
  return (await internal<{ id: string; company: string; role: string }[]>("/invitations/for-email", { email })) ?? [];
}

/** Null when the company is unknown or is not taking new vendors. */
export function vendorSignup(slug: string): Promise<{ company: string } | null> {
  return internal<{ company: string }>(`/vendor-signup/${encodeURIComponent(slug)}`);
}

/** An internal route: POST with a body, GET without. A 404 is null. */
async function internal<T>(path: string, body?: unknown): Promise<T | null> {
  const secret = process.env.LOGISTICOS_INTERNAL_SECRET;
  if (!secret) {
    throw new IdentityError(500, "INTERNAL_SECRET_MISSING", "LOGISTICOS_INTERNAL_SECRET is not set");
  }
  const res = await fetch(`${IDENTITY_URL}/v1/internal${path}`, {
    method:  body === undefined ? "GET" : "POST",
    headers: { "Content-Type": "application/json", "X-Internal-Secret": secret },
    body:    body === undefined ? undefined : JSON.stringify(body),
    cache:   "no-store",
  });
  if (res.status === 404) return null;
  if (!res.ok) {
    const payload = await safeJson(res);
    throw new IdentityError(
      res.status,
      payload?.error?.code ?? "IDENTITY_FAILED",
      payload?.error?.message ?? `Identity returned ${res.status}`,
    );
  }
  return ((await res.json()) as { data: T }).data;
}

export interface FinalizeTenantBody {
  business_name: string;
  currency: string;
  region: string;
}

export interface FinalizeTenantResult {
  tenant_id: string;
  slug: string;
  name: string;
  status: string;
}

export async function finalizeTenantSelf(
  accessToken: string,
  body: FinalizeTenantBody,
): Promise<FinalizeTenantResult> {
  const res = await fetch(`${IDENTITY_URL}/v1/tenants/me/finalize`, {
    method:  "POST",
    headers: {
      "Content-Type":        "application/json",
      "Authorization":       `Bearer ${accessToken}`,
      "X-LogisticOS-Client": "service",
    },
    body:  JSON.stringify(body),
    cache: "no-store",
  });

  if (!res.ok) {
    const payload = await safeJson(res);
    throw new IdentityError(
      res.status,
      payload?.error?.code ?? "FINALIZE_FAILED",
      payload?.error?.message ?? `Identity finalize returned ${res.status}`,
    );
  }

  return ((await res.json()) as { data: FinalizeTenantResult }).data;
}

export async function getOwnCompany(accessToken: string): Promise<IdentityCompany> {
  const res = await fetch(`${IDENTITY_URL}/v1/tenants/me`, {
    headers: { "Authorization": `Bearer ${accessToken}`, "X-LogisticOS-Client": "service" },
    cache: "no-store",
  });
  if (!res.ok) {
    const payload = await safeJson(res);
    throw new IdentityError(
      res.status,
      payload?.error?.code ?? "COMPANY_FAILED",
      payload?.error?.message ?? `Identity company returned ${res.status}`,
    );
  }
  return ((await res.json()) as { data: IdentityCompany }).data;
}

export async function refreshLosToken(refreshToken: string): Promise<RefreshResult> {
  const res = await fetch(`${IDENTITY_URL}/v1/auth/refresh`, {
    method:  "POST",
    headers: { "Content-Type": "application/json" },
    body:    JSON.stringify({ refresh_token: refreshToken }),
    cache:   "no-store",
  });

  if (!res.ok) {
    const payload = await safeJson(res);
    throw new IdentityError(
      res.status,
      payload?.error?.code ?? "REFRESH_FAILED",
      payload?.error?.message ?? `Identity refresh returned ${res.status}`,
    );
  }

  const payload = (await res.json()) as { data: RefreshResult } | RefreshResult;
  return ("data" in payload ? payload.data : payload) as RefreshResult;
}

async function safeJson(res: Response): Promise<any> {
  try {
    return await res.json();
  } catch {
    return null;
  }
}
