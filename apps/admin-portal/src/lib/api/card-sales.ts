/** Card sales: what customers paid by card for a partner (payments). Read only. */
import { createApiClient } from "./client";

export interface CardEntry {
  id: string;
  entry_type: string;
  /** Signed, in minor units of `currency`. */
  amount_cents: number;
  currency: string;
  shipment_id?: string | null;
  awb?: string | null;
  occurred_at: string;
  reason?: string | null;
  commission_bps?: number | null;
}

export interface CardSalesPage {
  balances: { currency: string; balance_cents: number }[];
  data: CardEntry[];
  total: number;
}

export type CardLine =
  | {
      kind: "sale"; key: string; at: string; awb: string | null; currency: string;
      paid: number | null; commission: number | null; share: number | null; commissionBps: number | null;
    }
  | {
      kind: "other"; key: string; at: string; awb: string | null; currency: string;
      type: string; amount: number; reason: string | null;
    };

type Sale = Extract<CardLine, { kind: "sale" }>;

/**
 * One line per shipment from its card_sale and commission rows; everything else on its own.
 * The share stays empty until both rows are here: they can fall on two pages.
 */
export function saleLines(entries: CardEntry[]): CardLine[] {
  const lines: CardLine[] = [];
  const sales = new Map<string, Sale>();
  for (const e of entries) {
    const base = { at: e.occurred_at, awb: e.awb ?? null, currency: e.currency };
    if (!e.shipment_id || (e.entry_type !== "card_sale" && e.entry_type !== "commission")) {
      lines.push({ ...base, kind: "other", key: e.id, type: e.entry_type, amount: e.amount_cents, reason: e.reason ?? null });
      continue;
    }
    const key = `${e.shipment_id}:${e.currency}`;
    let line = sales.get(key);
    if (!line) {
      line = { ...base, kind: "sale", key, paid: null, commission: null, share: null, commissionBps: null };
      sales.set(key, line);
      lines.push(line);
    }
    line.awb = line.awb ?? base.awb;
    if (e.entry_type === "card_sale") {
      line.paid = (line.paid ?? 0) + e.amount_cents;
    } else {
      line.commission = (line.commission ?? 0) - e.amount_cents;
      line.commissionBps = e.commission_bps ?? line.commissionBps;
    }
    line.share = line.paid === null || line.commission === null ? null : line.paid - line.commission;
  }
  return lines;
}

export const CARD_SALES_PER_PAGE = 20;

/** Null = this server has no card sales yet. */
async function read(url: string, params: Record<string, string | number>): Promise<CardSalesPage | null> {
  try {
    const { data } = await createApiClient().get<CardSalesPage>(url, { params });
    return data;
  } catch (e) {
    if ((e as { status?: number }).status === 404) return null;
    throw e;
  }
}

/** What the card sales panel shows. `key` is whose sales `data` belongs to. */
export interface Panel {
  key: unknown;
  data: CardSalesPage | null;
  /** The page `data` came from. */
  page: number;
  busy: boolean;
  failed: boolean;
  /** Hidden until the server has answered once. */
  shown: boolean;
}

export const emptyPanel: Panel = { key: null, data: null, page: 1, busy: true, failed: false, shown: false };

/** The same key keeps what is on screen; another key never shows the former one's figures. */
export const loading = (p: Panel, key: unknown): Panel =>
  p.key === key ? { ...p, busy: true } : { ...emptyPanel, key, shown: p.shown };

/** A null result is a server without card sales. */
export const answered = (p: Panel, page: number, data: CardSalesPage | null): Panel =>
  data === null
    ? { ...emptyPanel, key: p.key, busy: false }
    : { key: p.key, data, page, busy: false, failed: false, shown: true };

export const failed = (p: Panel): Panel => ({ ...p, busy: false, failed: true, shown: true });

export const cardSalesApi = {
  mine: (page: number) => read("/v1/card-sales/me", { page, per_page: CARD_SALES_PER_PAGE }),
  forCarrier: (carrierId: string, page: number) =>
    read("/v1/card-sales", { carrier_id: carrierId, page, per_page: CARD_SALES_PER_PAGE }),
};
