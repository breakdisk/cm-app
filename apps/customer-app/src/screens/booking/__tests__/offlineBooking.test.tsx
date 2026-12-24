/** What is queued offline is the request that would have been sent. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BookingScreen } from '../BookingScreen';
import { createShipment } from '../../../services/api/shipments';
import { savePendingShipment } from '../../../db/sync';
import { PARCEL_PREFILL, next, pressBook } from './flow';

let mockConnected = true;
jest.mock('@react-navigation/native', () => ({ useNavigation: () => ({ navigate: jest.fn(), goBack: jest.fn() }) }));
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: mockConnected }) }));
jest.mock('expo-location', () => ({ Accuracy: { High: 4 } }));
jest.mock('expo-image-picker', () => ({}));
jest.mock('../../../components/AwbQRCode', () => ({ AwbQRCode: () => null }));
jest.mock('../../../components/DeliveryPinCard', () => ({ DeliveryPinCard: () => null }));
jest.mock('../../../components/Toast', () => ({ __esModule: true, default: () => null }));
jest.mock('../../../services/api/shipments', () => ({
  createShipment: jest.fn(async () => ({ id: 's1', awb: 'LS-1' })),
  getShipmentQuote: jest.fn(),
}));
jest.mock('../../../services/api/price', () => require('./flow').mockPriceApi());
jest.mock('../../../services/api/addresses', () => ({ lookupByCity: jest.fn(), lookupByPostalCode: jest.fn() }));
jest.mock('../../../services/api/tenant', () => ({ getMyTenant: jest.fn(async () => ({ currency: null })) }));
jest.mock('../../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => 'jwt'),
  getStoredCustomerId: jest.fn(async () => 'c1'),
}));
jest.mock('../../../services/signOut', () => ({ signOut: jest.fn() }));
jest.mock('../../../db/sync', () => ({ savePendingShipment: jest.fn(async () => 'pending-1') }));

async function book() {
  const ui = render(<BookingScreen route={{ params: { prefill: PARCEL_PREFILL } }} />);
  next(ui);
  next(ui);
  fireEvent.press(ui.getByText('Review →'));
  await pressBook(ui, 'Confirm Booking');
}

test('the offline queue holds the same request as an online booking', async () => {
  await book();
  await waitFor(() => expect(createShipment).toHaveBeenCalled());
  mockConnected = false;
  await book();
  await waitFor(() => expect(savePendingShipment).toHaveBeenCalled());

  const { idempotency_key: _online, ...online } = (createShipment as jest.Mock).mock.calls[0][0];
  const { idempotency_key, ...queued } = (savePendingShipment as jest.Mock).mock.calls[0][2];
  expect(queued).toEqual(online);
  expect(idempotency_key).toMatch(/^bk_/);
});
