/**
 * A refresh already in flight when the customer signs out must not put a
 * session back.
 */
jest.mock('expo-secure-store', () => {
  const store = new Map<string, string>();
  return {
    getItemAsync: jest.fn(async (k: string) => store.get(k) ?? null),
    setItemAsync: jest.fn(async (k: string, v: string) => { store.set(k, v); }),
    deleteItemAsync: jest.fn(async (k: string) => { store.delete(k); }),
  };
});

const mockInstance = Object.assign(jest.fn(async () => ({ data: {} })), {
  interceptors: {
    request: { use: jest.fn() },
    response: { use: jest.fn() },
  },
  post: jest.fn(),
});

jest.mock('axios', () => ({
  __esModule: true,
  default: { create: jest.fn(() => mockInstance) },
}));

import * as SecureStore from 'expo-secure-store';
import { createApiClient } from '../client';
import { logout } from '../auth';

it('does not restore the session when sign-out lands during a refresh', async () => {
  global.fetch = jest.fn(async () => ({ ok: true, status: 204 })) as unknown as typeof fetch;
  await SecureStore.setItemAsync('auth_token', 'expired');
  await SecureStore.setItemAsync('refresh_token', 'refresh-1');

  createApiClient('http://api.test');
  const onError = mockInstance.interceptors.response.use.mock.calls[0][1];

  let answer!: (v: unknown) => void;
  let asked!: () => void;
  const sent = new Promise<void>(resolve => { asked = resolve; });
  mockInstance.post.mockImplementation(() => {
    asked();
    return new Promise(resolve => { answer = resolve; });
  });

  const failed = onError({ config: { headers: {} }, response: { status: 401 }, message: 'expired' });
  await sent;
  await logout();
  answer({ data: { data: { access_token: 'fresh' } } });

  await expect(failed).rejects.toMatchObject({ status: 401 });
  await expect(SecureStore.getItemAsync('auth_token')).resolves.toBeNull();
  expect(mockInstance).not.toHaveBeenCalled();
});
