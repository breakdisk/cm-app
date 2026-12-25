/** A balikbayan box can name its pickup day, where the server keeps one. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BookingScreen } from '../BookingScreen';
import { DayPicker, DAYS_AHEAD } from '../DayPicker';
import { createShipment } from '../../../services/api/shipments';
import { listBoxOrders } from '../../../services/api/boxOrders';
import { addDays, dayKey, dayLabel, longDayLabel } from '../../../utils/localDate';
import { BOX_PREFILL, next, pressBook, typeDeclaredValue } from './flow';

jest.mock('@react-navigation/native', () => ({ useNavigation: () => ({ navigate: jest.fn(), goBack: jest.fn() }) }));
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: true }) }));
jest.mock('expo-location', () => ({ Accuracy: { High: 4 } }));
jest.mock('expo-image-picker', () => ({}));
jest.mock('../../../components/AwbQRCode', () => ({ AwbQRCode: () => null }));
jest.mock('../../../components/DeliveryPinCard', () => ({ DeliveryPinCard: () => null }));
jest.mock('../useBoxOffers', () => require('./flow').mockNoOffers());
jest.mock('../../../services/api/shipments', () => ({ createShipment: jest.fn(), getShipmentQuote: jest.fn() }));
jest.mock('../../../services/api/price', () => require('./flow').mockPriceApi());
jest.mock('../../../services/api/boxOrders', () => ({ listBoxOrders: jest.fn() }));
jest.mock('../../../services/api/addresses', () => ({ lookupByCity: jest.fn(), lookupByPostalCode: jest.fn() }));
jest.mock('../../../services/api/tenant', () => ({ getMyTenant: jest.fn(async () => ({ currency: null })) }));
jest.mock('../../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => 'jwt'), getStoredCustomerId: jest.fn(async () => 'c1'),
}));
jest.mock('../../../services/signOut', () => ({ signOut: jest.fn() }));
jest.mock('../../../db/sync', () => ({ savePendingShipment: jest.fn() }));
jest.mock('../../../services/passport', () => ({
  ...jest.requireActual('../../../services/passport'),
  passportOnFile: jest.fn(async () => ({ status: 'approved' })),
}));

jest.setTimeout(30_000);
const create = createShipment as jest.Mock;
const list = listBoxOrders as jest.Mock;

beforeEach(() => {
  jest.clearAllMocks();
  list.mockReset().mockResolvedValue({ data: [], total: 0 });
  create.mockReset().mockResolvedValue({ id: 's1', awb: 'LS-1' });
});

function boxStep() {
  const ui = render(<BookingScreen route={{ params: { prefill: BOX_PREFILL } }} />);
  next(ui); next(ui);
  typeDeclaredValue(ui, '15000');
  return ui;
}
async function book(ui: ReturnType<typeof boxStep>) {
  next(ui);
  await ui.findByText('Passport on file · approved');
  fireEvent.press(ui.getByText('Review →'));
  await pressBook(ui, 'Book Balikbayan Box');
  await waitFor(() => expect(create).toHaveBeenCalled());
}

test('the chosen day is reviewed and booked, and forgotten for the next booking', async () => {
  const ui = boxStep();
  const day = addDays(dayKey(new Date()), 3);
  fireEvent.press(await ui.findByRole('radio', { name: `Pickup day: ${longDayLabel(day)}` }));
  await book(ui);
  expect(create.mock.calls[0][0].visit_on).toBe(day);
  fireEvent.press(await ui.findByText('Book Another Shipment'));
  expect(ui.queryByText(dayLabel(day))).toBeNull();
});

test('as soon as possible sends no day', async () => {
  const ui = boxStep();
  await ui.findByText('Pickup day');
  await book(ui);
  expect(create.mock.calls[0][0]).not.toHaveProperty('visit_on');
});

test('an older server is not offered a day it would drop', async () => {
  list.mockResolvedValue(null);
  const ui = boxStep();
  await waitFor(() => expect(list).toHaveBeenCalled());
  expect(ui.queryByText('Pickup day')).toBeNull();
});

test('the picker offers today to 60 days out', () => {
  jest.useFakeTimers({ now: new Date(2026, 2, 27, 23, 30) });
  const ui = render(<DayPicker label="Day" value={null} onChange={() => {}} />);
  const days = ui.getAllByRole('radio');
  expect(days).toHaveLength(DAYS_AHEAD + 1);
  expect(days[0].props.accessibilityLabel).toBe('Day: Friday 27 March');
  expect(days[60].props.accessibilityLabel).toBe('Day: Tuesday 26 May');
  jest.useRealTimers();
});
