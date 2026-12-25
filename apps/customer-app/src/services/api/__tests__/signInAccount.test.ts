/** The customer app keeps no sign-in of an account that is not a customer's. */
import * as SecureStore from 'expo-secure-store';
import { NotACustomerError, verifyOTP } from '../auth';

const mockPost = jest.fn();
jest.mock('expo-secure-store', () => ({ setItemAsync: jest.fn(async () => {}), getItemAsync: jest.fn(), deleteItemAsync: jest.fn() }));
jest.mock('../client', () => ({ getIdentityClient: () => ({ post: mockPost }), noteSignOut: jest.fn() }));

const jwt = (claims: object) => `h.${Buffer.from(JSON.stringify(claims)).toString('base64url')}.s`;
const answer = (access_token: string) =>
  mockPost.mockResolvedValue({ data: { data: { access_token, refresh_token: 'r', driver_id: 'u1' } } });

beforeEach(() => jest.clearAllMocks());

test.each([[['driver']], [['hub_scanner']]])('an account of %j is refused and nothing is stored', async (roles) => {
  answer(jwt({ roles }));
  await expect(verifyOTP('+971500000001', '000000', 'acme')).rejects.toBeInstanceOf(NotACustomerError);
  expect(SecureStore.setItemAsync).not.toHaveBeenCalled();
});

test.each([
  ['a customer', jwt({ roles: ['customer'], name: 'José ü?>' })],
  ['a customer who also drives', jwt({ roles: ['driver', 'customer'] })],
  ['a token without roles', jwt({ sub: 'x' })],
  ['a token it cannot read', 'opaque'],
])('%s signs in', async (_, token) => {
  answer(token);
  await expect(verifyOTP('+971500000001', '000000', 'acme')).resolves.toMatchObject({ token, customerId: 'u1' });
  expect(SecureStore.setItemAsync).toHaveBeenCalledWith('auth_token', token);
});
