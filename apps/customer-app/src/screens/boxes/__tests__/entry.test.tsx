/** "Do you need a box?" is asked only when a partner can bring one. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BookingEntry } from '../BookingEntry';
import { getPackingOffers } from '../../../services/api/boxOrders';
import { getMyTenant } from '../../../services/api/tenant';
import { PARTNER } from './fixtures';

const mockNavigate = jest.fn();
let mockConnected = true;
jest.mock('@react-navigation/native', () => ({ useNavigation: () => ({ navigate: mockNavigate, goBack: jest.fn() }) }));
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: mockConnected }) }));
jest.mock('../../booking/BookingScreen', () => ({
  BookingScreen: () => { const { Text } = require('react-native'); return <Text>the booking</Text>; },
}));
jest.mock('../../../services/api/boxOrders', () => ({ getPackingOffers: jest.fn() }));
jest.mock('../../../services/api/tenant', () => ({ getMyTenant: jest.fn(async () => ({ currency: 'AED' })) }));

const offers = getPackingOffers as jest.Mock;
const BOX = { params: { prefill: { kind: 'balikbayan', from_city: 'Dubai' } } };

beforeEach(() => { jest.clearAllMocks(); mockConnected = true; offers.mockReset().mockResolvedValue([PARTNER]); });

test('a box is asked about, and each answer goes its own way', async () => {
  const ui = render(<BookingEntry route={BOX} />);
  fireEvent.press(await ui.findByText('Yes, bring me packing'));
  expect(mockNavigate).toHaveBeenCalledWith('BoxOrder', { prefill: BOX.params.prefill });
  expect(offers).toHaveBeenCalledWith({ country_code: 'AE', city: 'Dubai' });
  fireEvent.press(ui.getByText('No, my box is ready'));
  expect(ui.getByText('the booking')).toBeTruthy();
});

test.each([
  ['an older server', () => offers.mockResolvedValue(null)],
  ['no partner with packing', () => offers.mockResolvedValue([])],
  ['no connection', () => { mockConnected = false; }],
  ['an unknown country', () => (getMyTenant as jest.Mock).mockResolvedValueOnce({ currency: null })],
])('%s goes straight to the booking', async (_, arrange) => {
  arrange();
  const ui = render(<BookingEntry route={BOX} />);
  expect(await ui.findByText('the booking')).toBeTruthy();
  expect(ui.queryByText('Yes, bring me packing')).toBeNull();
});

test('a parcel is not asked about', () => {
  const ui = render(<BookingEntry route={{ params: { prefill: { kind: 'parcel' } } }} />);
  expect(ui.getByText('the booking')).toBeTruthy();
  expect(offers).not.toHaveBeenCalled();
});

test('a failed check says so, and can be tried again or left', async () => {
  offers.mockRejectedValueOnce(new Error('x')).mockRejectedValueOnce(new Error('x'));
  const ui = render(<BookingEntry route={BOX} />);
  expect(ui.queryByText('Do you need a box?')).toBeNull();
  fireEvent.press(await ui.findByText('Try again'));
  fireEvent.press(await ui.findByText('Try again'));
  expect(await ui.findByText('Yes, bring me packing')).toBeTruthy();
  expect(offers).toHaveBeenCalledTimes(3);

  offers.mockRejectedValue(new Error('x'));
  const other = render(<BookingEntry route={{ params: { prefill: { kind: 'balikbayan', from_city: 'Ajman' } } }} />);
  fireEvent.press(await other.findByText('Continue, my box is ready'));
  expect(other.getByText('the booking')).toBeTruthy();
});

test('a server that does not answer is not waited for', async () => {
  jest.useFakeTimers();
  offers.mockReturnValue(new Promise(() => {}));
  const ui = render(<BookingEntry route={BOX} />);
  await jest.advanceTimersByTimeAsync(5000);
  await waitFor(() => expect(ui.getByText('Try again')).toBeTruthy());
  jest.useRealTimers();
});
