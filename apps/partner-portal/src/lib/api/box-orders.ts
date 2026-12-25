/** Box orders (order-intake): packing first, the box later. */
import { createApiClient } from "./client";
import type {
  BoxOrder, CreateBody, Failure, PackingPartner, Price, PriceBody, RateCardLike, ReadyBody,
} from "@/lib/box-orders/view";

export interface OrderFilter {
  phone?: string;
  state?: string;
  limit: number;
  offset: number;
}

const http = () => createApiClient();
const unwrap = <T>(body: unknown): T => ((body as { data?: T })?.data ?? body) as T;

export const boxOrdersApi = {
  /** Null = this server has no box orders yet. */
  async list({ phone, state, limit, offset }: OrderFilter): Promise<{ data: BoxOrder[]; total: number } | null> {
    try {
      const params = {
        ...(phone?.trim() ? { phone: phone.trim() } : {}),
        ...(state ? { state } : {}),
        limit,
        offset,
      };
      const { data } = await http().get<{ data: BoxOrder[]; total: number }>("/v1/box-orders", { params });
      return data;
    } catch (e) {
      if ((e as Failure).status === 404) return null;
      throw e;
    }
  },

  async get(id: string): Promise<BoxOrder> {
    const { data } = await http().get(`/v1/box-orders/${id}`);
    return unwrap<BoxOrder>(data);
  },

  async packingOffers(address: { country_code: string; city: string }): Promise<PackingPartner[]> {
    const { data } = await http().post<{ partners?: PackingPartner[] }>("/v1/box-orders/packing-offers", {
      address: { country_code: address.country_code.trim().toUpperCase(), city: address.city.trim() },
    });
    return data.partners ?? [];
  },

  async create(body: CreateBody): Promise<BoxOrder> {
    const { data } = await http().post("/v1/box-orders", body);
    return unwrap<BoxOrder>(data);
  },

  async price(id: string, body: PriceBody): Promise<Price> {
    const { data } = await http().post<Price>(`/v1/box-orders/${id}/ready/price`, body);
    return data;
  },

  async ready(id: string, body: ReadyBody): Promise<void> {
    await http().post(`/v1/box-orders/${id}/ready`, body);
  },

  async cancel(id: string): Promise<void> {
    await http().post(`/v1/box-orders/${id}/cancel`);
  },

  async close(id: string): Promise<void> {
    await http().post(`/v1/box-orders/${id}/close`);
  },

  /** A partner's saved box rates; null when none are saved. */
  async rateCard(carrierId: string): Promise<RateCardLike | null> {
    try {
      const { data } = await http().get<RateCardLike>(`/v1/carriers/${carrierId}/balikbayan-rates`);
      return data;
    } catch (e) {
      if ((e as Failure).status === 404) return null;
      throw e;
    }
  },
};
