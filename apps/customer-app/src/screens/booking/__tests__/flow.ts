/** Drives BookingScreen from a prefilled step 1 to the review step. */
import { fireEvent, type RenderAPI } from '@testing-library/react-native';

/** services/api/price with a server that always answers ₱105.00. */
export const mockPriceApi = () => ({
  ...jest.requireActual('../../../services/api/price'),
  getPrice: jest.fn(async () => ({
    amount_cents: 10_500, currency: 'PHP', gross_cents: 10_500, rows: [],
    tier_discount_cents: 0, points_discount_cents: 0, points_spent: 0,
  })),
});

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

/** The book button works once the review step has a price. */
export async function pressBook(ui: RenderAPI, label: string) {
  await ui.findByText('Total');
  fireEvent.press(ui.getByText(label));
}

/** useBoxOffers for suites that are not about partners: nothing asked, nothing held. */
export const mockNoOffers = () => ({
  offerKey: () => '',
  useBoxOffers: () => ({
    status: 'off', offers: [], reason: null, chosen: null, notice: null, askProvince: false,
    blocked: false, choose: () => {}, retry: () => {}, reset: () => {},
  }),
});
