/**
 * Push notifications service — request permissions, fetch Expo push token,
 * and register it with the identity service.
 *
 * Call `registerForPushNotifications()` after successful login.
 * Call `unregisterPushToken()` on logout.
 */
import * as Notifications from 'expo-notifications';
import * as SecureStore from 'expo-secure-store';
import * as Device from 'expo-device';
import Constants, { ExecutionEnvironment } from 'expo-constants';
import { Platform } from 'react-native';
import { getIdentityClient } from './api/client';
import { navigationRef } from '../navigation/navigationRef';
import { IS_MOVE_APP } from '../config/variant';
import { homeLink, linkTarget } from './api/inbox';

const STORED_PUSH_TOKEN_KEY = 'push_token';
const isExpoGo = Constants.executionEnvironment === ExecutionEnvironment.StoreClient;

if (!isExpoGo) {
  Notifications.setNotificationHandler({
    handleNotification: async () => ({
      shouldShowAlert: true,
      shouldPlaySound: true,
      shouldSetBadge: true,
      shouldShowBanner: true,
      shouldShowList: true,
    }),
  });

  // Navigate to InvoiceDetailScreen when user taps a payment receipt push notification.
  // The engagement service sets data.deep_link = "logisticos://invoices/{id}" on invoice.generated events.
  Notifications.addNotificationResponseReceivedListener((response) => {
    const data = response.notification.request.content.data as Record<string, unknown>;
    const deepLink = data?.deep_link as string | undefined;
    if (!deepLink) return;

    // A home move: a waitlist window held for them, or an addendum to approve.
    const home = IS_MOVE_APP ? homeLink(deepLink) : null;
    if (home) {
      if (navigationRef.isReady()) {
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        (navigationRef as any).navigate('Main', { screen: home.screen, params: home.params });
      }
      return;
    }

    // The Move app's own screens: a tier upgrade opens Offers, a campaign
    // opens whatever it links to. `Main` is the Move stack in this variant.
    const moveScreen = IS_MOVE_APP ? linkTarget(deepLink) : null;
    if (moveScreen && moveScreen !== 'Support') {
      if (navigationRef.isReady()) {
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        (navigationRef as any).navigate('Main', { screen: moveScreen });
      }
      return;
    }

    const invoiceMatch = deepLink.match(/^logisticos:\/\/invoices\/([^/]+)$/);
    if (invoiceMatch) {
      const invoiceId = invoiceMatch[1];
      if (navigationRef.isReady()) {
        // Navigate through nested stacks: RootStack → Main → InvoiceDetail
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        (navigationRef as any).navigate('Main', {
          screen: 'InvoiceDetail',
          params: { id: invoiceId },
        });
      }
      return;
    }

    // A human operator answered an escalated AI support chat. The engagement
    // service sets data.deep_link = "logisticos://support/{session_id}" on
    // AGENT_ESCALATION_RESOLVED. The Support screen re-reads the stored session
    // on focus, so we only need to land the user on the tab.
    if (/^logisticos:\/\/support(\/|$)/.test(deepLink)) {
      if (navigationRef.isReady()) {
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        (navigationRef as any).navigate('Main', { screen: 'Support' });
      }
    }
  });
}

async function getExpoPushToken(): Promise<string | null> {
  if (isExpoGo) {
    console.log('Push notifications unavailable in Expo Go (SDK 53+). Use a development build.');
    return null;
  }
  if (!Device.isDevice) {
    console.log('Push notifications require a physical device');
    return null;
  }

  const { status: existing } = await Notifications.getPermissionsAsync();
  let finalStatus = existing;

  if (existing !== 'granted') {
    const { status } = await Notifications.requestPermissionsAsync();
    finalStatus = status;
  }

  if (finalStatus !== 'granted') {
    console.log('Push notification permission denied');
    return null;
  }

  if (Platform.OS === 'android') {
    await Notifications.setNotificationChannelAsync('default', {
      name: 'default',
      importance: Notifications.AndroidImportance.MAX,
      vibrationPattern: [0, 250, 250, 250],
      lightColor: '#00E5FF',
    });
  }

  try {
    const projectId = process.env.EXPO_PUBLIC_EAS_PROJECT_ID;
    const tokenResult = projectId
      ? await Notifications.getExpoPushTokenAsync({ projectId })
      : await Notifications.getExpoPushTokenAsync();
    return tokenResult.data;
  } catch (err) {
    console.error('Failed to get Expo push token:', err);
    return null;
  }
}

/**
 * Request permissions, obtain the Expo push token, and POST it to the identity service.
 * Safe to call multiple times — the backend upserts on `(tenant_id, token)`.
 */
export async function registerForPushNotifications(): Promise<string | null> {
  const token = await getExpoPushToken();
  if (!token) return null;

  try {
    const client = getIdentityClient();
    await client.post('/v1/push-tokens', {
      token,
      platform: Platform.OS === 'ios' ? 'ios' : 'android',
      app: 'customer',
      device_id: Device.osInternalBuildId ?? Device.modelId ?? null,
    });
    console.log('Push token registered with backend');

    try {
      const SecureStore = await import('expo-secure-store');
      await SecureStore.setItemAsync(STORED_PUSH_TOKEN_KEY, token);
    } catch {}

    return token;
  } catch (err) {
    console.error('Failed to register push token with backend:', err);
    return null;
  }
}

/**
 * Delete the push token from the backend. Call on logout.
 */
export async function unregisterPushToken(): Promise<void> {
  try {
    // Both read at once: sign-out runs alongside this and clears the session,
    // without waiting on the network, so the access token has to be taken now.
    const [token, accessToken] = await Promise.all([
      SecureStore.getItemAsync(STORED_PUSH_TOKEN_KEY),
      SecureStore.getItemAsync('auth_token'),
    ]);
    if (!token) return;

    const client = getIdentityClient();
    await client.delete('/v1/push-tokens', {
      data: { token },
      headers: accessToken ? { Authorization: `Bearer ${accessToken}` } : undefined,
    });
    await SecureStore.deleteItemAsync(STORED_PUSH_TOKEN_KEY);
    console.log('Push token deleted from backend');
  } catch (err) {
    console.error('Failed to unregister push token:', err);
  }
}
