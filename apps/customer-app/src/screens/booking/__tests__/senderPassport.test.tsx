/** The passport step: the sender's, and "uploaded" only once the server has it. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BookingScreen } from '../BookingScreen';
import { createShipment } from '../../../services/api/shipments';
import { savePendingShipment } from '../../../db/sync';
import { passportOnFile, uploadPassport } from '../../../services/passport';
import { BOX_PREFILL, next, typeDeclaredValue, pressBook } from './flow';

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
jest.mock('../../../db/sync', () => ({ savePendingShipment: jest.fn(async () => 'pending-1') }));
jest.mock('../../../services/passport', () => ({
  ...jest.requireActual('../../../services/passport'),
  passportOnFile: jest.fn(async () => null),
  uploadPassport: jest.fn(async () => {}),
  discardPhoto: jest.fn(),
}));

function toPassportStep() {
  const ui = render(<BookingScreen route={{ params: { prefill: BOX_PREFILL } }} />);
  next(ui);
  next(ui);
  typeDeclaredValue(ui, '15000');
  next(ui);
  return ui;
}

async function photograph(ui: ReturnType<typeof toPassportStep>, number = 'P1234567A') {
  fireEvent.changeText(ui.getByPlaceholderText('e.g. P1234567A'), number);
  fireEvent.press(ui.getByText('Gallery'));
  await ui.findByText('Retake');
}

async function reviewAndBook(ui: ReturnType<typeof toPassportStep>) {
  fireEvent.press(ui.getByText('Review →'));
  await pressBook(ui, 'Book Balikbayan Box');
}

beforeEach(() => {
  jest.clearAllMocks();
  mockConnected = true;
  (passportOnFile as jest.Mock).mockResolvedValue(null);
  (uploadPassport as jest.Mock).mockResolvedValue(undefined);
});

test('asks for the sender, never the receiver', () => {
  const ui = toPassportStep();
  expect(ui.getByText('Your Passport')).toBeTruthy();
  expect(ui.queryByText(/receiver's passport/i)).toBeNull();
});

test('says uploaded only once the server accepted it, and books only then', async () => {
  let accept!: () => void;
  (uploadPassport as jest.Mock).mockReturnValue(new Promise<void>(r => { accept = r; }));
  const ui = toPassportStep();
  await photograph(ui);
  expect(ui.queryByText('Passport uploaded')).toBeNull();
  fireEvent.press(ui.getByText('Send passport'));
  await ui.findByText('Sending your passport…');
  fireEvent.press(ui.getByText('Review →'));
  expect(ui.queryByText('Book Balikbayan Box')).toBeNull();
  accept();
  await ui.findByText('Passport uploaded');
  await reviewAndBook(ui);
  await waitFor(() => expect(createShipment).toHaveBeenCalled());
  expect(uploadPassport).toHaveBeenCalledWith('file:///cache/p.jpg', 'P1234567A');
  expect(JSON.stringify((createShipment as jest.Mock).mock.calls)).not.toContain('P1234567A');
});

test('a failed upload keeps the photo and can be retried', async () => {
  (uploadPassport as jest.Mock).mockRejectedValueOnce(new Error('Network Error'));
  const ui = toPassportStep();
  await photograph(ui);
  fireEvent.press(ui.getByText('Send passport'));
  await ui.findByText("Couldn't send your passport. Check your connection and try again.");
  expect(ui.getByText('Retake')).toBeTruthy();
  fireEvent.press(ui.getByText('Try again'));
  await ui.findByText('Passport uploaded');
});

test('a badly formed number is not sent', async () => {
  const ui = toPassportStep();
  await photograph(ui, 'AB12');
  fireEvent.press(ui.getByText('Send passport'));
  expect(uploadPassport).not.toHaveBeenCalled();
  expect(ui.getByText('Enter the number as printed: 6 to 12 letters and digits.')).toBeTruthy();
});

test('a passport already on file needs no new photo, and can be replaced', async () => {
  (passportOnFile as jest.Mock).mockResolvedValue({ status: 'approved' });
  const ui = toPassportStep();
  await ui.findByText('Passport on file · approved');
  await reviewAndBook(ui);
  await waitFor(() => expect(createShipment).toHaveBeenCalled());
  expect(uploadPassport).not.toHaveBeenCalled();
});

test('replacing the one on file asks for a new photo', async () => {
  (passportOnFile as jest.Mock).mockResolvedValue({ status: 'submitted' });
  const ui = toPassportStep();
  fireEvent.press(await ui.findByText('Use a different passport'));
  expect(ui.getByText('Gallery')).toBeTruthy();
  fireEvent.press(ui.getByText('Review →'));
  expect(ui.queryByText('Book Balikbayan Box')).toBeNull();
});

test('a rejected passport must be photographed again', async () => {
  (passportOnFile as jest.Mock).mockResolvedValue({ status: 'rejected', reason: 'Blurred' });
  const ui = toPassportStep();
  await ui.findByText('Your last passport photo was not accepted: Blurred. Please photograph it again.');
  fireEvent.press(ui.getByText('Review →'));
  expect(ui.queryByText('Book Balikbayan Box')).toBeNull();
});

test('offline, the photo and number are queued with the booking', async () => {
  mockConnected = false;
  const ui = toPassportStep();
  await photograph(ui);
  expect(ui.queryByText('Send passport')).toBeNull();
  await reviewAndBook(ui);
  await waitFor(() => expect(savePendingShipment).toHaveBeenCalled());
  const [, , request, queued] = (savePendingShipment as jest.Mock).mock.calls[0];
  expect(queued).toEqual({ uri: 'file:///cache/p.jpg', number: 'P1234567A' });
  expect(JSON.stringify(request)).not.toContain('P1234567A');
});

test('back online before booking, the photo has to be accepted first', async () => {
  mockConnected = false;
  const ui = toPassportStep();
  await photograph(ui);
  fireEvent.press(ui.getByText('Review →'));
  mockConnected = true;
  ui.rerender(<BookingScreen route={{ params: { prefill: BOX_PREFILL } }} />);
  await pressBook(ui, 'Book Balikbayan Box');
  // Sent back to the step, with the photo still there.
  await ui.findByText('Send passport');
  expect(createShipment).not.toHaveBeenCalled();
  expect(savePendingShipment).not.toHaveBeenCalled();
});
