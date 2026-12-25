/** Ordering packing: the total sent is the total shown. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BoxOrderScreen } from '../BoxOrderScreen';
import { createBoxOrder, getPackingOffers } from '../../../services/api/boxOrders';
import { PARTNER, ORDER, refusal } from './fixtures';

const mockNav = { navigate: jest.fn(), replace: jest.fn(), goBack: jest.fn() };
jest.mock('@react-navigation/native', () => ({ useNavigation: () => mockNav }));
jest.mock('../../booking/BookingScreen', () => ({ CountryPickerRN: () => null }));
jest.mock('../../../services/api/boxOrders', () => ({
  ...jest.requireActual('../../../services/api/boxOrders'),
  getPackingOffers: jest.fn(), createBoxOrder: jest.fn(),
}));
jest.mock('../../../services/api/tenant', () => ({ getMyTenant: jest.fn(async () => ({ currency: 'AED' })) }));

jest.setTimeout(30_000);
const WAIT = { timeout: 3_000 };
const offers = getPackingOffers as jest.Mock;
const create = createBoxOrder as jest.Mock;

beforeEach(() => {
  jest.clearAllMocks();
  offers.mockReset().mockResolvedValue([PARTNER]);
  create.mockReset().mockResolvedValue(ORDER);
});

async function filled() {
  const ui = render(<BoxOrderScreen route={{ params: { prefill: {
    from_name: 'Ana', from_phone: '+971501234567', from_line: '12 Marina Walk', from_city: 'Dubai',
    from_zip: '00000', from_country: 'AE',
  } } }} />);
  fireEvent.press(await ui.findByRole('button', { name: 'Add one Jumbo box' }, WAIT));
  fireEvent.press(ui.getByRole('button', { name: 'Add one Jumbo box' }));
  fireEvent.press(ui.getByRole('button', { name: 'Add one Tape' }));
  return ui;
}
const order = (ui: ReturnType<typeof render>) => fireEvent.press(ui.getByRole('button', { name: 'Order packing' }));

test('the summary, and what is sent', async () => {
  const ui = await filled();
  expect(ui.getByText('AED 65.00')).toBeTruthy();
  expect(ui.getByText(/Shipping, paid later: from AED 600.00, price held until/)).toBeTruthy();
  expect(ui.getByRole('radio', { name: /Atlas. Packing from AED 35.00. Shipping from AED 300.00. Packing is taken off/ })).toBeTruthy();
  order(ui);
  await waitFor(() => expect(mockNav.replace).toHaveBeenCalledWith('BoxOrderDetail', { id: 'o1' }));
  expect(create.mock.calls[0][0]).toMatchObject({
    carrier_id: 'c1', origin_name: 'UAE', currency: 'AED', rate_version: 3, has_packing: true,
    boxes: [{ size_id: 'jumbo', count: 2 }], extras: [{ id: 'tape', qty: 1 }], visit_on: null,
    address: { line1: '12 Marina Walk', city: 'Dubai', province: 'Dubai', postal_code: '00000', country_code: 'AE' },
    customer_name: 'Ana', customer_phone: '+971501234567', expected_total_cents: 6_500,
    idempotency_key: expect.any(String),
  });
});

test('a retry keeps its key; a changed price is read again and is a new order', async () => {
  create.mockRejectedValueOnce(new Error('Network Error')).mockRejectedValueOnce(refusal('PRICE_CHANGED'));
  const ui = await filled();
  order(ui);
  await ui.findByText('Network Error');
  order(ui);
  await ui.findByText(/Prices have changed/);
  expect(create.mock.calls[1][0].idempotency_key).toBe(create.mock.calls[0][0].idempotency_key);
  offers.mockResolvedValue([{ ...PARTNER, rate_version: 4, delivery_fee_cents: 2_000 }]);
  expect(await ui.findByText('AED 75.00', {}, WAIT)).toBeTruthy();
  order(ui);
  await waitFor(() => expect(create).toHaveBeenCalledTimes(3));
  expect(create.mock.calls[2][0]).toMatchObject({ rate_version: 4, expected_total_cents: 7_500 });
  expect(create.mock.calls[2][0].idempotency_key).not.toBe(create.mock.calls[0][0].idempotency_key);
});

test('no partner for the address says so, and nothing can be ordered', async () => {
  offers.mockResolvedValue([]);
  const ui = render(<BoxOrderScreen />);
  expect(await ui.findByText(/No partner brings packing/, {}, WAIT)).toBeTruthy();
  expect(ui.getByRole('button', { name: 'Order packing' }).props.accessibilityState).toMatchObject({ disabled: true });
});

test('at most 50 of one extra, and no delivery row when delivery is free', async () => {
  offers.mockResolvedValue([{ ...PARTNER, delivery_fee_cents: 0 }]);
  const ui = await filled();
  expect(ui.queryByText('Packing delivery')).toBeNull();
  const add = () => ui.getByRole('button', { name: 'Add one Tape' });
  for (let i = 1; i < 50; i++) fireEvent.press(add());
  expect(ui.getByLabelText('50 of Tape')).toBeTruthy();
  expect(add().props.accessibilityState).toMatchObject({ disabled: true });
});

const withRefund = (refund_cents: number | undefined, taken_off_shipping = false) => offers.mockResolvedValue([{
  ...PARTNER, taken_off_shipping, sizes: [{ ...PARTNER.sizes[0], refund_cents }],
}]);

test('a part refund is said on the partner, the size and the total', async () => {
  withRefund(1_000);
  const ui = await filled();
  expect(ui.getByText('Part of the packing is refunded at pickup')).toBeTruthy();
  expect(ui.getByRole('radio', { name: /Part of the packing is refunded at pickup/ })).toBeTruthy();
  expect(ui.getByText(/· AED 25.00 · AED 10.00 back at pickup/)).toBeTruthy();
  expect(ui.getByText('AED 20.00 of this comes off what you pay when we collect the boxes.')).toBeTruthy();
});

test.each([0, undefined])('a refund of %s says nothing', async (refund) => {
  withRefund(refund);
  const ui = await filled();
  expect(ui.getByText('Packing is separate from the shipping price')).toBeTruthy();
  expect(ui.queryByText(/back at pickup|refunded at pickup|comes off what you pay/)).toBeNull();
});

test('taken off the shipping price is worded as before', async () => {
  withRefund(0, true);
  const ui = await filled();
  expect(ui.getByText('Packing is taken off the shipping price')).toBeTruthy();
  expect(ui.getByText('What you pay for packing is taken off when you ship.')).toBeTruthy();
  expect(ui.queryByText(/back at pickup|refunded at pickup|comes off what you pay/)).toBeNull();
});
