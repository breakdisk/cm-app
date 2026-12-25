import { getOrderClient } from '../client';
import { getPackingOffers, listBoxOrders, payWithCash, sendReady } from '../boxOrders';

jest.mock('../client', () => {
  const client = { get: jest.fn(), post: jest.fn() };
  return { getOrderClient: () => client };
});
const client = getOrderClient() as unknown as { get: jest.Mock; post: jest.Mock };

beforeEach(() => { client.get.mockReset(); client.post.mockReset(); });

test.each([404, 405])('an older server (%i) hides the feature', async (status) => {
  client.get.mockRejectedValue({ status });
  client.post.mockRejectedValue({ status });
  await expect(listBoxOrders()).resolves.toBeNull();
  await expect(getPackingOffers({ country_code: 'AE' })).resolves.toBeNull();
});

test('other failures and answers without the data are errors', async () => {
  client.get.mockRejectedValue({ status: 500 });
  await expect(listBoxOrders()).rejects.toMatchObject({ status: 500 });
  client.get.mockResolvedValue({ data: {} });
  await expect(listBoxOrders()).rejects.toThrow();
  client.post.mockResolvedValue({ data: {} });
  await expect(getPackingOffers({ country_code: 'AE' })).rejects.toThrow();
});

test('the offers are asked for the address', async () => {
  client.post.mockResolvedValue({ data: { partners: [] } });
  await expect(getPackingOffers({ country_code: 'AE', city: 'Dubai' })).resolves.toEqual([]);
  expect(client.post).toHaveBeenCalledWith('/v1/box-orders/packing-offers', { address: { country_code: 'AE', city: 'Dubai' } });
});

test('ready posts to the order', async () => {
  client.post.mockResolvedValue({ data: { id: 'o1' } });
  await sendReady('o1', { box_ids: ['b1'] } as never);
  expect(client.post).toHaveBeenCalledWith('/v1/box-orders/o1/ready', { box_ids: ['b1'] });
});

test('changing to cash names the shipment', async () => {
  client.post.mockResolvedValue({ data: { id: 'o1', boxes: [] } });
  await expect(payWithCash('o1', 's1')).resolves.toMatchObject({ id: 'o1' });
  expect(client.post).toHaveBeenCalledWith('/v1/box-orders/o1/pay-cash', { shipment_id: 's1' });
});

test('a change to cash answered without the order is an error', async () => {
  client.post.mockResolvedValue({ data: {} });
  await expect(payWithCash('o1', 's1')).rejects.toThrow();
});
