/** What the billing page may show, and loading it call by call. */
import type { billingApi, CodBalance, CodRemittance, Invoice, Wallet } from "./billing";

/** Read, not verified: the server decides. This only hides what it would refuse. */
export function tokenClaims(token: string | null): { tenantId: string | null; permissions: string[] } {
  try {
    const claims = JSON.parse(atob(token!.split(".")[1].replace(/-/g, "+").replace(/_/g, "/")));
    return { tenantId: claims.tenant_id ?? null, permissions: claims.permissions ?? [] };
  } catch {
    return { tenantId: null, permissions: [] };
  }
}

/** Resend and PDF download need tenant billing staff, not `billing:view_own`. */
export const canUseInvoiceActions = (permissions: string[]) =>
  permissions.some((p) => p === "payments:read" || p === "*");

type Api = Pick<typeof billingApi, "listInvoices" | "getWallet" | "getCodBalance" | "listCodRemittances">;

/** Each call stands alone: one refusal leaves the others on screen. */
export async function loadBilling(api: Api, tenantId: string | null) {
  const out = {
    invoices:    [] as Invoice[],
    wallet:      null as Wallet | null,
    codBalance:  null as CodBalance | null,
    remittances: [] as CodRemittance[],
    error:       null as string | null,
  };
  const failed = (e: unknown) => {
    out.error ??= (e as { message?: string })?.message ?? "Failed to load billing data";
  };
  await Promise.all([
    api.listInvoices({}, "").then((r) => { out.invoices = r.data ?? []; }).catch(failed),
    api.getWallet("").then((w) => { out.wallet = w; }).catch(failed),
  ]);
  // Merchant id is the tenant id (1:1 for the merchant portal).
  const merchantId = out.wallet?.tenant_id ?? tenantId;
  if (merchantId) {
    await Promise.all([
      api.getCodBalance(merchantId, "").then((b) => { out.codBalance = b; }).catch(failed),
      api.listCodRemittances({ merchant_id: merchantId, limit: 10 }, "")
        .then((r) => { out.remittances = r.data ?? []; }).catch(failed),
    ]);
  }
  return out;
}
