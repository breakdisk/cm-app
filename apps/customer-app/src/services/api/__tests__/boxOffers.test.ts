import { getBoxOffers, type BoxOfferRequest } from '../boxOffers';

const mockPost = jest.fn();
jest.mock('../client', () => ({ getOrderClient: () => ({ post: mockPost }) }));

const request = {} as BoxOfferRequest;

test.each([404, 405])('an older server (%i) means no partner rates', async status => {
  mockPost.mockRejectedValueOnce({ status });
  await expect(getBoxOffers(request)).resolves.toEqual({ has_rates: false, offers: [], reason: null });
});

test('any other failure is thrown, as is an answer that is not one', async () => {
  mockPost.mockRejectedValueOnce({ status: 503 });
  await expect(getBoxOffers(request)).rejects.toEqual({ status: 503 });
  mockPost.mockResolvedValueOnce({ data: {} });
  await expect(getBoxOffers(request)).rejects.toThrow();
});

test('asks order-intake and returns its answer', async () => {
  const data = { has_rates: true, offers: [], reason: 'size' };
  mockPost.mockResolvedValueOnce({ data });
  await expect(getBoxOffers(request)).resolves.toBe(data);
  expect(mockPost).toHaveBeenLastCalledWith('/v1/shipments/box-offers', request);
});
