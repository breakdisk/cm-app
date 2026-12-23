import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { RebookNotice } from '../RebookNotice';
import { removeShipmentToRebook, getShipmentsAwaitingPrice, confirmQueuedPrice } from '../../db/sync';

jest.mock('../../db/sync', () => ({
  getShipmentsToRebook: jest.fn(async () => [{ id: 'old', recipientName: 'Ben', destination: 'Cebu' }]),
  removeShipmentToRebook: jest.fn(async () => {}),
  getShipmentsAwaitingPrice: jest.fn(async () => []),
  confirmQueuedPrice: jest.fn(async () => {}),
  removeQueuedPrice: jest.fn(async () => {}),
  onQueueChanged: jest.fn(() => () => {}),
}));
jest.mock('../../services/api/auth', () => ({ getStoredCustomerId: jest.fn(async () => 'c1') }));

test('an old offline booking is shown to book again, until removed', async () => {
  const ui = render(<RebookNotice />);
  expect(await ui.findByText('Not sent. Please book again.')).toBeTruthy();
  fireEvent.press(ui.getByText('Remove'));
  await waitFor(() => expect(ui.queryByText('Not sent. Please book again.')).toBeNull());
  expect(removeShipmentToRebook).toHaveBeenCalledWith('old', 'c1');
});

test('a queued booking with a new price is sent only when confirmed', async () => {
  (getShipmentsAwaitingPrice as jest.Mock).mockResolvedValueOnce([{
    id: 'p', recipientName: 'Ana', destination: 'Davao', fee: 95, currency: 'PHP',
    requestJson: '{"expected_fee_cents":8500}',
  }]);
  const ui = render(<RebookNotice />);
  expect(await ui.findByText(/It is now ₱95.00 \(you saw ₱85.00\)/)).toBeTruthy();
  expect(confirmQueuedPrice).not.toHaveBeenCalled();
  fireEvent.press(ui.getByText('Book for ₱95.00'));
  await waitFor(() => expect(confirmQueuedPrice).toHaveBeenCalledWith('p', 'c1'));
});
