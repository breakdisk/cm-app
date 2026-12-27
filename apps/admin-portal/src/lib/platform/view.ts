/** What the platform screens decide and say, apart from the components so it can be tested. */

export const STATES = ["draft", "under_review", "rejected", "active", "restricted", "closed"] as const;
export const PLANS = ["starter", "growth", "business", "enterprise"] as const;

export type CompanyState = (typeof STATES)[number];
export type Plan = (typeof PLANS)[number];
export type Level = "owner" | "reviewer";
export type Action = "approve" | "reject" | "plan" | "restrict" | "reopen" | "close";

const OWNER_ACTIONS: Partial<Record<CompanyState, Action[]>> = {
  active: ["plan", "restrict", "close"],
  restricted: ["plan", "reopen", "close"],
  closed: ["reopen"],
};

export type AdminHelp = "none" | "warn" | "invite" | "pending";

/** An identity service that does not count admins yet shows nothing. */
export function adminHelp(
  company: { state: CompanyState; admin_count?: number; admin_invitation?: unknown },
  level: Level,
): AdminHelp {
  if (company.admin_count !== 0 || (company.state !== "active" && company.state !== "restricted")) return "none";
  if (company.admin_invitation) return "pending";
  return level === "owner" ? "invite" : "warn";
}

export function adminInviteText({ firstName, company, email, link }: {
  firstName: string; company: string; email: string; link: string;
}): string {
  return `${firstName ? `Hi ${firstName}` : "Hello"}, CargoMarket invited you to be the admin of ${company}. Open this link and sign in with ` +
    `${email}: ${link} The link works for 7 days.`;
}

/** The server is the gate; this only keeps what would be refused off the screen. */
export function actionsFor(state: CompanyState, level: Level): Action[] {
  if (state === "under_review") return ["approve", "reject"];
  return level === "owner" ? OWNER_ACTIONS[state] ?? [] : [];
}

/** Surrounding spaces are not seen on a screen, so they do not count. */
export function nameMatches(typed: string, name: string): boolean {
  return typed.trim() === name.trim();
}

/** A day before today (UTC) can be kept as it is stored, never newly set. */
export function pastTrialDay(day: string, stored: string, now = new Date()): boolean {
  return day !== "" && day !== stored && day < now.toISOString().slice(0, 10);
}

/** Only an owner may send a choice, so what was typed before a change of level is left out. */
export function approveChoices(level: Level, { plan, day, currency }: { plan: Plan; day: string; currency: string }) {
  if (level !== "owner") return {};
  return { plan, ...(day && { trial_ends_on: day }), ...(currency && { currency }) };
}

/** A change on its way keeps its dialog. */
export function dismissal(busy: boolean, close: () => void): () => void {
  return busy ? () => {} : close;
}

/** A success closes its own dialog and no other. */
export function afterDone(open: Action | null, done: Action): Action | null {
  return open === done ? null : open;
}

export function approvedText(company: string): string {
  return `Good news! ${company} is approved on CargoMarket. Sign in as usual and you can start. Welcome aboard!`;
}

export function rejectedText(company: string, reason: string): string {
  const why = reason.trim().replace(/\.+$/, "");
  return `Hello! We checked the application of ${company} and could not approve it yet. Reason: ${why}. ` +
    "Please reply here if you have a question.";
}

/** Empty is allowed: the currency is optional. */
export function badCurrency(currency: string): boolean {
  return currency !== "" && !/^[A-Z]{3}$/.test(currency);
}

export function utcDay(iso: string, locale = "en-GB"): string {
  return new Intl.DateTimeFormat(locale, { day: "numeric", month: "short", year: "numeric", timeZone: "UTC" })
    .format(new Date(iso));
}

export function utcTime(iso: string, locale = "en-GB"): string {
  const time = new Date(iso).toISOString().slice(11, 16);
  return `${utcDay(iso, locale)}, ${time} UTC`;
}

/** The stored day, as a date field and the server write it. */
export function storedDay(iso: string | null): string {
  return iso ? new Date(iso).toISOString().slice(0, 10) : "";
}

/** The other changed columns are internal; the state and the reason say the same. */
const SHOWN = ["state", "plan", "trial_ends_at", "currency", "admin_email"] as const;

export interface Change {
  field: (typeof SHOWN)[number];
  from: string | null;
  to: string | null;
}

type Values = Record<string, unknown> | null;

export function historyChanges({ old_value, new_value }: { old_value: Values; new_value: Values }): Change[] {
  const text = (v: unknown) => (typeof v === "string" ? v : null);
  return SHOWN
    .map((field) => ({ field, from: text(old_value?.[field]), to: text(new_value?.[field]) }))
    // A new link keeps the address, and the entry still has to name it.
    .filter((c) => c.from !== c.to || (c.field === "admin_email" && c.to !== null));
}

export type RefusalKind =
  | "ended" | "owner_only" | "company" | "not_found" | "conflict" | "invalid" | "busy" | "general";

export function refusalKind(status: number, body: string): RefusalKind {
  if (status === 401) return "ended";
  if (status === 404) return "not_found";
  if (status === 409) return "conflict";
  if (status === 400 || status === 422) return "invalid";
  if (status === 429) return "busy";
  if (status !== 403) return "general";
  let code = "";
  let message = "";
  try {
    const error = JSON.parse(body)?.error;
    code = error?.code ?? "";
    message = error?.message ?? (typeof error === "string" ? error : "");
  } catch {
    return "general";
  }
  if (code === "COMPANY_SESSION") return "company";
  if (message.endsWith("for platform_refused")) return "ended";
  if (message.endsWith("for platform:manage")) return "owner_only";
  return "general";
}
