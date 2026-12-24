import axios, { AxiosInstance, AxiosError } from 'axios';
import * as SecureStore from 'expo-secure-store';

export interface ApiErrorResponse {
  status: number;
  message: string;
  data?: any;
}

export class ApiError extends Error {
  constructor(public status: number, message: string, public data?: any) {
    super(message);
    this.name = 'ApiError';
  }
}

/**
 * Counts sign-outs. A refresh that started before one must not store the token
 * it gets back, or it would sign the customer in again.
 */
let signOutCount = 0;

export function noteSignOut(): void {
  signOutCount += 1;
}

/** Work that spans several requests compares this to stay with one sign-in. */
export function signOutsSoFar(): number {
  return signOutCount;
}

export function createApiClient(baseURL: string): AxiosInstance {
  const client = axios.create({
    baseURL,
    timeout: 30000,
    headers: {
      'Content-Type': 'application/json',
    },
  });

  // Request interceptor: Add JWT token
  client.interceptors.request.use(
    async config => {
      // A request belongs to the sign-in it was made in. A retry comes through
      // here again, and must not go out with the next customer's token.
      const own = config as typeof config & { _signOuts?: number };
      own._signOuts ??= signOutCount;
      try {
        const token = await SecureStore.getItemAsync('auth_token');
        if (token) {
          config.headers.Authorization = `Bearer ${token}`;
        }
      } catch (error) {
        console.warn('Failed to read auth token:', error);
      }
      if (own._signOuts !== signOutCount) throw new ApiError(0, 'Signed out');
      return config;
    },
    error => Promise.reject(error)
  );

  // Response interceptor: Handle errors and retry
  const maxRetries = 3;

  client.interceptors.response.use(
    response => response,
    async (error: AxiosError) => {
      // Refused above, before it was sent.
      if ((error as unknown) instanceof ApiError) throw error;
      const config = error.config as any;

      // Retry on network errors (except 4xx/5xx) — retryCount is per-config to avoid
      // shared state across concurrent requests.
      if (!error.response) {
        config._retryCount = (config._retryCount ?? 0) + 1;
        if (config._retryCount <= maxRetries) {
          const delay = Math.pow(2, config._retryCount) * 1000;
          await new Promise(resolve => setTimeout(resolve, delay));
          return client(config);
        }
      }

      // Handle 401: refresh via the identity service, not this client.
      // _retry guards against re-entering on the refresh call itself.
      // Only for a request sent with an access token: a refused sign-in must not
      // bring back the session whose refresh token is still stored.
      if (error.response?.status === 401 && !config._retry && config.headers?.Authorization) {
        config._retry = true;
        const signOutsAtStart = signOutCount;
        try {
          const refreshToken = await SecureStore.getItemAsync('refresh_token');
          if (refreshToken) {
            // Always call the identity service — other clients (order, tracking)
            // don't have a /v1/auth/refresh endpoint and would cascade-loop.
            const identityClient = getIdentityClient();
            const response = await identityClient.post(
              '/v1/auth/refresh',
              { refresh_token: refreshToken },
              { _retry: true } as any, // skip interceptor on the refresh call itself
            );
            const token = response.data?.data?.access_token ?? response.data?.access_token;
            if (!token) throw new Error('No access token in refresh response');
            if (signOutCount !== signOutsAtStart) throw new Error('Signed out during refresh');
            await SecureStore.setItemAsync('auth_token', token);
            config.headers.Authorization = `Bearer ${token}`;
            return client(config);
          }
        } catch (refreshError) {
          console.error('Token refresh failed:', refreshError);
          // After a sign-out the store belongs to whoever signs in next.
          if (signOutCount === signOutsAtStart) {
            // The refresh token stays: signing out needs it to end the sign-in and
            // to stop this phone's notifications.
            await SecureStore.deleteItemAsync('auth_token');
          }
        }
      }

      // Transform error response — server returns { error: { code, message } }
      const status = error.response?.status ?? 0;
      const data = error.response?.data as any;
      const message = data?.error?.message ?? data?.message ?? error.message;
      throw new ApiError(status, message, data);
    }
  );

  return client;
}

// Lazy-loaded singleton instances for each service
let cachedIdentityClient: AxiosInstance | null = null;
let cachedOrderClient: AxiosInstance | null = null;
let cachedTrackingClient: AxiosInstance | null = null;
let cachedPodClient: AxiosInstance | null = null;
let cachedEngagementClient: AxiosInstance | null = null;

export function getIdentityClient(): AxiosInstance {
  if (!cachedIdentityClient) {
    cachedIdentityClient = createApiClient(process.env.EXPO_PUBLIC_IDENTITY_URL || process.env.EXPO_PUBLIC_API_URL || 'http://localhost:8001');
  }
  return cachedIdentityClient;
}

export function getOrderClient(): AxiosInstance {
  if (!cachedOrderClient) {
    cachedOrderClient = createApiClient(process.env.EXPO_PUBLIC_ORDER_INTAKE_URL || process.env.EXPO_PUBLIC_API_URL || 'http://localhost:8004');
  }
  return cachedOrderClient;
}

export function getTrackingClient(): AxiosInstance {
  if (!cachedTrackingClient) {
    cachedTrackingClient = createApiClient(process.env.EXPO_PUBLIC_DELIVERY_URL || process.env.EXPO_PUBLIC_API_URL || 'http://localhost:8007');
  }
  return cachedTrackingClient;
}

/** Proof of delivery — the delivery PIN (`/v1/otps`). */
export function getPodClient(): AxiosInstance {
  if (!cachedPodClient) {
    cachedPodClient = createApiClient(process.env.EXPO_PUBLIC_POD_URL || process.env.EXPO_PUBLIC_API_URL || 'http://localhost:8000');
  }
  return cachedPodClient;
}

let cachedPromotionsClient: AxiosInstance | null = null;

/** Promotions — offers and promo codes (`/v1/promotions/...`). */
export function getPromotionsClient(): AxiosInstance {
  if (!cachedPromotionsClient) {
    cachedPromotionsClient = createApiClient(process.env.EXPO_PUBLIC_PROMOTIONS_URL || process.env.EXPO_PUBLIC_API_URL || 'http://localhost:8022');
  }
  return cachedPromotionsClient;
}

/** Engagement — the job chat thread (`/v1/engagement/jobs/...`). */
export function getEngagementClient(): AxiosInstance {
  if (!cachedEngagementClient) {
    cachedEngagementClient = createApiClient(process.env.EXPO_PUBLIC_ENGAGEMENT_URL || process.env.EXPO_PUBLIC_API_URL || 'http://localhost:8003');
  }
  return cachedEngagementClient;
}

/**
 * Legacy fetch-based API request function for backward compatibility
 * with existing shipments and tracking modules
 */
const API_BASE = process.env.EXPO_PUBLIC_API_URL ?? 'http://localhost:8000';

interface RequestOptions {
  method?: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
  body?: unknown;
  token?: string;
  params?: Record<string, string | number | boolean | undefined>;
}

function buildUrl(path: string, params?: RequestOptions['params']): string {
  if (!params) return `${API_BASE}${path}`;
  const q = Object.entries(params)
    .filter(([, v]) => v !== undefined)
    .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(String(v))}`)
    .join('&');
  return q ? `${API_BASE}${path}?${q}` : `${API_BASE}${path}`;
}

export async function apiRequest<T>(
  path: string,
  options: RequestOptions = {}
): Promise<T> {
  const { method = 'GET', body, token, params } = options;

  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
  };
  if (token) headers['Authorization'] = `Bearer ${token}`;

  const response = await fetch(buildUrl(path, params), {
    method,
    headers,
    body: body ? JSON.stringify(body) : undefined,
  });

  if (!response.ok) {
    let errorData: { error?: { message?: string; code?: string } } = {};
    try {
      errorData = await response.json();
    } catch {
      // ignore
    }
    throw {
      message: errorData?.error?.message ?? `HTTP ${response.status}`,
      code: errorData?.error?.code ?? 'API_ERROR',
      status: response.status,
    };
  }

  if (response.status === 204) return undefined as unknown as T;
  return response.json() as Promise<T>;
}
