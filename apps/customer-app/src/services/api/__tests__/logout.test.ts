/**
 * Sign-out ends the sign-in on the server without ever waiting for it.
 */
jest.mock('expo-secure-store', () => {
  const store = new Map<string, string>();
  return {
    getItemAsync: jest.fn(async (k: string) => store.get(k) ?? null),
    setItemAsync: jest.fn(async (k: string, v: string) => { store.set(k, v); }),
    deleteItemAsync: jest.fn(async (k: string) => { store.delete(k); }),
  };
});

// Native modules the push-token removal imports but does not use.
jest.mock('expo-notifications', () => ({ setNotificationHandler: jest.fn() }));
jest.mock('expo-device', () => ({}));
jest.mock('expo-constants', () => ({ __esModule: true, default: {}, ExecutionEnvironment: {} }));

import * as SecureStore from 'expo-secure-store';
import { logout } from '../auth';
import { getIdentityClient } from '../client';
import { unregisterPushToken } from '../../notifications';

const fetchMock = jest.fn();

beforeEach(async () => {
  fetchMock.mockReset().mockResolvedValue({ ok: true, status: 204 });
  global.fetch = fetchMock as unknown as typeof fetch;
  await SecureStore.setItemAsync('auth_token', 'access-1');
  await SecureStore.setItemAsync('refresh_token', 'refresh-1');
});

afterEach(() => jest.useRealTimers());

async function expectSignedOut() {
  await expect(SecureStore.getItemAsync('auth_token')).resolves.toBeNull();
  await expect(SecureStore.getItemAsync('refresh_token')).resolves.toBeNull();
}

describe('logout', () => {
  it('sends the stored refresh token to the server', async () => {
    await logout();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toMatch(/\/v1\/auth\/logout$/);
    expect(init.method).toBe('POST');
    expect(JSON.parse(init.body)).toEqual({ refresh_token: 'refresh-1' });
    expect(init.headers).not.toHaveProperty('Authorization');
    await expectSignedOut();
  });

  it('does not wait for the server', async () => {
    jest.useFakeTimers();
    fetchMock.mockReturnValue(new Promise(() => {}));

    await logout();

    await expectSignedOut();
  });

  it('gives up on a silent server after five seconds', async () => {
    jest.useFakeTimers();
    fetchMock.mockReturnValue(new Promise(() => {}));

    await logout();
    const { signal } = fetchMock.mock.calls[0][1];
    jest.advanceTimersByTime(4_999);
    expect(signal.aborted).toBe(false);
    jest.advanceTimersByTime(1);
    expect(signal.aborted).toBe(true);
  });

  it.each([
    ['offline', () => Promise.reject(new TypeError('Network request failed'))],
    ['a server without the route', () => Promise.resolve({ ok: false, status: 404 })],
    ['a server that could not record it', () => Promise.resolve({ ok: false, status: 503 })],
  ])('signs out when %s', async (_name, response) => {
    fetchMock.mockImplementation(response);

    await expect(logout()).resolves.toBeUndefined();

    await expectSignedOut();
  });

  it('leaves the push token removal the access token it needs', async () => {
    await SecureStore.setItemAsync('push_token', 'push-1');
    const client = getIdentityClient();

    // As ProfileScreen runs them: not awaited, then sign-out.
    const unregistered = unregisterPushToken();
    await logout();
    await unregistered;

    expect(client.delete).toHaveBeenCalledWith('/v1/push-tokens', {
      data: { token: 'push-1' },
      headers: { Authorization: 'Bearer access-1' },
    });
  });

  it('calls nothing when there is no refresh token', async () => {
    await SecureStore.deleteItemAsync('refresh_token');

    await logout();

    expect(fetchMock).not.toHaveBeenCalled();
    await expectSignedOut();
  });
});
