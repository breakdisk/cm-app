/**
 * Counts checkouts opened and ordered (`/v1/shipments/checkout-steps`).
 * Sent in the background and dropped on any failure: ordering never waits for it.
 */
import NetInfo from '@react-native-community/netinfo';
import * as SecureStore from 'expo-secure-store';
import { getOrderClient } from './api/client';

export type CheckoutScreen = 'packing_order' | 'box_ready' | 'box_booking' | 'parcel_booking';

/** A random v4 id. It only tells checkouts apart, so `Math.random` is enough. */
const uuid = () => 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (c) => {
  const r = Math.floor(Math.random() * 16);
  return (c === 'x' ? r : (r % 4) + 8).toString(16);
});

async function send(body: object): Promise<void> {
  try {
    if ((await NetInfo.fetch()).isConnected === false) return;
    // No token: demo mode.
    if (!(await SecureStore.getItemAsync('auth_token'))) return;
    await getOrderClient().post('/v1/shipments/checkout-steps', body);
  } catch {
    // A count is never worth a failure.
  }
}

/** One checkout: each step is sent once. Another order needs another checkout. */
export function startCheckout(screen: CheckoutScreen) {
  const checkout_id = uuid();
  const done = new Set<string>();
  const step = (name: 'opened' | 'ordered', extra?: object) => {
    if (done.has(name)) return;
    done.add(name);
    void send({ checkout_id, screen, step: name, ...extra });
  };
  return {
    opened: () => step('opened'),
    ordered: ({ currency, totalCents }: { currency: string; totalCents?: number }) =>
      step('ordered', { currency, total_cents: totalCents }),
  };
}
