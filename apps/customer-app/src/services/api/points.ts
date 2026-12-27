/** Loyalty points, kept by the server: `GET /v1/promotions/points/me`. */
import { getPromotionsClient } from './client';

export interface MyPoints {
  /** False where the tenant has the programme off. */
  enabled: boolean;
  balance: number;
  earned_total: number;
  tier: string;
  percent: number;
  next_tier: { name: string; min_points: number; percent: number; points_to_go: number } | null;
  /** What one point takes off, per currency. Absent from an older server. */
  cents_per_point?: Record<string, number>;
  min_to_redeem?: number;
}

/** 0: points pay nothing in this currency. An older server values pesos only. */
export function pointValue(points: MyPoints, currency: string): number {
  return points.cents_per_point?.[currency] ?? (currency === 'PHP' ? 10 : 0);
}

export function canRedeemPoints(points: MyPoints | null, currency: string): points is MyPoints {
  return !!points?.enabled && points.balance >= (points.min_to_redeem ?? 100) && pointValue(points, currency) > 0;
}

export async function getMyPoints(): Promise<MyPoints> {
  const response = await getPromotionsClient().get<{ data: MyPoints }>('/v1/promotions/points/me');
  if (typeof response.data?.data?.balance !== 'number') throw new Error('No points in the answer');
  return response.data.data;
}
