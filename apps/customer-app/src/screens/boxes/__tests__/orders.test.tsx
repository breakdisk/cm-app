/** The list and one order. */
import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { BoxOrdersScreen } from '../BoxOrdersScreen';
import { BoxOrderDetailScreen } from '../BoxOrderDetailScreen';
import { closeBoxOrder, getBoxOrder, listBoxOrders } from '../../../services/api/boxOrders';
import { ORDER } from './fixtures';

const mockNav = { navigate: jest.fn(), goBack: jest.fn() };
jest.mock('@react-navigation/native', () => ({ useNavigation: () => mockNav }));
jest.mock('../../../services/api/boxOrders', () => ({
  getBoxOrder: jest.fn(), listBoxOrders: jest.fn(), closeBoxOrder: jest.fn(), cancelBoxOrder: jest.fn(),
}));

beforeEach(() => jest.clearAllMocks());

test.each([
  ['packing_ordered', 'Packing on its way'], ['with_customer', 'Packing with you'], ['shipped', 'Shipped'],
  ['packing_failed', 'Packing not delivered'], ['cancelled', 'Cancelled'], ['closed', 'Closed'],
])('%s reads "%s", and opens', async (state, words) => {
  (listBoxOrders as jest.Mock).mockResolvedValue({ data: [{ ...ORDER, state }], total: 1 });
  const ui = render(<BoxOrdersScreen />);
  fireEvent.press(await ui.findByText(words));
  expect(mockNav.navigate).toHaveBeenCalledWith('BoxOrderDetail', { id: 'o1' });
});

test('an order can be made ready, or closed after a second yes', async () => {
  (getBoxOrder as jest.Mock).mockResolvedValue(ORDER);
  (closeBoxOrder as jest.Mock).mockResolvedValue(undefined);
  const ui = render(<BoxOrderDetailScreen route={{ params: { id: 'o1' } }} />);
  fireEvent.press(await ui.findByRole('button', { name: 'My box is ready' }));
  expect(mockNav.navigate).toHaveBeenCalledWith('BoxReady', { id: 'o1' });
  expect(ui.queryByRole('button', { name: 'Cancel order' })).toBeNull();
  expect(ui.getByText('Shipping price held until Sun 24 Jan')).toBeTruthy();
  fireEvent.press(ui.getByRole('button', { name: 'Close order' }));
  expect(closeBoxOrder).not.toHaveBeenCalled();
  fireEvent.press(ui.getByRole('button', { name: 'Yes, close it' }));
  await waitFor(() => expect(closeBoxOrder).toHaveBeenCalledWith('o1'));
});
