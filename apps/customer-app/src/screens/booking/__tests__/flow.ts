/** Drives BookingScreen from a prefilled step 1 to the review step. */
import { fireEvent, type RenderAPI } from '@testing-library/react-native';

export const BOX_PREFILL = {
  kind: 'balikbayan' as const,
  from_name: 'Ana Sender', from_phone: '+971501234567',
  from_line: '12 Marina Walk', from_city: 'Dubai', from_zip: '00000', from_country: 'AE',
  to_name: 'Ben Receiver', to_phone: '+639171234567',
  to_line: '45 Rizal Street', to_city: 'Cebu', to_zip: '6000',
  weight_kg: 20, description: 'Clothes',
};

export const PARCEL_PREFILL = {
  ...BOX_PREFILL,
  kind: 'parcel' as const,
  from_line: '7 Ayala Avenue', from_city: 'Makati', from_zip: '1226', from_country: 'PH', to_country: 'PH',
  weight_kg: 2,
};

export const next = (ui: RenderAPI) => fireEvent.press(ui.getByText('Next →'));

export function typeDeclaredValue(ui: RenderAPI, value: string) {
  fireEvent.changeText(ui.getByPlaceholderText('e.g. 15000'), value);
}
