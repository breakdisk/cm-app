/** What the store has earned and been paid (payments). Read only. */
import { createApiClient, type PaginatedApiResponse } from "./client";

/** `LedgerEntry` in services/payments/src/domain/entities/partner_ledger.rs. */
export interface LedgerEntry {
  id: string;
  carrier_id: string;
  entry_type: string;
  bucket: string;
  amount_cents: number;
  currency: string;
  shipment_id?: string | null;
  awb?: string | null;
  attempt_no?: number | null;
  reason?: string | null;
  occurred_at: string;
  recorded_at: string;
  settlement_id?: string | null;
}

export interface Balance {
  currency: string;
  balance_cents: number;
}

/** `Settlement`, as a store sees it: staff ids are left out. */
export interface Settlement {
  id: string;
  carrier_id: string;
  currency: string;
  period_start: string;
  period_end: string;
  status: string;
  total_cents: number;
  entry_count: number;
  created_at: string;
  approved_at?: string | null;
  paid_at?: string | null;
  bank_reference?: string | null;
}

export type LedgerPage = PaginatedApiResponse<LedgerEntry> & { balances: Balance[] };

export interface SettlementDetail {
  data: Settlement;
  entries: PaginatedApiResponse<LedgerEntry>;
}

export const storeLedgerApi = {
  entries: async (page: number, perPage: number): Promise<LedgerPage> => {
    const res = await createApiClient().get<LedgerPage>("/v1/partner-ledger/me", { params: { page, per_page: perPage } });
    return res.data;
  },
  settlements: async (page: number, perPage: number): Promise<PaginatedApiResponse<Settlement>> => {
    const res = await createApiClient().get<PaginatedApiResponse<Settlement>>("/v1/partner-settlements/me", {
      params: { page, per_page: perPage },
    });
    return res.data;
  },
  settlement: async (id: string, page: number, perPage: number): Promise<SettlementDetail> => {
    const res = await createApiClient().get<SettlementDetail>(`/v1/partner-settlements/me/${encodeURIComponent(id)}`, {
      params: { page, per_page: perPage },
    });
    return res.data;
  },
};

