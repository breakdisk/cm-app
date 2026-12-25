/**
 * The declared value of the goods is what the sender typed, never the shipping
 * fee: order-intake insures it and caps cash on delivery with it.
 */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BookingScreen } from '../BookingScreen';
import { createShipment } from '../../../services/api/shipments';
import { BOX_PREFILL, PARCEL_PREFILL, next, typeDeclaredValue, pressBook } from './flow';

jest.mock('@react-navigation/native', () => ({ useNavigation: () => ({ navigate: jest.fn(), goBack: jest.fn() }) }));
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: true }) }));
jest.mock('expo-location', () => ({ Accuracy: { High: 4 } }));
jest.mock('expo-image-picker', () => ({
  launchImageLibraryAsync: jest.fn(async () => ({ canceled: false, assets: [{ uri: 'file:///cache/p.jpg' }] })),
  launchCameraAsync: jest.fn(),
  requestCameraPermissionsAsync: jest.fn(async () => ({ granted: true })),
  requestMediaLibraryPermissionsAsync: jest.fn(async () => ({ granted: true })),
}));
jest.mock('../../../components/AwbQRCode', () => ({ AwbQRCode: () => null }));
jest.mock('../../../components/DeliveryPinCard', () => ({ DeliveryPinCard: () => null }));
jest.mock('../../../components/Toast', () => ({ __esModule: true, default: () => null }));
jest.mock('../../../services/api/shipments', () => ({
  createShipment: jest.fn(async () => ({ id: 's1', awb: 'LS-1' })),
  getShipmentQuote: jest.fn(),
}));
jest.mock('../../../services/api/price', () => require('./flow').mockPriceApi());
jest.mock('../useBoxOffers', () => require('./flow').mockNoOffers());
jest.mock('../../../services/api/addresses', () => ({ lookupByCity: jest.fn(), lookupByPostalCode: jest.fn() }));
jest.mock('../../../services/api/tenant', () => ({ getMyTenant: jest.fn(async () => ({ currency: null })) }));
jest.mock('../../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => 'jwt'),
  getStoredCustomerId: jest.fn(async () => 'c1'),
}));
jest.mock('../../../services/signOut', () => ({ signOut: jest.fn() }));
jest.mock('../../../db/sync', () => ({ savePendingShipment: jest.fn() }));
jest.mock('../../../services/passport', () => ({
  ...jest.requireActual('../../../services/passport'),
  passportOnFile: jest.fn(async () => ({ status: 'approved' })),
}));

const sent = () => (createShipment as jest.Mock).mock.calls[0][0];

function toPackageStep(prefill: object) {
  const ui = render(<BookingScreen route={{ params: { prefill } }} />);
  next(ui);
  next(ui);
  return ui;
}

function reviewBox(value: string) {
  const ui = toPackageStep(BOX_PREFILL);
  typeDeclaredValue(ui, value);
  next(ui);
  return ui;
}

beforeEach(() => jest.clearAllMocks());

async function bookBox(value: string, freight?: string) {
  const ui = toPackageStep(BOX_PREFILL);
  if (freight) fireEvent.press(ui.getByText(freight));
  typeDeclaredValue(ui, value);
  next(ui);
  await ui.findByText('Passport on file · approved');
  fireEvent.press(ui.getByText('Review →'));
  await pressBook(ui, 'Book Balikbayan Box');
  await waitFor(() => expect(createShipment).toHaveBeenCalled());
}

describe('declared value', () => {
  test.each([
    ['sea', undefined, 'balikbayan'],
    ['air', 'Air Freight', 'express'],
  ])('a %s box sends what the sender typed', async (_mode, freight, serviceType) => {
    await bookBox('15,000.50', freight);
    expect(sent().service_type).toBe(serviceType);
    expect(sent().declared_value_cents).toBe(1_500_050);
  });

  test('a local parcel is not asked for one, so none is sent', async () => {
    const ui = toPackageStep(PARCEL_PREFILL);
    fireEvent.press(ui.getByText('Review →'));
    await pressBook(ui, 'Confirm Booking');
    await waitFor(() => expect(createShipment).toHaveBeenCalled());
    expect(sent().declared_value_cents).toBeUndefined();
  });

  test.each(['0', '-5', 'abc', '1500,50', '12.345', '999999999'])(
    'refuses %s',
    (value) => {
      const ui = reviewBox(value);
      expect(ui.queryByText('Your Passport')).toBeNull();
      expect(ui.getByText('Enter the value in pesos, for example 15000.')).toBeTruthy();
    },
  );
});
