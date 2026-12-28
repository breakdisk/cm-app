/** A company's application, as the waiting page reads and words it. */

export interface Standing {
  state: string;
  review_note?: string | null;
}

export interface Company {
  name: string;
  currency: string | null;
  region: string | null;
  standing: Standing;
}

/** As identity answers: an older one sends no `standing`. */
export type IdentityCompany = Omit<Company, "standing"> & { standing?: Standing; status?: string };

export const standingOf = (company: IdentityCompany): Standing =>
  company.standing ?? { state: company.status === "draft" ? "draft" : "active" };

export type ApplicationView = "form" | "waiting" | "rejected" | "closed" | "open";

const VIEWS: Record<string, ApplicationView> = {
  draft:        "form",
  under_review: "waiting",
  rejected:     "rejected",
  closed:       "closed",
};

/** Active and restricted companies, and any state not named here, go to the portal. */
export const applicationView = (standing: Standing): ApplicationView => VIEWS[standing.state] ?? "open";

export type CompanyRead =
  | { kind: "company"; company: Company }
  /** `ended` is false for someone who never signed in to a company. */
  | { kind: "signed_out"; ended: boolean }
  | { kind: "failed" };

const codeOf = async (res: Response) =>
  ((await res.json().catch(() => null)) as { code?: string } | null)?.code;

export const signInPath = (portal: string, ended: boolean) => `/login?role=${portal}${ended ? "&error=expired" : ""}`;

/** `renew` asks for new tokens first, so an approval shows. */
export async function readCompany(renew: boolean): Promise<CompanyRead> {
  try {
    const res = await fetch("/api/company", { method: renew ? "POST" : "GET", cache: "no-store" });
    if (res.status === 401) return { kind: "signed_out", ended: (await codeOf(res)) !== "NO_SESSION" };
    // A platform session has no company to show.
    if (res.status === 403 && (await codeOf(res)) === "NOT_COMPANY") return { kind: "signed_out", ended: false };
    if (!res.ok) return { kind: "failed" };
    return { kind: "company", company: (await res.json()) as Company };
  } catch {
    return { kind: "failed" };
  }
}

const FINALIZE: Record<number, string> = {
  400: "Check the business name, currency and country.",
  403: "This account cannot send the application.",
  409: "Your application is already being reviewed.",
  422: "Check the business name, currency and country.",
};

export const finalizeSentence = (status: number) => FINALIZE[status] ?? "Setup failed. Please try again.";

export interface ApplicationFields {
  business_name: string;
  currency: string;
  region: string;
}

export type SendOutcome =
  | { kind: "portal" }
  | { kind: "waiting" }
  | { kind: "company"; company: Company }
  /** It was sent, but where it stands could not be read. */
  | { kind: "unread" }
  | { kind: "signed_out"; ended: boolean }
  | { kind: "refused"; sentence: string };

export async function sendApplication(fields: ApplicationFields): Promise<SendOutcome> {
  let res: Response;
  try {
    res = await fetch("/api/tenants/finalize", {
      method:  "POST",
      headers: { "Content-Type": "application/json" },
      body:    JSON.stringify(fields),
    });
  } catch {
    return { kind: "refused", sentence: "Network error. Please try again." };
  }
  if (res.status === 401) return { kind: "signed_out", ended: (await codeOf(res)) !== "NO_SESSION" };
  // 409: sent already, e.g. from another tab.
  if (res.status !== 409) {
    if (!res.ok) return { kind: "refused", sentence: finalizeSentence(res.status) };
    const body = (await res.json().catch(() => null)) as { tenant?: { status?: string } } | null;
    const status = body?.tenant?.status;
    if (status) return { kind: status === "active" ? "portal" : "waiting" };
  }
  const read = await readCompany(false);
  return read.kind === "failed" ? { kind: "unread" } : read;
}

export const CURRENCIES = [
  { code: "AED", label: "AED · UAE Dirham" },
  { code: "PHP", label: "PHP · Philippine Peso" },
  { code: "USD", label: "USD · US Dollar" },
  { code: "SGD", label: "SGD · Singapore Dollar" },
  { code: "MYR", label: "MYR · Malaysian Ringgit" },
  { code: "IDR", label: "IDR · Indonesian Rupiah" },
  { code: "THB", label: "THB · Thai Baht" },
  { code: "VND", label: "VND · Vietnamese Dong" },
  { code: "SAR", label: "SAR · Saudi Riyal" },
  { code: "QAR", label: "QAR · Qatari Riyal" },
  { code: "KWD", label: "KWD · Kuwaiti Dinar" },
  { code: "AUD", label: "AUD · Australian Dollar" },
  { code: "EUR", label: "EUR · Euro" },
  { code: "GBP", label: "GBP · Pound Sterling" },
];

export const REGIONS = [
  { code: "AE", label: "United Arab Emirates" },
  { code: "PH", label: "Philippines" },
  { code: "SG", label: "Singapore" },
  { code: "MY", label: "Malaysia" },
  { code: "ID", label: "Indonesia" },
  { code: "TH", label: "Thailand" },
  { code: "VN", label: "Vietnam" },
  { code: "SA", label: "Saudi Arabia" },
  { code: "QA", label: "Qatar" },
  { code: "KW", label: "Kuwait" },
  { code: "AU", label: "Australia" },
  { code: "US", label: "United States" },
  { code: "GB", label: "United Kingdom" },
  { code: "DE", label: "Germany" },
];
