/** Points in the price's currency, a partner's member discount, and counting. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BookingScreen } from '../BookingScreen';
import { createShipment } from '../../../services/api/shipments';
import { getPrice } from '../../../services/api/price';
import { getMyPoints } from '../../../services/api/points';
import { getBoxOffers } from '../../../services/api/boxOffers';
import { startCheckout } from '../../../services/checkoutSteps';
import { BOX_PREFILL, PARCEL_PREFILL, next, typeDeclaredValue } from './flow';

jest.mock('@react-navigation/native', () => ({ useNavigation: () => ({ navigate: jest.fn(), goBack: jest.fn() }) }));
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: true }) }));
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
  ...jest.requireActual('../../../services/api/points'),
  getMyPoints: jest.fn(),
}));
jest.mock('../../../services/api/boxOffers', () => ({ getBoxOffers: jest.fn() }));
jest.mock('../../../services/api/addresses', () => ({
  lookupByCity: jest.fn(async () => []), lookupByPostalCode: jest.fn(async () => []),
}));
jest.mock('../../../services/api/tenant', () => ({ getMyTenant: jest.fn(async () => ({ currency: null })) }));
jest.mock('../../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => 'jwt'),
  getStoredCustomerId: jest.fn(async () => 'c1'),
}));
jest.mock('../../../services/signOut', () => ({ signOut: jest.fn() }));
jest.mock('../../../services/checkoutSteps', () => ({ startCheckout: jest.fn() }));

jest.setTimeout(30_000);
const WAIT = { timeout: 3_000 };
const POINTS = { enabled: true, balance: 450, earned_total: 450, tier: 'Silver', percent: 5, next_tier: null };
const VALUES = { cents_per_point: { AED: 1, PHP: 10 }, min_to_redeem: 100 };
const priceMock = getPrice as jest.Mock;
const createMock = createShipment as jest.Mock;
const pointsMock = getMyPoints as jest.Mock;
const offersMock = getBoxOffers as jest.Mock;

const answer = (amount: number, currency: string) => ({
  amount_cents: amount, currency, gross_cents: amount, rows: [],
  tier_discount_cents: 0, points_discount_cents: 0, points_spent: 0,
});

/** Every checkout started, with what was said about it. */
let checkouts: { screen: string; opened: jest.Mock; ordered: jest.Mock }[] = [];
const said = () => checkouts.map(c => [c.screen, c.opened.mock.calls.length > 0, c.ordered.mock.calls.length]);

beforeEach(() => {
  jest.clearAllMocks();
  checkouts = [];
  (startCheckout as jest.Mock).mockImplementation((screen: string) => {
    const checkout = { screen, opened: jest.fn(), ordered: jest.fn() };
    checkouts.push(checkout);
    return checkout;
  });
  priceMock.mockReset().mockResolvedValue(answer(10_500, 'AED'));
  createMock.mockReset().mockResolvedValue({ id: 's1', awb: 'LS-1' });
  pointsMock.mockReset().mockResolvedValue({ ...POINTS, ...VALUES });
  offersMock.mockReset().mockResolvedValue({ has_rates: false, offers: [], reason: null });
});

function review(prefill: object = PARCEL_PREFILL) {
  const ui = render(<BookingScreen route={{ params: { prefill } }} />);
  next(ui);
  next(ui);
  fireEvent.press(ui.getByText('Review →'));
  return ui;
}

test('dirham points say what they are worth', async () => {
  const ui = review();
  expect(await ui.findByText('Use 450 points · up to AED 4.50 off', {}, WAIT)).toBeTruthy();
  expect(ui.getByText('At most half of the price')).toBeTruthy();
  // The switch stays while the price is asked again.
  fireEvent(ui.getByLabelText('Use loyalty points'), 'valueChange', true);
  expect(ui.getByLabelText('Use loyalty points').props.value).toBe(true);
  expect(ui.getByText('Use 450 points · up to AED 4.50 off')).toBeTruthy();
});

test('a server without point values still offers pesos', async () => {
  pointsMock.mockResolvedValue(POINTS);
  priceMock.mockResolvedValue(answer(10_500, 'PHP'));
  const ui = review();
  expect(await ui.findByText('Use 450 points · up to ₱45.00 off', {}, WAIT)).toBeTruthy();
});

test.each([
  ['a server without point values, in dirhams', POINTS],
  ['99 points', { ...POINTS, ...VALUES, balance: 99 }],
  ['less than the server asks for', { ...POINTS, ...VALUES, min_to_redeem: 500 }],
])('no switch with %s', async (_, points) => {
  pointsMock.mockResolvedValue(points);
  const ui = review();
  await ui.findByText('AED 105.00', {}, WAIT);
  expect(ui.queryByLabelText('Use loyalty points')).toBeNull();
});

test('no switch while there is no price', async () => {
  priceMock.mockReturnValue(new Promise(() => {}));
  const ui = review();
  await waitFor(() => expect(priceMock).toHaveBeenCalled(), WAIT);
  expect(ui.queryByLabelText('Use loyalty points')).toBeNull();
});

const offer = (member_discounts?: boolean) => ({
  has_rates: true, reason: null,
  offers: [{
    carrier_id: 'a', carrier_name: 'Atlas', origin_name: 'UAE', rate_version: 1, currency: 'AED',
    transit_days: '18–28', total_cents: 50_000, rows: [], member_discounts,
  }],
});
const LINE = 'Your Silver discount: 5 % off here';

function boxStep() {
  const ui = render(<BookingScreen route={{ params: { prefill: BOX_PREFILL } }} />);
  next(ui);
  next(ui);
  return ui;
}

test('a partner that gives the member discount says so', async () => {
  offersMock.mockResolvedValue(offer(true));
  const ui = boxStep();
  expect(await ui.findByText(LINE, {}, WAIT)).toBeTruthy();
  expect(ui.getByRole('radio', { name: /Your Silver discount: 5 % off here/ })).toBeTruthy();
});

test.each([
  ['the partner does not', false, 5],
  ['an old server does not say', undefined, 5],
  ['the level gives nothing', true, 0],
])('no discount line when %s', async (_, gives, percent) => {
  offersMock.mockResolvedValue(offer(gives));
  pointsMock.mockResolvedValue({ ...POINTS, ...VALUES, percent });
  const ui = boxStep();
  await ui.findByRole('radio', { name: /Atlas/ }, WAIT);
  await waitFor(() => expect(pointsMock).toHaveBeenCalled());
  expect(ui.queryByText(/discount/)).toBeNull();
});

test('a parcel checkout is counted from the price step, and ordered once', async () => {
  createMock.mockRejectedValueOnce(new Error('down')).mockResolvedValue({ id: 's1', awb: 'LS-1', fee_cents: 10_000, fee_currency: 'AED' });
  const ui = render(<BookingScreen route={{ params: { prefill: PARCEL_PREFILL } }} />);
  next(ui);
  expect(startCheckout).not.toHaveBeenCalled();
  next(ui);
  expect(said()).toEqual([['parcel_booking', true, 0]]);
  fireEvent.press(ui.getByText('Review →'));
  await ui.findByText('Total', {}, WAIT);
  fireEvent.press(ui.getByText('Confirm Booking'));
  await waitFor(() => expect(createMock).toHaveBeenCalledTimes(1));
  await ui.findByText('Confirm Booking');
  expect(said()).toEqual([['parcel_booking', true, 0]]);
  fireEvent.press(ui.getByText('Confirm Booking'));
  await ui.findByText('Booking Confirmed!');
  expect(said()).toEqual([['parcel_booking', true, 1]]);
  expect(checkouts[0].ordered).toHaveBeenCalledWith({ currency: 'AED', totalCents: 10_000 });

  // The next booking from the same screen is a new checkout.
  fireEvent.press(ui.getByText('Book Another Shipment'));
  fireEvent.changeText(ui.getByPlaceholderText("Sender's Full Name *"), 'Ana');
  fireEvent.changeText(ui.getByPlaceholderText("Sender's Phone Number *"), '+971501234567');
  fireEvent.changeText(ui.getByPlaceholderText('Street Address *'), '7 Ayala Avenue');
  fireEvent.changeText(ui.getByPlaceholderText('City *'), 'Makati');
  fireEvent.changeText(ui.getByPlaceholderText('ZIP *'), '1226');
  next(ui);
  fireEvent.changeText(ui.getByPlaceholderText("Receiver's Full Name *"), 'Ben');
  fireEvent.changeText(ui.getByPlaceholderText("Receiver's Phone Number *"), '+639171234567');
  fireEvent.changeText(ui.getByPlaceholderText('Street Address *'), '45 Rizal Street');
  fireEvent.changeText(ui.getByPlaceholderText('City *'), 'Cebu');
  fireEvent.changeText(ui.getByPlaceholderText('ZIP *'), '6000');
  next(ui);
  expect(said()).toEqual([['parcel_booking', true, 1], ['parcel_booking', true, 0]]);
});

test('a box is counted as a box booking', () => {
  const ui = boxStep();
  typeDeclaredValue(ui, '15000');
  expect(said()).toEqual([['box_booking', true, 0]]);
});
