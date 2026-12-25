/**
 * Auth service — uses the identity service's OTP endpoints.
 * POST /v1/auth/otp/send  → sends a 6-digit OTP to the phone
 * POST /v1/auth/otp/verify → verifies OTP, auto-registers if needed, returns JWT
 *
 * The customer selects a logistics provider (tenant slug) before signing in —
 * every shipment they create is scoped to that provider's tenant. The merchant
 * managing that tenant sees the customer's bookings in their portal.
 */
import * as SecureStore from 'expo-secure-store';
import { getIdentityClient, noteSignOut } from './client';
import { clearCachedTenant } from './tenant';

const PROVIDER_SLUG_KEY = 'provider_slug';
/** The phone's push token, kept so that signing out can name it. */
export const PUSH_TOKEN_KEY = 'push_token';
// Strip any 'draft-' slug baked in at build time — those are EAS/build-system
// artefacts and must never be treated as a real tenant slug.
const _rawSlug = process.env.EXPO_PUBLIC_TENANT_SLUG ?? '';
export const DEFAULT_PROVIDER_SLUG = _rawSlug.startsWith('draft-') ? '' : _rawSlug;

export interface AuthResponse {
  token: string;
  refreshToken: string;
  customerId: string;
  name: string;
  email: string;
}

/** The number signs in to an account that is not a customer's. */
export class NotACustomerError extends Error {
  constructor() {
    super('This number belongs to a driver or staff account. Sign in with a different number.');
    this.name = 'NotACustomerError';
  }
}

/** False only when the token names its roles and customer is not one of them. */
function mayBeCustomer(accessToken: string): boolean {
  try {
    const payload = accessToken.split('.')[1]!.replace(/-/g, '+').replace(/_/g, '/');
    const { roles } = JSON.parse(atob(payload));
    return !Array.isArray(roles) || roles.length === 0 || roles.includes('customer');
  } catch {
    return true;
  }
}

function normalizeSlug(slug: string): string {
  return slug.trim().toLowerCase();
}

/**
 * Request an OTP for the given phone number against a specific logistics
 * provider's tenant. The slug is what the merchant gave the customer (a code
 * on their invoice, a tracking page, a deep link, etc.).
 */
export async function verifyPhone(phone: string, providerSlug: string): Promise<void> {
  const slug = normalizeSlug(providerSlug);
  if (!slug) throw new Error('Provider code is required.');

  const client = getIdentityClient();
  await client.post('/v1/auth/otp/send', {
    phone_number: phone,
    tenant_slug:  slug,
    role:         'customer',
  });
}

/**
 * Verify the OTP and obtain JWT tokens for the selected provider.
 * The identity service auto-registers the customer on that tenant if needed.
 */
export async function verifyOTP(phone: string, otp: string, providerSlug: string): Promise<AuthResponse> {
  const slug = normalizeSlug(providerSlug);
  if (!slug) throw new Error('Provider code is required.');

  const client = getIdentityClient();

  const response = await client.post<{ data: {
    access_token:  string;
    refresh_token: string;
    driver_id:     string;   // actually the user ID — shared field name with driver app
    tenant_id:     string;
    expires_in:    number;
    token_type:    string;
  } }>('/v1/auth/otp/verify', {
    phone_number: phone,
    otp_code:     otp,
    tenant_slug:  slug,
    role:         'customer',
  });

  const { access_token, refresh_token, driver_id } = response.data.data;
  // A phone number has one account per company, and the server signs in to it
  // whichever app asks. With a driver's, every price and booking is refused.
  if (!mayBeCustomer(access_token)) throw new NotACustomerError();

  await SecureStore.setItemAsync('auth_token',      access_token);
  await SecureStore.setItemAsync('refresh_token',   refresh_token);
  await SecureStore.setItemAsync('customer_phone', phone);
  await SecureStore.setItemAsync('customer_id',    driver_id);
  await SecureStore.setItemAsync(PROVIDER_SLUG_KEY, slug);

  const digits = phone.replace(/\D/g, '');

  return {
    token:        access_token,
    refreshToken: refresh_token,
    customerId:   driver_id,
    name:         '',
    email:        `${digits}@customer.logisticos.app`,
  };
}

/**
 * Load the previously-selected provider slug so the sign-in screen can
 * prefill it on relaunch. Returns the `EXPO_PUBLIC_TENANT_SLUG` build-time
 * default when nothing has been persisted yet (useful for dev builds).
 */
export async function getStoredProviderSlug(): Promise<string> {
  try {
    const stored = await SecureStore.getItemAsync(PROVIDER_SLUG_KEY);
    // Discard transient draft slugs written by the Firebase auth bridge
    if (stored && !stored.startsWith('draft-')) return stored;
    // Clean up the stale draft slug so it never pre-fills the provider field
    if (stored?.startsWith('draft-')) {
      await SecureStore.deleteItemAsync(PROVIDER_SLUG_KEY).catch(() => {});
    }
  } catch {/* fall through */}
  return DEFAULT_PROVIDER_SLUG;
}

const SIGN_OUT_TIMEOUT_MS = 5000;

/**
 * Tell the server to end this sign-in and to stop notifying this phone. Best
 * effort and never awaited: the phone signs out whether or not the server hears
 * of it. The refresh token is what authorises both, so an expired access token
 * does not matter.
 *
 * Plain `fetch`, not the identity client, whose interceptors retry and answer a
 * 401 by refreshing.
 */
function endServerSession(refreshToken: string, pushToken: string | null): void {
  const base = process.env.EXPO_PUBLIC_IDENTITY_URL || process.env.EXPO_PUBLIC_API_URL || 'http://localhost:8001';
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), SIGN_OUT_TIMEOUT_MS);
  void (async () => {
    try {
      await fetch(`${base}/v1/auth/logout`, {
        method:  'POST',
        headers: { 'Content-Type': 'application/json' },
        body:    JSON.stringify({ refresh_token: refreshToken, push_token: pushToken ?? undefined }),
        signal:  controller.signal,
      });
    } catch {
      // Offline or timed out. Nothing to tell the customer.
    } finally {
      clearTimeout(timer);
    }
  })();
}

export async function logout(): Promise<void> {
  noteSignOut();
  // Read before the store is cleared.
  const [refreshToken, pushToken] = await Promise.all([
    SecureStore.getItemAsync('refresh_token').catch(() => null),
    SecureStore.getItemAsync(PUSH_TOKEN_KEY).catch(() => null),
  ]);
  if (refreshToken) endServerSession(refreshToken, pushToken);
  try {
    await SecureStore.deleteItemAsync('auth_token');
    await SecureStore.deleteItemAsync('refresh_token');
    await SecureStore.deleteItemAsync(PUSH_TOKEN_KEY);
    await SecureStore.deleteItemAsync('customer_id');
    await SecureStore.deleteItemAsync('customer_phone');
    await SecureStore.deleteItemAsync(PROVIDER_SLUG_KEY);
    clearCachedTenant();
  } finally {
    // Again: what started while the store was being cleared may have read the old
    // account, and must not go on into the next sign-in.
    noteSignOut();
  }
}

export async function getStoredToken(): Promise<string | null> {
  try {
    return await SecureStore.getItemAsync('auth_token');
  } catch {
    return null;
  }
}

export async function getStoredCustomerId(): Promise<string | null> {
  try {
    return await SecureStore.getItemAsync('customer_id');
  } catch {
    return null;
  }
}
