import { getEngagementClient } from '../client';
import { getMyConsent, setMyConsent } from '../consent';

const client = getEngagementClient() as unknown as { get: jest.Mock; put: jest.Mock };

test('the choice is read from under data', async () => {
  client.get.mockResolvedValueOnce({ data: { data: { granted: true, at: null, wording: '2026-12-27' } } });
  await expect(getMyConsent()).resolves.toBe(true);
  expect(client.get).toHaveBeenCalledWith('/v1/engagement/consent/me');
});

test('an answer without a choice is a failure, not a no', async () => {
  client.get.mockResolvedValueOnce({ data: {} });
  await expect(getMyConsent()).rejects.toThrow();
});

test('the choice is saved with the wording that was shown', async () => {
  await setMyConsent(false);
  expect(client.put).toHaveBeenCalledWith('/v1/engagement/consent/me', { granted: false, wording: '2026-12-27' });
});
