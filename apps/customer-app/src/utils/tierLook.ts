/** How a points tier looks. The tier itself and its rules are the server's. */
import type { MyPoints } from '../services/api/points';

const LOOKS: Record<string, { color: string; icon: string }> = {
  Bronze:   { color: '#CD7F32', icon: 'ribbon-outline' },
  Silver:   { color: '#C0C0C0', icon: 'ribbon-outline' },
  Gold:     { color: '#FFAB00', icon: 'star-outline' },
  Platinum: { color: '#00E5FF', icon: 'diamond-outline' },
};

export const tierLook = (tier?: string) => LOOKS[tier ?? ''] ?? LOOKS.Bronze;

/** Percent of the way to the next tier. */
export const tierProgress = ({ earned_total, next_tier }: MyPoints) =>
  next_tier ? Math.min(100, Math.round((earned_total / next_tier.min_points) * 100)) : 100;
