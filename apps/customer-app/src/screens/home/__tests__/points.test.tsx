/** Home and Profile show the server's points, and no number without them. */
import React from 'react';
import { render } from '@testing-library/react-native';
import HomeScreen from '../HomeScreen';
import { ProfileScreen } from '../../profile/ProfileScreen';
import { getMyPoints } from '../../../services/api/points';

jest.mock('../../../services/api/points', () => ({ getMyPoints: jest.fn() }));
jest.mock('react-redux', () => ({
  useDispatch: () => jest.fn(),
  useSelector: (select: (s: unknown) => unknown) => select({
    auth: { name: 'Test User', isGuest: false, kycStatus: 'none', verificationTier: 'none', email: null },
    prefs: {}, shipments: { list: [] }, tracking: { history: [] },
  }),
}));
jest.mock('../../../hooks/useShipments', () => ({ useShipments: () => ({ list: [], loading: false }) }));
jest.mock('@react-navigation/native', () => ({ useNavigation: () => ({ navigate: jest.fn(), canGoBack: () => false }) }));
jest.mock('../../../services/signOut', () => ({ signOut: jest.fn() }));
jest.mock('../../../services/api/compliance', () => ({
  complianceApi: { getProfile: jest.fn(() => new Promise(() => {})) },
  backendStatusToKyc: jest.fn(),
}));

const SILVER = {
  enabled: true, balance: 140, earned_total: 260, tier: 'Silver', percent: 5,
  next_tier: { name: 'Gold', min_points: 500, percent: 10, points_to_go: 240 },
};
const screens = () => [
  render(<HomeScreen navigation={{ navigate: jest.fn() }} />),
  render(<ProfileScreen />),
];
const points = getMyPoints as jest.Mock;

test('both show the balance and tier the server gives', async () => {
  points.mockResolvedValue(SILVER);
  for (const ui of screens()) {
    expect(await ui.findByText(/^140( pts)?$/)).toBeTruthy();
    expect(ui.getByText('Silver')).toBeTruthy();
    expect(ui.getByText(/240 pts to Gold/)).toBeTruthy();
  }
});

test('when points cannot be read, no number is shown', async () => {
  points.mockRejectedValue(new Error('down'));
  for (const ui of screens()) {
    expect(await ui.findByText("Your points can't be loaded right now.")).toBeTruthy();
    expect(ui.queryByText(/\bpts\b|Bronze/)).toBeNull();
  }
});

test('with the programme off there is no points card', async () => {
  points.mockResolvedValue({ ...SILVER, enabled: false });
  for (const ui of screens()) {
    await new Promise(r => setTimeout(r, 20));
    expect(ui.queryByText(/Silver|loaded right now/)).toBeNull();
  }
});
