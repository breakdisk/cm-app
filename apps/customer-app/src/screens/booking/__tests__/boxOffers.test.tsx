/** A box is booked with the partner the customer chose, at that partner's price. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BookingScreen } from '../BookingScreen';
import { createShipment } from '../../../services/api/shipments';
import { getPrice } from '../../../services/api/price';
import { getBoxOffers, type BoxOffer, type BoxOffers } from '../../../services/api/boxOffers';
import { lookupByCity } from '../../../services/api/addresses';
import { savePendingShipment } from '../../../db/sync';
import { BOX_PREFILL, next, typeDeclaredValue } from './flow';

let mockConnected = true;
jest.mock('@react-navigation/native', () => ({ useNavigation: () => ({ navigate: jest.fn(), goBack: jest.fn() }) }));
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: mockConnected }) }));
jest.mock('expo-location', () => ({ Accuracy: { High: 4 } }));
jest.mock('expo-image-picker', () => ({
  launchImageLibraryAsync: jest.fn(async () => ({ canceled: false, assets: [{ uri: 'file:///cache/p.jpg' }] })),
  requestMediaLibraryPermissionsAsync: jest.fn(async () => ({ granted: true })),
}));
jest.mock('../../../components/AwbQRCode', () => ({ AwbQRCode: () => null }));
jest.mock('../../../components/DeliveryPinCard', () => ({ DeliveryPinCard: () => null }));
jest.mock('../../../components/Toast', () => ({
  __esModule: true,
  default: ({ message, visible }: { message: string; visible: boolean }) => {
    const { Text } = require('react-native');
    return visible ? <Text>{message}</Text> : null;
  },
}));
jest.mock('../../../services/api/shipments', () => ({ createShipment: jest.fn(), getShipmentQuote: jest.fn() }));
jest.mock('../../../services/api/price', () => ({
  ...jest.requireActual('../../../services/api/price'),
  getPrice: jest.fn(),
}));
jest.mock('../../../services/api/boxOffers', () => ({ getBoxOffers: jest.fn() }));
jest.mock('../../../services/api/addresses', () => ({ lookupByCity: jest.fn(), lookupByPostalCode: jest.fn() }));
jest.mock('../../../services/api/tenant', () => ({ getMyTenant: jest.fn(async () => ({ currency: null })) }));
jest.mock('../../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => 'jwt'),
  getStoredCustomerId: jest.fn(async () => 'c1'),
}));
jest.mock('../../../services/signOut', () => ({ signOut: jest.fn() }));
jest.mock('../../../db/sync', () => ({ savePendingShipment: jest.fn(async () => 'pending-1') }));
jest.mock('../../../services/passport', () => ({
  ...jest.requireActual('../../../services/passport'),
  passportOnFile: jest.fn(async () => ({ status: 'approved' })),
}));

jest.setTimeout(30_000);
const WAIT = { timeout: 3_000 };

const offer = (id: string, name: string, cents: number, extra: Partial<BoxOffer> = {}): BoxOffer => ({
  carrier_id: id, carrier_name: name, origin_name: 'UAE', rate_version: 1, currency: 'PHP',
  transit_days: '18–28', total_cents: cents, rows: [], ...extra,
});
const ATLAS = offer('a', 'Atlas', 50_000);
const BORA = offer('b', 'Bora', 60_000);
const answer = (offers: BoxOffer[], reason: BoxOffers['reason'] = null): BoxOffers => ({ has_rates: true, offers, reason });

const offersMock = getBoxOffers as jest.Mock;
const priceMock = getPrice as jest.Mock;
const createMock = createShipment as jest.Mock;
const sent = () => createMock.mock.calls[0][0];
const priceAsked = () => priceMock.mock.calls[priceMock.mock.calls.length - 1][0];

beforeEach(() => {
  jest.clearAllMocks();
  mockConnected = true;
  offersMock.mockReset().mockResolvedValue(answer([ATLAS]));
  priceMock.mockReset().mockImplementation(async (r: { partner?: { carrier_id: string } }) => ({
    amount_cents: r.partner?.carrier_id === 'b' ? 60_000 : r.partner ? 50_000 : 10_500,
    currency: 'PHP', gross_cents: 0, rows: [], tier_discount_cents: 0, points_discount_cents: 0, points_spent: 0,
  }));
  createMock.mockReset().mockResolvedValue({ id: 's1', awb: 'LS-1' });
});

function boxStep(prefill: object = BOX_PREFILL) {
  const ui = render(<BookingScreen route={{ params: { prefill } }} />);
  next(ui);
  next(ui);
  typeDeclaredValue(ui, '15000');
  return ui;
}
type UI = ReturnType<typeof boxStep>;

async function toReview(ui: UI) {
  next(ui);
  await ui.findByText('Passport on file · approved');
  fireEvent.press(ui.getByText('Review →'));
}

async function book(ui: UI) {
  await ui.findByText('Total', {}, WAIT);
  fireEvent.press(ui.getByText('Book Balikbayan Box'));
  await waitFor(() => expect(createMock).toHaveBeenCalled());
}

/** Next does nothing: the screen stays on the box step. */
function expectHeld(ui: UI) {
  next(ui);
  expect(ui.getByText('Box Details')).toBeTruthy();
}

test('a single offer is chosen, and goes with the price and the booking', async () => {
  const ui = boxStep({ ...BOX_PREFILL, length_cm: 61.4, width_cm: 61, height_cm: 60.2 });
  expectHeld(ui);
  expect(ui.getByText('Checking partner prices…')).toBeTruthy();
  const row = await ui.findByRole('radio', { name: /Atlas/ }, WAIT);
  expect(row.props.accessibilityState).toMatchObject({ checked: true });
  expect(offersMock.mock.calls[0][0]).toMatchObject({
    origin: { country_code: 'AE', city: 'Dubai' },
    destination: { country_code: 'PH', city: 'Cebu', province: 'Cebu' },
    pieces: [{ weight_grams: 20_000, length_cm: 62, width_cm: 61, height_cm: 61 }],
    freight_mode: 'sea',
  });
  await toReview(ui);
  await ui.findByText('Atlas · UAE');
  expect(ui.getByText('Sea Freight')).toBeTruthy();
  expect(ui.queryByText(/30–45 days/)).toBeNull();
  await book(ui);
  const partner = { carrier_id: 'a', origin_name: 'UAE', currency: 'PHP' };
  expect(priceAsked()).toMatchObject({ partner, pieces: [{ length_cm: 62 }] });
  expect(sent()).toMatchObject({ partner, expected_fee_cents: 50_000, pieces: [{ length_cm: 62, height_cm: 61 }] });
});

test('several offers wait for a choice, and the choice is sent', async () => {
  offersMock.mockResolvedValue(answer([ATLAS, BORA]));
  const ui = boxStep();
  const bora = await ui.findByRole('radio', { name: /Bora/ }, WAIT);
  expect(ui.getByRole('radio', { name: /Atlas/ }).props.accessibilityState).toMatchObject({ checked: false });
  expectHeld(ui);
  expect(priceMock).not.toHaveBeenCalled();
  fireEvent.press(bora);
  await toReview(ui);
  await book(ui);
  expect(sent()).toMatchObject({ partner: { carrier_id: 'b' }, expected_fee_cents: 60_000 });
});

test.each([
  ['needs_size', /Add the length, width and height of every box/],
  ['too_big', /too big or too heavy/],
  ['route', /No partner ships from your pickup city/],
  ['zone', /We could not match the receiver's area/],
  ['size', /No partner has a price for this box size/],
  ['currency', /not set up in your currency/],
] as const)('says what to do for %s, and holds Next', async (reason, text) => {
  offersMock.mockResolvedValue(answer([], reason));
  const ui = boxStep();
  await ui.findByText(text, {}, WAIT);
  expectHeld(ui);
  expect(priceMock).not.toHaveBeenCalled();
});

test('the province is asked when the area is not matched, and sent', async () => {
  offersMock.mockImplementation(async r =>
    r.destination.province === 'Negros' ? answer([ATLAS]) : answer([], 'zone'));
  const ui = boxStep();
  fireEvent.changeText(await ui.findByLabelText("Receiver's province", {}, WAIT), 'Negros');
  await ui.findByRole('radio', { name: /Atlas/ }, WAIT);
  expect(ui.getByLabelText("Receiver's province").props.value).toBe('Negros');
  await toReview(ui);
  await book(ui);
  expect(sent().destination).toMatchObject({ city: 'Cebu', province: 'Negros' });
});

test('the province comes from the address lookup', async () => {
  (lookupByCity as jest.Mock).mockResolvedValue([
    { city: 'Talisay', postal_code: '6045', state_province: 'Cebu', country_code: 'PH' },
  ]);
  const ui = render(<BookingScreen route={{ params: { prefill: BOX_PREFILL } }} />);
  next(ui);
  fireEvent.changeText(ui.getByPlaceholderText('City *'), 'Tali');
  fireEvent.press(await ui.findByText(/Talisay/, {}, WAIT));
  next(ui);
  await ui.findByRole('radio', { name: /Atlas/ }, WAIT);
  expect(offersMock.mock.calls[0][0].destination).toMatchObject({ city: 'Talisay', province: 'Cebu' });
});

test('without partner rates nothing changes: same price and booking as before', async () => {
  offersMock.mockResolvedValue({ has_rates: false, offers: [], reason: null });
  const ui = boxStep({ ...BOX_PREFILL, length_cm: 50, width_cm: 40, height_cm: 30 });
  await waitFor(() => expect(priceMock).toHaveBeenCalled(), WAIT);
  expect(ui.queryByText(/partner/i)).toBeNull();
  await toReview(ui);
  await book(ui);
  expect(priceAsked()).toEqual({
    service_type: 'balikbayan', weight_grams: 20_000, pieces: [{ weight_grams: 20_000 }], freight_mode: 'sea',
    fragile: false, redeem_points: false, origin: { country_code: 'AE' }, destination: { country_code: 'PH' },
  });
  expect(sent()).not.toHaveProperty('partner');
  expect(sent().destination).toEqual({
    line1: '45 Rizal Street', city: 'Cebu', province: 'Cebu', postal_code: '6000', country_code: 'PH',
  });
  expect(ui.queryByText(/30–45 days/)).toBeNull();
});

test('a failed check blocks, and is not replaced by the usual price', async () => {
  offersMock.mockRejectedValueOnce(new Error('down'));
  const ui = boxStep();
  await ui.findByText("We couldn't check partner prices.", {}, WAIT);
  expectHeld(ui);
  expect(priceMock).not.toHaveBeenCalled();
  fireEvent.press(ui.getByText('Try again'));
  await ui.findByRole('radio', { name: /Atlas/ }, WAIT);
});

test('an account that may not book is told so, not asked to try again', async () => {
  offersMock.mockRejectedValue(Object.assign(new Error('no'), { status: 403 }));
  const ui = boxStep();
  await ui.findByText(/This account cannot book boxes/, {}, WAIT);
  expect(ui.queryByText('Try again')).toBeNull();
  expectHeld(ui);
});

test('a choice that is no longer offered is dropped and the customer is told', async () => {
  offersMock.mockResolvedValue(answer([ATLAS, BORA]));
  const ui = boxStep();
  fireEvent.press(await ui.findByRole('radio', { name: /Bora/ }, WAIT));
  offersMock.mockResolvedValue(answer([ATLAS, offer('c', 'Cargo Co', 70_000)]));
  fireEvent.press(ui.getByText('Air Freight'));
  await ui.findByText('Bora is no longer offered for this booking. Please choose again.', {}, WAIT);
  expect(ui.getByRole('radio', { name: /Atlas/ }).props.accessibilityState).toMatchObject({ checked: false });
  expectHeld(ui);
});

test('origins are shown when one partner has several', async () => {
  offersMock.mockResolvedValue(answer([
    offer('a', 'Atlas', 50_000, { origin_name: 'Los Angeles' }),
    offer('a', 'Atlas', 55_000, { origin_name: 'New York' }),
  ]));
  const ui = boxStep();
  await ui.findByRole('radio', { name: /Los Angeles/ }, WAIT);
  fireEvent.press(ui.getByRole('radio', { name: /New York/ }));
  await toReview(ui);
  await book(ui);
  expect(sent().partner).toMatchObject({ carrier_id: 'a', origin_name: 'New York' });
});

test('a refused booking shows the message and checks the offers again', async () => {
  createMock.mockRejectedValueOnce({ status: 409, message: 'This partner no longer takes this box.', data: {} });
  const ui = boxStep();
  await ui.findByRole('radio', { name: /Atlas/ }, WAIT);
  await toReview(ui);
  offersMock.mockResolvedValue(answer([BORA]));
  await book(ui);
  await ui.findByText('This partner no longer takes this box.');
  await ui.findByText('Atlas is no longer offered for this booking. Bora is selected now.', {}, WAIT);
});

test('a changed price is confirmed with the same partner', async () => {
  createMock.mockRejectedValueOnce({
    status: 409,
    data: { error: { code: 'PRICE_CHANGED' }, price: {
      amount_cents: 55_000, currency: 'PHP', gross_cents: 55_000, rows: [],
      tier_discount_cents: 0, points_discount_cents: 0, points_spent: 0,
    } },
  });
  const ui = boxStep();
  await ui.findByRole('radio', { name: /Atlas/ }, WAIT);
  await toReview(ui);
  await book(ui);
  fireEvent.press(await ui.findByText('Book for ₱550.00'));
  await ui.findByText('Booking Confirmed!');
  expect(createMock.mock.calls[1][0]).toMatchObject({ partner: { carrier_id: 'a' }, expected_fee_cents: 55_000 });
});

test('a price in another currency asks for the offers again', async () => {
  createMock.mockRejectedValueOnce({
    status: 409,
    data: { error: { code: 'PRICE_CHANGED' }, price: { amount_cents: 5_500, currency: 'AED' } },
  });
  const ui = boxStep();
  await ui.findByRole('radio', { name: /Atlas/ }, WAIT);
  await toReview(ui);
  await book(ui);
  await ui.findByText('Prices changed. Please check the partner offers again.');
  await waitFor(() => expect(offersMock).toHaveBeenCalledTimes(2), WAIT);
  expect(ui.queryByText(/Book for/)).toBeNull();
});

test('offline no offers are asked and no partner is queued', async () => {
  mockConnected = false;
  const ui = boxStep();
  next(ui);
  // Offline the passport is queued with the booking, so it is photographed here.
  fireEvent.changeText(ui.getByPlaceholderText('e.g. P1234567A'), 'P1234567A');
  fireEvent.press(ui.getByText('Gallery'));
  await ui.findByText('Retake');
  fireEvent.press(ui.getByText('Review →'));
  fireEvent.press(ui.getByText('Book Balikbayan Box'));
  await waitFor(() => expect(savePendingShipment).toHaveBeenCalled());
  expect(offersMock).not.toHaveBeenCalled();
  expect((savePendingShipment as jest.Mock).mock.calls[0][2]).not.toHaveProperty('partner');
});

test('a standard size fills the three sides', async () => {
  const ui = boxStep();
  fireEvent.press(ui.getByRole('button', { name: /Jumbo/ }));
  expect(ui.getByLabelText('Length in centimetres').props.value).toBe('61');
  expect(ui.getByLabelText('Height in centimetres').props.value).toBe('61');
});
