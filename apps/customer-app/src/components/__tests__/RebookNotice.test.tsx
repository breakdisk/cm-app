import React from 'react';
import { fireEvent, render, waitFor } from '@testing-library/react-native';
import { RebookNotice } from '../RebookNotice';
import { removeShipmentToRebook } from '../../db/sync';

jest.mock('../../db/sync', () => ({
  getShipmentsToRebook: jest.fn(async () => [{ id: 'old', recipientName: 'Ben', destination: 'Cebu' }]),
  removeShipmentToRebook: jest.fn(async () => {}),
}));
jest.mock('../../services/api/auth', () => ({ getStoredCustomerId: jest.fn(async () => 'c1') }));

test('an old offline booking is shown to book again, until removed', async () => {
  const ui = render(<RebookNotice />);
  expect(await ui.findByText('Not sent. Please book again.')).toBeTruthy();
  fireEvent.press(ui.getByText('Remove'));
  await waitFor(() => expect(ui.queryByText('Not sent. Please book again.')).toBeNull());
  expect(removeShipmentToRebook).toHaveBeenCalledWith('old', 'c1');
});
