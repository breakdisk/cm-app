import { createApiClient, ApiResponse, PaginatedApiResponse } from "./client";

export interface Invoice {
  id: string;
  invoice_number: string;
  tenant_id: string;
  merchant_id?: string;
  status: InvoiceStatus;
  period_from: string;
  period_to: string;
  line_items: InvoiceLineItem[];
  subtotal_php: number;
  tax_php: number;
  total_php: number;
  paid_at?: string;
  due_date: string;
  created_at: string;
}

export type InvoiceStatus =
  | "draft"
  | "issued"
  | "paid"
  | "overdue"
  | "cancelled";

export interface InvoiceLineItem {
  description: string;
  quantity: number;
  unit_price_php: number;
  total_php: number;
}

export interface CodBalance {
  merchant_id: string;
  pending_php: number;
  remitted_php: number;
  total_php: number;
  shipments_pending_cod: number;
  last_remittance_at?: string;
  next_remittance_date?: string;
}

export interface CodRemittance {
  id: string;
  merchant_id: string;
  amount_php: number;
  shipment_count: number;
  status: "pending" | "processing" | "completed" | "failed";
  bank_reference?: string;
  created_at: string;
  completed_at?: string;
}

export interface Wallet {
  tenant_id: string;
  balance_php: number;
  reserved_php: number;
  available_php: number;
  currency: "PHP";
}

export interface WalletTransaction {
  id: string;
  type: "credit" | "debit";
  amount_php: number;
  description: string;
  reference_id?: string;
  balance_after_php: number;
  created_at: string;
}

interface StoredLineItem {
  description: string;
  quantity: number;
  unit_price: { amount: number };
  discount?: { amount: number } | null;
}

interface StoredRemittanceBatch {
  id: string;
  merchant_id: string;
  cod_count: number;
  net_cents: number;
  status: "created" | "paid" | "failed";
  created_at: string;
  paid_at?: string | null;
}

export const billingApi = {
  // ── Invoices ──────────────────────────────────────────────────

  /** List invoices for the tenant */
  listInvoices: (
    params: {
      status?: InvoiceStatus;
      merchant_id?: string;
      page?: number;
      per_page?: number;
    },
    token: string
  ) =>
    createApiClient(token)
      .get<PaginatedApiResponse<Invoice>>("/v1/invoices", { params })
      .then((r) => r.data),

  /** Line items of one invoice. The by-id route returns the stored shape. */
  getInvoiceLines: (invoiceId: string, token: string) =>
    createApiClient(token)
      .get<ApiResponse<{ line_items: StoredLineItem[] }>>(`/v1/invoices/${invoiceId}`)
      .then((r): InvoiceLineItem[] =>
        (r.data.data.line_items ?? []).map((li) => ({
          description:    li.description,
          quantity:       li.quantity,
          unit_price_php: li.unit_price.amount / 100,
          total_php:
            Math.max(li.unit_price.amount * li.quantity - (li.discount?.amount ?? 0), 0) / 100,
        }))),

  /** Generate invoice for a billing period */
  generateInvoice: (
    payload: {
      merchant_id?: string;
      period_from: string;
      period_to: string;
    },
    token: string
  ) =>
    createApiClient(token)
      .post<ApiResponse<Invoice>>("/v1/invoices/generate", payload)
      .then((r) => r.data.data),

  /** Download invoice as PDF */
  downloadInvoicePdf: (invoiceId: string, token: string) =>
    createApiClient(token)
      .get<Blob>(`/v1/invoices/${invoiceId}/pdf`, {
        responseType: "blob",
      })
      .then((r) => r.data),

  /** Re-send invoice email/SMS to the customer via the engagement engine */
  resendInvoice: (invoiceId: string, token: string) =>
    createApiClient(token)
      .post<ApiResponse<{ sent: boolean }>>(`/v1/invoices/${invoiceId}/resend`)
      .then((r) => r.data.data),

  // ── COD Management ────────────────────────────────────────────

  /** Get COD balance for a merchant */
  getCodBalance: (merchantId: string, token: string) =>
    createApiClient(token)
      .get<{
        merchant_id: string;
        pending_cents: number;
        remitted_cents: number;
        total_cents: number;
        shipments_pending_cod: number;
        currency: string;
      }>(`/v1/cod/balance/${merchantId}`)
      .then((r): CodBalance => ({
        merchant_id:           r.data.merchant_id,
        pending_php:           r.data.pending_cents  / 100,
        remitted_php:          r.data.remitted_cents / 100,
        total_php:             r.data.total_cents    / 100,
        shipments_pending_cod: r.data.shipments_pending_cod ?? 0,
      })),

  /** List COD remittance batches for a merchant */
  listCodRemittances: (
    params: {
      merchant_id: string;
      limit?: number;
    },
    token: string
  ) =>
    createApiClient(token)
      .get<{ data: StoredRemittanceBatch[]; total: number }>("/v1/cod/remittances", {
        params,
      })
      .then((r) => ({
        total: r.data.total,
        data: r.data.data.map((b): CodRemittance => ({
          id:             b.id,
          merchant_id:    b.merchant_id,
          amount_php:     b.net_cents / 100,
          shipment_count: b.cod_count,
          status:         b.status === "paid" ? "completed" : b.status === "failed" ? "failed" : "pending",
          created_at:     b.created_at,
          completed_at:   b.paid_at ?? undefined,
        })),
      })),

  /** Trigger COD reconciliation (internal/ops use only — normally called by pod service) */
  reconcileCod: (
    payload: {
      shipment_id: string;
      pod_id: string;
      driver_id: string;
      amount_cents: number;
      customer_phone?: string;
      customer_name?: string;
    },
    token: string
  ) =>
    createApiClient(token)
      .post<void>("/v1/cod/reconcile", payload)
      .then((r) => r.data),

  // ── Wallet ────────────────────────────────────────────────────

  /** Get tenant wallet balance */
  getWallet: (token: string) =>
    createApiClient(token)
      .get<ApiResponse<Wallet>>("/v1/wallet")
      .then((r) => r.data.data),

  /** Get wallet transaction history */
  getWalletTransactions: (
    params: { cursor?: string; limit?: number },
    token: string
  ) =>
    createApiClient(token)
      .get<{ data: WalletTransaction[]; next_cursor: string | null }>(
        "/v1/wallet/transactions",
        { params }
      )
      .then((r) => r.data),
};
