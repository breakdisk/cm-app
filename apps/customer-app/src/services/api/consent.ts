/** The customer's say on offers and news (`/v1/engagement/consent/me`), kept by the server. */
import { getEngagementClient } from './client';

/** The wording shown beside the switch. Change it together with the text. */
const WORDING = '2026-12-27';

export async function getMyConsent(): Promise<boolean> {
  const response = await getEngagementClient().get<{ data: { granted: boolean } }>('/v1/engagement/consent/me');
  const granted = response.data?.data?.granted;
  if (typeof granted !== 'boolean') throw new Error('No choice in the answer');
  return granted;
}

export async function setMyConsent(granted: boolean): Promise<void> {
  await getEngagementClient().put('/v1/engagement/consent/me', { granted, wording: WORDING });
}
