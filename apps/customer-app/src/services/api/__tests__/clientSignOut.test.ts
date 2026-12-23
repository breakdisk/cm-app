/** A request belongs to the sign-in it was made in, retries included. */
import * as SecureStore from 'expo-secure-store';

let mockRequest: (config: any) => Promise<any>;
let mockFailed: (error: any) => Promise<any>;
const mockSend = jest.fn();
jest.mock('axios', () => ({
  __esModule: true,
  default: {
    create: () => Object.assign((config: any) => mockSend(config), {
      interceptors: {
        request: { use: (ok: any) => { mockRequest = ok; } },
        response: { use: (_: any, bad: any) => { mockFailed = bad; } },
      },
    }),
  },
}));
jest.mock('expo-secure-store', () => ({ getItemAsync: jest.fn(), deleteItemAsync: jest.fn(async () => {}) }));

import { ApiError, createApiClient, noteSignOut, signOutsSoFar } from '../client';
import { logout } from '../auth';

const token = SecureStore.getItemAsync as jest.Mock;
beforeEach(() => { jest.clearAllMocks(); createApiClient('http://x'); });

test('a retry in the same sign-in goes out', async () => {
  token.mockResolvedValue('A');
  const config = await mockRequest({ headers: {} });
  expect((await mockRequest(config)).headers.Authorization).toBe('Bearer A');
});

test('a retry after a sign-out is refused, not sent as the next customer', async () => {
  token.mockResolvedValue('A');
  const config = await mockRequest({ headers: {} });
  noteSignOut();
  token.mockResolvedValue('B');
  await expect(mockRequest(config)).rejects.toThrow('Signed out');
});

test('a sign-out while the token is read refuses the request', async () => {
  token.mockImplementation(async () => { noteSignOut(); return 'B'; });
  await expect(mockRequest({ headers: {} })).rejects.toThrow('Signed out');
});

test('a refused request is not retried', async () => {
  await expect(mockFailed(new ApiError(0, 'Signed out'))).rejects.toThrow('Signed out');
  expect(mockSend).not.toHaveBeenCalled();
});

test('a new request after a sign-out works', async () => {
  noteSignOut();
  token.mockResolvedValue('B');
  expect((await mockRequest({ headers: {} })).headers.Authorization).toBe('Bearer B');
});

test('work started while signing out is over once the sign-out is done', async () => {
  token.mockResolvedValue(null);
  let during = -1;
  (SecureStore.deleteItemAsync as jest.Mock).mockImplementation(async () => { during = signOutsSoFar(); });
  await logout();
  expect(during).toBeGreaterThan(0);
  expect(signOutsSoFar()).toBeGreaterThan(during);
});
