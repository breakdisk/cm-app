/**
 * The one sign-out every button uses: end the sign-in on the server, push token
 * included, then reset the app.
 */
jest.mock('expo-secure-store', () => {
  const store = new Map<string, string>();
  return {
    getItemAsync: jest.fn(async (k: string) => store.get(k) ?? null),
    setItemAsync: jest.fn(async (k: string, v: string) => { store.set(k, v); }),
    deleteItemAsync: jest.fn(async (k: string) => { store.delete(k); }),
  };
});

import * as SecureStore from 'expo-secure-store';
import { signOut } from '../signOut';

const getItem = SecureStore.getItemAsync as jest.Mock;
const deleteItem = SecureStore.deleteItemAsync as jest.Mock;
const readItem = getItem.getMockImplementation()!;
const removeItem = deleteItem.getMockImplementation()!;
const fetchMock = jest.fn();
const signedOut = { type: 'auth/logout', payload: undefined };

beforeEach(async () => {
  getItem.mockImplementation(readItem);
  deleteItem.mockImplementation(removeItem);
  fetchMock.mockReset().mockResolvedValue({ ok: true, status: 204 });
  global.fetch = fetchMock as unknown as typeof fetch;
  // The access token has expired: what a "Session expired" button signs out from.
  await SecureStore.setItemAsync('auth_token', 'expired');
  await SecureStore.setItemAsync('refresh_token', 'refresh-1');
  await SecureStore.setItemAsync('push_token', 'push-1');
});

afterEach(() => jest.useRealTimers());

async function expectSignedOut(dispatch: jest.Mock) {
  for (const key of ['auth_token', 'refresh_token', 'push_token']) {
    await expect(SecureStore.getItemAsync(key)).resolves.toBeNull();
  }
  expect(dispatch).toHaveBeenCalledWith(signedOut);
}

describe('signOut', () => {
  it('reads both tokens before wiping either, then resets the app', async () => {
    const steps: string[] = [];
    getItem.mockImplementation(async (k: string) => { steps.push(`read ${k}`); return readItem(k); });
    deleteItem.mockImplementation(async (k: string) => { steps.push(`wipe ${k}`); return removeItem(k); });
    const dispatch = jest.fn(() => { steps.push('reset'); }) as jest.Mock;

    await signOut(dispatch);

    const firstWipe = steps.findIndex(s => s.startsWith('wipe'));
    expect(steps.slice(0, firstWipe).sort()).toEqual(['read push_token', 'read refresh_token']);
    expect(steps).toContain('wipe push_token');
    expect(steps[steps.length - 1]).toBe('reset');
  });

  it('needs no access token to remove the push token', async () => {
    const dispatch = jest.fn();

    await signOut(dispatch);

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toMatch(/\/v1\/auth\/logout$/);
    expect(JSON.parse(init.body)).toEqual({ refresh_token: 'refresh-1', push_token: 'push-1' });
    await expectSignedOut(dispatch);
  });

  it('signs out without waiting for a silent server', async () => {
    jest.useFakeTimers();
    fetchMock.mockReturnValue(new Promise(() => {}));
    const dispatch = jest.fn();

    await signOut(dispatch);

    await expectSignedOut(dispatch);
  });

  it('signs out offline', async () => {
    fetchMock.mockRejectedValue(new TypeError('Network request failed'));
    const dispatch = jest.fn();

    await signOut(dispatch);

    await expectSignedOut(dispatch);
  });

  it('still resets the app when the store cannot be read or cleared', async () => {
    getItem.mockImplementation(async () => { throw new Error('keystore'); });
    deleteItem.mockImplementation(async () => { throw new Error('keystore'); });
    const dispatch = jest.fn();

    await signOut(dispatch);

    expect(dispatch).toHaveBeenCalledWith(signedOut);
  });
});
