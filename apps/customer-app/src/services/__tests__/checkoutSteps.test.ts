/** Counting checkouts: sent in the background, and never in the way. */
import NetInfo from '@react-native-community/netinfo';
import * as SecureStore from 'expo-secure-store';
import { getOrderClient } from '../api/client';
import { startCheckout } from '../checkoutSteps';

jest.mock('@react-native-community/netinfo', () => ({ __esModule: true, default: { fetch: jest.fn() } }));

const post = (getOrderClient() as unknown as { post: jest.Mock }).post;
const net = NetInfo.fetch as jest.Mock;
const token = SecureStore.getItemAsync as jest.Mock;
const sent = () => post.mock.calls.map(c => c[1]);
const settle = () => new Promise(r => setTimeout(r, 0));

beforeEach(() => {
  post.mockReset().mockResolvedValue({});
  net.mockReset().mockResolvedValue({ isConnected: true });
  token.mockReset().mockResolvedValue('jwt');
});

test('opened and ordered are each sent once, under one id', async () => {
  const checkout = startCheckout('box_ready');
  checkout.opened();
  checkout.opened();
  checkout.ordered({ currency: 'AED', totalCents: 6_500 });
  checkout.ordered({ currency: 'AED', totalCents: 6_500 });
  await settle();
  const id = sent()[0].checkout_id;
  expect(id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  expect(post.mock.calls.map(c => c[0])).toEqual(Array(2).fill('/v1/shipments/checkout-steps'));
  expect(sent()).toEqual([
    { checkout_id: id, screen: 'box_ready', step: 'opened' },
    { checkout_id: id, screen: 'box_ready', step: 'ordered', currency: 'AED', total_cents: 6_500 },
  ]);
});

test('every checkout has its own id', async () => {
  startCheckout('packing_order').opened();
  startCheckout('packing_order').opened();
  await settle();
  expect(sent()[0].checkout_id).not.toBe(sent()[1].checkout_id);
});

test.each([
  ['offline', () => net.mockResolvedValue({ isConnected: false })],
  ['in demo mode', () => token.mockResolvedValue(null)],
])('nothing is sent %s', async (_, arrange) => {
  arrange();
  startCheckout('parcel_booking').opened();
  await settle();
  expect(post).not.toHaveBeenCalled();
});

test('a refusal, as from a server without the route, is not thrown', async () => {
  post.mockRejectedValue(Object.assign(new Error('Not found'), { status: 404 }));
  expect(() => startCheckout('box_booking').opened()).not.toThrow();
  await settle();
  expect(post).toHaveBeenCalled();
});
