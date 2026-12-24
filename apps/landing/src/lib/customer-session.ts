/**
 * A customer's sign-in by phone code. The tokens live in this tab only and are
 * sent only to our own API.
 */
import { API_BASE } from "@/lib/api-base";
import { dropTab, readTab, writeTab } from "@/lib/tab-store";

export class SignedOut extends Error {
  constructor() {
    super("Please sign in again.");
    this.name = "SignedOut";
  }
}

const COUNTRY: Record<string, string> = { AED: "971", PHP: "63" };

/** The number in E.164, or null. A local number is read as one of the store's country. */
export function normalisePhone(raw: string, currency: string): string | null {
  const typed = raw.replace(/[\s().-]/g, "");
  if (!/^\+?\d+$/.test(typed)) return null;
  const home = COUNTRY[currency] ?? COUNTRY.AED;

  let digits: string;
  if (typed.startsWith("+")) digits = typed.slice(1);
  else if (typed.startsWith("00")) digits = typed.slice(2);
  else if (typed.startsWith("0")) digits = home + typed.slice(1);
  else if (typed.startsWith(home) && typed.length >= home.length + 9) digits = typed;
  else digits = home + typed;

  // People often keep the local leading zero after the country code.
  digits = digits.replace(/^(971|63)0/, "$1");

  const [min, max] = digits.startsWith("971") ? [11, 12] : digits.startsWith("63") ? [10, 12] : [8, 15];
  return digits.length >= min && digits.length <= max ? `+${digits}` : null;
}

interface Tokens {
  access: string;
  refresh: string;
}

const key = (tenantSlug: string) => `los.customer.${tenantSlug}`;

function held(tenantSlug: string): Tokens | null {
  const t = readTab(key(tenantSlug)) as Tokens | null;
  return t?.access && t.refresh ? t : null;
}

export function isSignedIn(tenantSlug: string): boolean {
  return held(tenantSlug) !== null;
}

function postJson(path: string, body: unknown): Promise<Response> {
  return fetch(`${API_BASE}${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
}

function keep(tenantSlug: string, data: { access_token: string; refresh_token: string }): string {
  writeTab(key(tenantSlug), { access: data.access_token, refresh: data.refresh_token });
  return data.access_token;
}

async function askAuth(path: string, body: unknown, wrong: string): Promise<Response> {
  let res: Response;
  try {
    res = await postJson(path, body);
  } catch {
    throw new Error("We could not reach the store. Check your signal and try again.");
  }
  if (res.ok) return res;

  if (res.status === 401) throw new Error(wrong);
  const said = await res.json().then((j) => j?.error, () => null);
  if (res.status === 429) throw new Error("Too many tries just now. Wait a minute and try again.");
  const message = typeof said?.message === "string" ? said.message : "";
  throw new Error(
    res.status < 500 && message
      ? message.replace(/^(Business rule violation|Validation failed): /, "")
      : "That did not work. Please try again.",
  );
}

export async function sendCode(phone: string, tenantSlug: string): Promise<void> {
  await askAuth(
    "/v1/auth/otp/send",
    { phone_number: phone, tenant_slug: tenantSlug, role: "customer" },
    "We could not send a code to that number.",
  );
}

export async function verifyCode(phone: string, code: string, tenantSlug: string): Promise<void> {
  const res = await askAuth(
    "/v1/auth/otp/verify",
    { phone_number: phone, otp_code: code, tenant_slug: tenantSlug, role: "customer" },
    "That code is not right or has expired. Send a new one and try again.",
  );
  keep(tenantSlug, (await res.json()).data);
}

function signOut(tenantSlug: string): never {
  dropTab(key(tenantSlug));
  throw new SignedOut();
}

const renewing = new Map<string, Promise<string>>();

async function renew(tenantSlug: string, refresh: string): Promise<string> {
  const res = await postJson("/v1/auth/refresh", { refresh_token: refresh });
  // Only a refusal ends the sign-in; a busy or broken server does not.
  if (res.status >= 400 && res.status < 500 && res.status !== 429) signOut(tenantSlug);
  if (!res.ok) throw new Error("Could not renew the sign-in.");
  return keep(tenantSlug, (await res.json()).data);
}

function renewed(tenantSlug: string, stale: string): Promise<string> {
  const now = held(tenantSlug);
  if (!now) throw new SignedOut();
  // Another call renewed it while this one was on its way.
  if (now.access !== stale) return Promise.resolve(now.access);

  let running = renewing.get(tenantSlug);
  if (!running) {
    running = renew(tenantSlug, now.refresh).finally(() => renewing.delete(tenantSlug));
    renewing.set(tenantSlug, running);
  }
  return running;
}

/** A call to our API as the signed-in customer, renewing a run-out sign-in once. */
export async function customerFetch(tenantSlug: string, path: string, init: RequestInit = {}): Promise<Response> {
  const tokens = held(tenantSlug);
  if (!tokens) throw new SignedOut();

  const send = (access: string) =>
    fetch(`${API_BASE}${path}`, {
      ...init,
      headers: { "Content-Type": "application/json", ...init.headers, Authorization: `Bearer ${access}` },
    });

  const res = await send(tokens.access);
  if (res.status !== 401) return res;
  const again = await send(await renewed(tenantSlug, tokens.access));
  if (again.status === 401) signOut(tenantSlug);
  return again;
}
