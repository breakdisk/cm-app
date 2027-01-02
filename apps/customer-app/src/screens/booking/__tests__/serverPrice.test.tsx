/** The booking screen shows and books only the server's price. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BookingScreen } from '../BookingScreen';
import { createShipment } from '../../../services/api/shipments';
import { getPrice, type Price } from '../../../services/api/price';
import { getMyPoints } from '../../../services/api/points';
import { savePendingShipment } from '../../../db/sync';
import { PARCEL_PREFILL, next } from './flow';

let mockConnected = true;
jest.mock('@react-navigation/native', () => ({ useNavigation: () => ({ navigate: jest.fn(), goBack: jest.fn() }) }));
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: mockConnected }) }));
jest.mock('expo-location', () => ({ Accuracy: { High: 4 } }));
jest.mock('expo-image-picker', () => ({}));
jest.mock('../../../components/AwbQRCode', () => ({ AwbQRCode: () => null }));
jest.mock('../../../components/DeliveryPinCard', () => ({ DeliveryPinCard: () => null }));
jest.mock('../../../components/Toast', () => ({ __esModule: true, default: () => null }));
jest.mock('../../../services/api/shipments', () => ({ createShipment: jest.fn(), getShipmentQuote: jest.fn() }));
jest.mock('../../../services/api/price', () => ({
  ...jest.requireActual('../../../services/api/price'),
  getPrice: jest.fn(),
}));
jest.mock('../../../services/api/points', () => ({
  ...jest.requireActual('../../../services/api/points'), getMyPoints: jest.fn(),
}));
jest.mock('../../../services/api/addresses', () => ({ lookupByCity: jest.fn(), lookupByPostalCode: jest.fn() }));
jest.mock('../../../services/api/tenant', () => ({ getMyTenant: jest.fn(async () => ({ currency: null })) }));
jest.mock('../../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => 'jwt'),
  getStoredCustomerId: jest.fn(async () => 'c1'),
}));
jest.mock('../../../services/signOut', () => ({ signOut: jest.fn() }));
jest.mock('../../../db/sync', () => ({ savePendingShipment: jest.fn(async () => 'pending-1') }));

// The first test also loads the whole screen: over 5 s on a cold CI machine.
jest.setTimeout(20_000);

const price = (amount: number, extra: Partial<Price> = {}): Price => ({
  amount_cents: amount, currency: 'PHP', gross_cents: amount, rows: [{ label: 'Parcel', note: '', amount_cents: amount }],
  tier_discount_cents: 0, points_discount_cents: 0, points_spent: 0, ...extra,
});
const POINTS = { enabled: true, balance: 300, earned_total: 300, tier: 'Silver', percent: 5, next_tier: null };
const priceMock = getPrice as jest.Mock;
const createMock = createShipment as jest.Mock;

function review(prefill: object = PARCEL_PREFILL) {
  const ui = render(<BookingScreen route={{ params: { prefill } }} />);
  next(ui);
  next(ui);
  fireEvent.press(ui.getByText('Review →'));
  return ui;
}

beforeEach(() => {
  jest.clearAllMocks();
  mockConnected = true;
  priceMock.mockReset().mockResolvedValue(price(12_345));
  createMock.mockReset().mockResolvedValue({ id: 's1', awb: 'LS-1' });
  (getMyPoints as jest.Mock).mockResolvedValue(POINTS);
});

test('shows the server rows, discounts and total, and books with them', async () => {
  priceMock.mockResolvedValue(price(10_000, {
    gross_cents: 12_000, rows: [{ label: 'Extra weight', note: '', amount_cents: 12_000 }],
    tier_discount_cents: 600, points_discount_cents: 1_400,
  }));
  const ui = review();
  expect(await ui.findByText('₱100.00')).toBeTruthy();
  expect(ui.getByText('₱120.00')).toBeTruthy();
  expect(ui.getByText('−₱6.00')).toBeTruthy();
  expect(ui.getByText('−₱14.00')).toBeTruthy();
  expect(ui.queryByText(/You'll earn/)).toBeNull();
  fireEvent.press(ui.getByText('Confirm Booking'));
  await waitFor(() => expect(createMock).toHaveBeenCalled());
  expect(createMock.mock.calls[0][0]).toMatchObject({ expected_fee_cents: 10_000, redeem_points: false, fragile: false });
});

test('the points switch asks the server again and is sent with the booking', async () => {
  const ui = review();
  await ui.findByText('Use 300 points · up to ₱30.00 off');
  priceMock.mockResolvedValue(price(9_000, { points_discount_cents: 3_000 }));
  fireEvent(ui.getByLabelText('Use loyalty points'), 'valueChange', true);
  await ui.findByText('−₱30.00');
  expect(priceMock.mock.calls[priceMock.mock.calls.length - 1][0].redeem_points).toBe(true);
  fireEvent.press(ui.getByText('Confirm Booking'));
  await waitFor(() => expect(createMock).toHaveBeenCalled());
  expect(createMock.mock.calls[0][0]).toMatchObject({ expected_fee_cents: 9_000, redeem_points: true });
});

test('without a price there is nothing to book, until trying again gets one', async () => {
  priceMock.mockRejectedValueOnce(new Error('down'));
  const ui = review();
  await ui.findByText("We couldn't check the price.");
  fireEvent.press(ui.getByText('Confirm Booking'));
  expect(createMock).not.toHaveBeenCalled();
  fireEvent.press(ui.getByText('Try again'));
  expect((await ui.findAllByText('₱123.45')).length).toBeGreaterThan(0);
});

test('an answer to an earlier form is ignored', async () => {
  let late!: (p: Price) => void;
  priceMock.mockImplementationOnce(() => new Promise<Price>(resolve => { late = resolve; }))
    .mockResolvedValue(price(22_200));
  const ui = review();
  await waitFor(() => expect(priceMock).toHaveBeenCalledTimes(1));
  fireEvent.press(ui.getByText('← Back'));
  fireEvent.changeText(ui.getByPlaceholderText('e.g. 1.5'), '3');
  fireEvent.press(ui.getByText('Review →'));
  await ui.findAllByText('₱222.00');
  late(price(11_100));
  await new Promise(r => setTimeout(r, 50));
  expect(ui.queryByText('₱111.00')).toBeNull();
});

test('says when discounts are not available', async () => {
  priceMock.mockResolvedValue(price(12_345, { discounts_unavailable: true }));
  const ui = review();
  expect(await ui.findByText('Discounts are not available right now.')).toBeTruthy();
});

test('a higher price is booked only after the customer confirms, as a new attempt', async () => {
  createMock.mockRejectedValueOnce({
    status: 409, data: { error: { code: 'PRICE_CHANGED' }, price: price(15_000) },
  });
  const ui = review();
  await ui.findAllByText('₱123.45');
  fireEvent.press(ui.getByText('Confirm Booking'));
  await ui.findByText('The price changed from ₱123.45 to ₱150.00. Nothing is booked yet.');
  expect(createMock).toHaveBeenCalledTimes(1);
  fireEvent.press(ui.getByText('Book for ₱150.00'));
  await ui.findByText('Booking Confirmed!');
  const [first, second] = createMock.mock.calls.map(c => c[0]);
  expect(second.expected_fee_cents).toBe(15_000);
  expect(second.idempotency_key).not.toBe(first.idempotency_key);
});

test('a lost answer is retried with the same key, an edited booking with a new one', async () => {
  createMock.mockRejectedValue(new Error('Network Error'));
  const ui = review();
  await ui.findAllByText('₱123.45');
  for (let i = 0; i < 2; i++) {
    fireEvent.press(ui.getByText('Confirm Booking'));
    await waitFor(() => expect(createMock).toHaveBeenCalledTimes(i + 1));
    await ui.findByText('Confirm Booking');
  }
  fireEvent.press(ui.getByText('← Back'));
  fireEvent.changeText(ui.getByPlaceholderText('e.g. 1.5'), '3');
  fireEvent.press(ui.getByText('Review →'));
  await ui.findAllByText('₱123.45');
  fireEvent.press(ui.getByText('Confirm Booking'));
  await waitFor(() => expect(createMock).toHaveBeenCalledTimes(3));
  const [a, b, c] = createMock.mock.calls.map(x => x[0].idempotency_key);
  expect(b).toBe(a);
  expect(c).not.toBe(a);
});

test('offline it says the price was not checked and queues the full price', async () => {
  mockConnected = false;
  const ui = review();
  await ui.findByText('The price could not be checked while you are offline.');
  expect(ui.getByText('₱105.00')).toBeTruthy(); // 2 kg: 85 + two half kilos
  fireEvent.press(ui.getByText('Confirm Booking'));
  await waitFor(() => expect(savePendingShipment).toHaveBeenCalled());
  expect((savePendingShipment as jest.Mock).mock.calls[0][2]).toMatchObject({ expected_fee_cents: 10_500, redeem_points: false });
  expect(priceMock).not.toHaveBeenCalled();
});
