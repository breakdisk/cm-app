/** "Promotions & offers" is the server's answer, never the phone's. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { ProfileScreen } from '../ProfileScreen';
import { getMyConsent, setMyConsent } from '../../../services/api/consent';

const mockDispatch = jest.fn();
let mockGuest = false;
jest.mock('react-redux', () => ({
  useDispatch: () => mockDispatch,
  useSelector: (select: (s: unknown) => unknown) => select({
    auth: { name: 'Ana', isGuest: mockGuest, kycStatus: 'none', verificationTier: 'none', email: null },
    // A stored "on" from before: it must not show.
    prefs: { notifPromos: true, notifDelivery: true },
    shipments: { list: [] },
    tracking: { history: [] },
  }),
}));
jest.mock('@react-navigation/native', () => ({
  useNavigation: () => ({ navigate: jest.fn(), goBack: jest.fn(), canGoBack: () => false }),
}));
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: true }) }));
jest.mock('../../../services/signOut', () => ({ signOut: jest.fn() }));
jest.mock('../../../services/api/points', () => ({ getMyPoints: jest.fn(() => new Promise(() => {})) }));
jest.mock('../../../services/api/compliance', () => ({
  complianceApi: { getProfile: jest.fn(() => new Promise(() => {})) },
  backendStatusToKyc: jest.fn(),
}));
jest.mock('../../../services/api/consent', () => ({ getMyConsent: jest.fn(), setMyConsent: jest.fn() }));

const read = getMyConsent as jest.Mock;
const save = setMyConsent as jest.Mock;
type UI = ReturnType<typeof render>;
const toggle = (ui: UI) => ui.getByRole('switch', { name: 'Promotions & offers' });
const loaded = (ui: UI) => waitFor(() => expect(toggle(ui).props.disabled).toBe(false));

beforeEach(() => {
  jest.clearAllMocks();
  mockGuest = false;
  read.mockReset().mockResolvedValue(false);
  save.mockReset().mockResolvedValue(undefined);
});

test('off and disabled while the choice is unknown', () => {
  read.mockReturnValue(new Promise(() => {}));
  const ui = render(<ProfileScreen />);
  expect(toggle(ui).props).toMatchObject({ value: false, disabled: true });
  expect(ui.getByText('Send me offers and news by app notification, WhatsApp, SMS and email. You can stop any time.')).toBeTruthy();
});

test('the server answer shows, and a tap is shown at once and saved', async () => {
  read.mockResolvedValue(true);
  let saved: () => void = () => {};
  save.mockReturnValue(new Promise<void>(r => { saved = r; }));
  const ui = render(<ProfileScreen />);
  await loaded(ui);
  expect(toggle(ui).props.value).toBe(true);
  fireEvent(toggle(ui), 'valueChange', false);
  expect(toggle(ui).props.value).toBe(false);
  expect(save).toHaveBeenCalledWith(false);
  saved();
  await loaded(ui);
  expect(toggle(ui).props.value).toBe(false);
  expect(mockDispatch).not.toHaveBeenCalled();
});

test('a failed save goes back and says so', async () => {
  save.mockRejectedValue(new Error('down'));
  const ui = render(<ProfileScreen />);
  await loaded(ui);
  fireEvent(toggle(ui), 'valueChange', true);
  expect(toggle(ui).props.value).toBe(true);
  expect(await ui.findByText("We couldn't save this. Please try again.")).toBeTruthy();
  expect(toggle(ui).props).toMatchObject({ value: false, disabled: false });
});

test('a failed load stays off and disabled, and can be tried again', async () => {
  read.mockRejectedValueOnce(new Error('down')).mockResolvedValue(true);
  const ui = render(<ProfileScreen />);
  expect(await ui.findByText("We couldn't load this setting.")).toBeTruthy();
  expect(toggle(ui).props).toMatchObject({ value: false, disabled: true });
  fireEvent.press(ui.getByRole('button', { name: 'Try again' }));
  await loaded(ui);
  expect(toggle(ui).props.value).toBe(true);
  expect(ui.queryByText("We couldn't load this setting.")).toBeNull();
});

test('a guest has no switch, and nothing is asked', () => {
  mockGuest = true;
  const ui = render(<ProfileScreen />);
  expect(ui.queryByText('Promotions & offers')).toBeNull();
  expect(read).not.toHaveBeenCalled();
});
