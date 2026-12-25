/** The standard app's way to "Do you need a box?". */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { HomeScreen } from '../HomeScreen';
import { listBoxOrders } from '../../../services/api/boxOrders';

jest.mock('../../../store/hooks', () => ({ useAppSelector: () => ({ name: 'Ana' }) }));
jest.mock('../../../hooks/useShipments', () => ({ useShipments: () => ({ list: [], loading: false }) }));
jest.mock('../../../hooks/usePoints', () => ({ usePoints: () => ({ points: null, failed: false }) }));
jest.mock('../LoyaltyBanner', () => () => null);
jest.mock('../../../services/api/boxOrders', () => ({ listBoxOrders: jest.fn() }));

const navigation = { navigate: jest.fn() };
const list = listBoxOrders as jest.Mock;

test('Balikbayan Box opens the booking as a balikbayan box', async () => {
  list.mockResolvedValue({ data: [], total: 0 });
  const ui = render(<HomeScreen navigation={navigation} />);
  fireEvent.press(await ui.findByText('Balikbayan Box'));
  expect(navigation.navigate).toHaveBeenCalledWith('Book', {
    prefill: expect.objectContaining({ kind: 'balikbayan' }),
  });
});

test('an older server keeps the home screen as it was', async () => {
  list.mockReset().mockResolvedValue(null);
  const ui = render(<HomeScreen navigation={navigation} />);
  await waitFor(() => expect(list).toHaveBeenCalled());
  expect(ui.queryByText('Balikbayan Box')).toBeNull();
});
