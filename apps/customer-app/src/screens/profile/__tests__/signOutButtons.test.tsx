/**
 * Each "Sign Out" / "Log out" button goes through the shared sign-out.
 */
import React from 'react';
import { Alert } from 'react-native';
import { render, fireEvent, waitFor, act } from '@testing-library/react-native';

const mockDispatch = jest.fn();
jest.mock('react-redux', () => ({
  useDispatch: () => mockDispatch,
  useSelector: (select: (s: unknown) => unknown) => select({
    auth: { name: 'Test User', loyaltyPts: 0, loyaltyPoints: 0, isGuest: false, kycStatus: 'none', verificationTier: 'none', email: null },
    prefs: {},
    shipments: { list: [] },
    tracking: { history: [] },
    addresses: { list: [] },
  }),
}));
jest.mock('../../../services/signOut', () => ({ signOut: jest.fn(async () => {}) }));
jest.mock('../../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => null),
  getStoredCustomerId: jest.fn(async () => null),
  logout: jest.fn(async () => {}),
}));
jest.mock('../../../services/api/compliance', () => ({
  complianceApi: {
    getProfile: jest.fn(() => new Promise(() => {})),
    uploadDocument: jest.fn(),
  },
  backendStatusToKyc: jest.fn(),
}));
jest.mock('@react-navigation/native', () => ({
  useNavigation: () => ({ navigate: jest.fn(), goBack: jest.fn(), canGoBack: () => false }),
}));
jest.mock('expo-image-picker', () => ({
  requestMediaLibraryPermissionsAsync: jest.fn(async () => ({ granted: true })),
  launchImageLibraryAsync: jest.fn(async () => ({ canceled: false, assets: [{ uri: 'file:///id.jpg' }] })),
}));
jest.mock('expo-location', () => ({}));
jest.mock('@react-native-community/netinfo', () => ({
  addEventListener: jest.fn(() => () => {}),
  fetch: jest.fn(async () => ({ isConnected: true })),
  useNetInfo: () => ({ isConnected: true }),
}));
jest.mock('expo-file-system', () => ({ File: jest.fn(), Paths: { cache: '' } }));
jest.mock('react-native-document-scanner-plugin', () => ({ scanDocument: jest.fn() }));
jest.mock('../../../components/GrayscaleProcessor', () => () => null);
jest.mock('../../../utils/imageProcessing', () => ({
  processKycImage: jest.fn(async () => ({ base64: 'abc', contentType: 'image/webp' })),
}));

import { signOut } from '../../../services/signOut';
import { getStoredToken } from '../../../services/api/auth';
import { complianceApi } from '../../../services/api/compliance';
import { ProfileScreen } from '../ProfileScreen';
import { KYCScreen } from '../../auth/KYCScreen';
import { BookingScreen } from '../../booking/BookingScreen';

const alert = jest.spyOn(Alert, 'alert').mockImplementation(() => {});

/** Press a button of the last alert shown. */
async function pressAlertButton(label: string) {
  const buttons = alert.mock.calls[alert.mock.calls.length - 1][2]!;
  await act(async () => { await buttons.find(b => b.text === label)!.onPress!(); });
}

function expectSharedSignOut() {
  expect(signOut).toHaveBeenCalledTimes(1);
  expect(signOut).toHaveBeenCalledWith(mockDispatch);
}

beforeEach(() => {
  jest.clearAllMocks();
  (getStoredToken as jest.Mock).mockReset().mockResolvedValue(null);
});

it('Profile: Sign Out', async () => {
  const screen = render(<ProfileScreen />);
  fireEvent.press(screen.getByText('Sign Out'));
  await pressAlertButton('Sign Out');
  expectSharedSignOut();
});

it('Booking: demo banner', async () => {
  const screen = render(<BookingScreen />);
  fireEvent.press(await screen.findByText('Log out'));
  await waitFor(expectSharedSignOut);
});

it('KYC: demo banner', async () => {
  const screen = render(<KYCScreen />);
  fireEvent.press(await screen.findByText('Log out'));
  await waitFor(expectSharedSignOut);
});

async function submitKyc() {
  const screen = render(<KYCScreen />);
  await act(async () => {});
  fireEvent.press(screen.getByText('Passport'));
  await act(async () => { fireEvent.press(screen.getByText(/Choose File/)); });
  fireEvent.changeText(screen.UNSAFE_getByType(require('react-native').TextInput), 'P1234567');
  await act(async () => { fireEvent.press(screen.getByText(/Submit/)); });
  await waitFor(() => expect(alert).toHaveBeenCalled());
  expect(alert.mock.calls[0][0]).toBe('Session expired');
}

it('KYC: "Session expired" alert when there is no token', async () => {
  (getStoredToken as jest.Mock).mockResolvedValueOnce('token').mockResolvedValue(null);
  await submitKyc();
  await pressAlertButton('Log out');
  expectSharedSignOut();
});

it('KYC: "Session expired" alert when the upload is refused', async () => {
  (getStoredToken as jest.Mock).mockResolvedValue('token');
  (complianceApi.uploadDocument as jest.Mock).mockRejectedValue({ status: 401 });
  await submitKyc();
  await pressAlertButton('Log out');
  expectSharedSignOut();
});
