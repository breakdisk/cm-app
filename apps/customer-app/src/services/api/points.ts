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
}

export async function getMyPoints(): Promise<MyPoints> {
  const response = await getPromotionsClient().get<{ data: MyPoints }>('/v1/promotions/points/me');
  if (typeof response.data?.data?.balance !== 'number') throw new Error('No points in the answer');
  return response.data.data;
}
