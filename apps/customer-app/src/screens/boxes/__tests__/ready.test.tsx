/** "My box is ready": the live price, the booking, and each refusal. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BoxReadyScreen } from '../BoxReadyScreen';
import { getBoxOrder, priceReady, sendReady } from '../../../services/api/boxOrders';
import { dayKey } from '../../../utils/localDate';
import { passportOnFile, uploadPassport } from '../../../services/passport';
import { getMyPoints } from '../../../services/api/points';
import { startCheckout } from '../../../services/checkoutSteps';
import { ORDER, refusal } from './fixtures';

const mockNav = { navigate: jest.fn(), goBack: jest.fn() };
let mockConnected = true;
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: mockConnected }) }));
jest.mock('expo-image-picker', () => ({
  launchImageLibraryAsync: jest.fn(async () => ({ canceled: false, assets: [{ uri: 'file:///cache/p.jpg' }] })),
  requestMediaLibraryPermissionsAsync: jest.fn(async () => ({ granted: true })),
}));
jest.mock('../../../services/api/auth', () => ({ getStoredToken: jest.fn(async () => 'jwt') }));
jest.mock('../../../services/passport', () => ({
  ...jest.requireActual('../../../services/passport'),
  passportOnFile: jest.fn(), uploadPassport: jest.fn(async () => {}), discardPhoto: jest.fn(),
}));
jest.mock('../../../services/api/points', () => ({
  ...jest.requireActual('../../../services/api/points'), getMyPoints: jest.fn(),
}));
const mockCheckout = { opened: jest.fn(), ordered: jest.fn() };
jest.mock('../../../services/checkoutSteps', () => ({ startCheckout: jest.fn(() => mockCheckout) }));
jest.mock('@react-navigation/native', () => ({ useNavigation: () => mockNav }));
jest.mock('../../../components/AwbQRCode', () => ({ AwbQRCode: () => null }));
jest.mock('../../../components/DeliveryPinCard', () => ({ DeliveryPinCard: () => null }));
jest.mock('../../../services/api/boxOrders', () => ({
  ...jest.requireActual('../../../services/api/boxOrders'),
  getBoxOrder: jest.fn(), priceReady: jest.fn(), sendReady: jest.fn(),
}));
jest.mock('../../../services/api/addresses', () => ({ lookupByCity: jest.fn(async () => []) }));

jest.setTimeout(30_000);
const WAIT = { timeout: 3_000 };
const read = getBoxOrder as jest.Mock;
const ask = priceReady as jest.Mock;
const send = sendReady as jest.Mock;
const PRICE = {
  amount_cents: 57_250, currency: 'AED', gross_cents: 60_000, tier_discount_cents: 0, points_discount_cents: 0,
  points_spent: 0, price_held: true, transit_days: '30–45',
  rows: [{ label: 'Sea freight', note: '', amount_cents: 60_000 }, { label: 'Packing already paid', note: '', amount_cents: -2_750 }],
};
const SENT = { ...ORDER, boxes: ORDER.boxes.map((b) => ({ ...b, shipment_id: `s-${b.id}`, tracking_number: `AWB-${b.id}` })) };

beforeEach(() => {
  jest.clearAllMocks();
  mockConnected = true;
  (passportOnFile as jest.Mock).mockReset().mockResolvedValue({ status: 'approved' });
  (getMyPoints as jest.Mock).mockReset().mockResolvedValue({ enabled: true, balance: 500 });
  read.mockReset().mockResolvedValue(ORDER);
  ask.mockReset().mockResolvedValue(PRICE);
  send.mockReset().mockResolvedValue(undefined);
});

async function filled() {
  const ui = render(<BoxReadyScreen route={{ params: { id: 'o1' } }} />);
  const type = (label: string, value: string) => fireEvent.changeText(ui.getByLabelText(label), value);
  await ui.findByLabelText('Box 1 weight (kg)');
  type('Box 1 weight (kg)', '20');
  type('Box 2 weight (kg)', '25,5');
  type("Receiver's full name", 'Ben');
  type("Receiver's phone number", '+639171234567');
  type("Receiver's street address", '45 Rizal Street');
  type("Receiver's city", 'Cebu');
  type("Receiver's ZIP", '6000');
  type('Declared Value (PHP) — for Customs', '15000');
  return ui;
}
const confirm = async (ui: ReturnType<typeof render>, total = 'AED 572.50') =>
  fireEvent.press(await ui.findByRole('button', { name: `Confirm · ${total}` }, WAIT));

test('all open boxes by default, the minus row, and the tracking numbers after', async () => {
  read.mockResolvedValueOnce(ORDER).mockResolvedValue(SENT);
  const ui = await filled();
  expect(await ui.findByText('−AED 27.50', {}, WAIT)).toBeTruthy();
  await confirm(ui);
  expect(await ui.findByText('AWB-b1')).toBeTruthy();
  expect(ui.getByText('AWB-b2')).toBeTruthy();
  expect(ui.getByText('AED 572.50')).toBeTruthy();
  const body = send.mock.calls[0][1];
  expect(body).toMatchObject({
    box_ids: ['b1', 'b2'], freight_mode: 'sea', visit_on: dayKey(new Date()), weights_grams: [20_000, 25_500],
    recipient_name: 'Ben', recipient_phone: '+639171234567', description: 'Balikbayan Box',
    destination: { line1: '45 Rizal Street', city: 'Cebu', province: 'Cebu', postal_code: '6000', country_code: 'PH' },
    declared_value_cents: 1_500_000, expected_fee_cents: 57_250,
  });
  expect(body).not.toHaveProperty('pickup_address');
});

test('one box can be left, and the pickup address changed', async () => {
  const ui = await filled();
  fireEvent.press(ui.getByRole('checkbox', { name: 'Box 2, Jumbo' }));
  fireEvent.press(ui.getByRole('button', { name: 'Change pickup address' }));
  fireEvent.changeText(ui.getByLabelText('Pickup street'), '9 New Street');
  await confirm(ui);
  await waitFor(() => expect(send).toHaveBeenCalled());
  expect(send.mock.calls[0][1]).toMatchObject({
    box_ids: ['b1'], weights_grams: [20_000],
    pickup_address: { line1: '9 New Street', city: 'Dubai', country_code: 'AE' },
  });
});

test('a changed price is shown, and only a second tap accepts it', async () => {
  send.mockRejectedValueOnce(refusal('PRICE_CHANGED', { price: { ...PRICE, amount_cents: 60_000 } }));
  const ui = await filled();
  await confirm(ui);
  expect(await ui.findByText(/changed from AED 572.50 to AED 600.00/)).toBeTruthy();
  expect(send).toHaveBeenCalledTimes(1);
  await confirm(ui, 'AED 600.00');
  await waitFor(() => expect(send).toHaveBeenCalledTimes(2));
  expect(send.mock.calls[1][1].expected_fee_cents).toBe(60_000);
  expect(send.mock.calls[1][1].idempotency_key).not.toBe(send.mock.calls[0][1].idempotency_key);
});

test('a lost answer is retried with the same key', async () => {
  send.mockRejectedValueOnce(new Error('Network Error'));
  const ui = await filled();
  await confirm(ui);
  await ui.findByText('Network Error');
  await confirm(ui);
  await waitFor(() => expect(send).toHaveBeenCalledTimes(2));
  expect(send.mock.calls[1][1].idempotency_key).toBe(send.mock.calls[0][1].idempotency_key);
});

test.each([
  ['PARTNER_UNAVAILABLE', /can't take the shipment now/, 1],
  ['BOX_ALREADY_SENT', /already been sent/, 2],
  ['NOT_READY', /has not been delivered yet/, 2],
])('%s is said plainly', async (code, words, reads) => {
  send.mockRejectedValue(refusal(code));
  const ui = await filled();
  await confirm(ui);
  expect(await ui.findByText(words)).toBeTruthy();
  await waitFor(() => expect(read).toHaveBeenCalledTimes(reads));
});

test('a price that cannot be had says why, and confirming waits', async () => {
  ask.mockRejectedValue(refusal('PARTNER_UNAVAILABLE'));
  const ui = await filled();
  expect(await ui.findByText(/can't take the shipment now/, {}, WAIT)).toBeTruthy();
  expect(ui.getByRole('button', { name: 'Confirm' }).props.accessibilityState).toMatchObject({ disabled: true });
});

test('without a passport on file, confirming waits for one to be sent', async () => {
  (passportOnFile as jest.Mock).mockResolvedValue(null);
  const ui = await filled();
  expect(await ui.findByText('Add your passport to confirm.')).toBeTruthy();
  const button = await ui.findByRole('button', { name: 'Confirm · AED 572.50' }, WAIT);
  expect(button.props.accessibilityState).toMatchObject({ disabled: true });
  fireEvent.changeText(ui.getByPlaceholderText('e.g. P1234567A'), 'P1234567A');
  fireEvent.press(ui.getByText('Gallery'));
  fireEvent.press(await ui.findByText('Send passport'));
  expect(await ui.findByText('Passport on file')).toBeTruthy();
  expect(uploadPassport).toHaveBeenCalledWith('file:///cache/p.jpg', 'P1234567A');
  await confirm(ui);
  await waitFor(() => expect(send).toHaveBeenCalled());
});

test('offline, a photo is not promised to be sent later', async () => {
  mockConnected = false;
  const ui = await filled();
  fireEvent.changeText(ui.getByPlaceholderText('e.g. P1234567A'), 'P1234567A');
  fireEvent.press(ui.getByText('Gallery'));
  expect(await ui.findByText("You're offline. Connect to send your passport.")).toBeTruthy();
  expect(ui.getByText('Connect to the internet to send your passport.')).toBeTruthy();
});

test('points can be used on a peso order, on the price and the booking', async () => {
  read.mockResolvedValue({ ...ORDER, currency: 'PHP' });
  ask.mockResolvedValue({ ...PRICE, currency: 'PHP' });
  const ui = await filled();
  fireEvent(await ui.findByRole('switch', { name: 'Use loyalty points' }), 'valueChange', true);
  await waitFor(() => expect(ask.mock.calls[ask.mock.calls.length - 1]?.[1].redeem_points).toBe(true), WAIT);
  await confirm(ui, '₱572.50');
  await waitFor(() => expect(send).toHaveBeenCalled());
  expect(send.mock.calls[0][1].redeem_points).toBe(true);
});

test('dirham points are offered where the server values them', async () => {
  (getMyPoints as jest.Mock).mockResolvedValue({
    enabled: true, balance: 500, cents_per_point: { AED: 1 }, min_to_redeem: 100,
  });
  const ui = await filled();
  expect(await ui.findByText('Use 500 points · up to AED 5.00 off', {}, WAIT)).toBeTruthy();
});

test('the checkout is counted, and ordered only once the server takes it', async () => {
  send.mockRejectedValueOnce(new Error('Network Error'));
  const ui = await filled();
  expect(startCheckout).toHaveBeenCalledWith('box_ready');
  expect(mockCheckout.opened).toHaveBeenCalled();
  await confirm(ui);
  await ui.findByText('Network Error');
  expect(mockCheckout.ordered).not.toHaveBeenCalled();
  await confirm(ui);
  await ui.findByText('Booking Confirmed!');
  expect(mockCheckout.ordered.mock.calls).toEqual([[{ currency: 'AED', totalCents: 57_250 }]]);
});

test('no points toggle on a dirham order without a value for dirhams', async () => {
  const ui = await filled();
  await ui.findByRole('button', { name: 'Confirm · AED 572.50' }, WAIT);
  expect(ui.queryByRole('switch', { name: 'Use loyalty points' })).toBeNull();
});

test('a packing refund reads as money off', async () => {
  ask.mockResolvedValue({ ...PRICE, rows: [PRICE.rows[0], { label: 'Packing refund', note: '', amount_cents: -2_750 }] });
  const ui = await filled();
  expect(await ui.findByText('Packing refund', {}, WAIT)).toBeTruthy();
  expect(ui.getByText('−AED 27.50')).toBeTruthy();
});
