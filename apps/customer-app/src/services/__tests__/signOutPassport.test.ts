import { signOut } from '../signOut';
import { discardQueuedPassports } from '../../db/sync';

jest.mock('../../db/sync', () => ({ discardQueuedPassports: jest.fn(async () => {}) }));
jest.mock('../api/auth', () => ({ logout: jest.fn(async () => {}) }));

test('signing out deletes queued passport copies, and still signs out if that fails', async () => {
  const dispatch = jest.fn();
  await signOut(dispatch);
  (discardQueuedPassports as jest.Mock).mockRejectedValueOnce(new Error('disk'));
  await signOut(dispatch);
  expect(discardQueuedPassports).toHaveBeenCalledTimes(2);
  expect(dispatch).toHaveBeenCalledTimes(2);
});
