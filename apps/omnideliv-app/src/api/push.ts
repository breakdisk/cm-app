/**
 * Push registration.
 *
 * Order notifications currently fail with `no push tokens registered for user …`
 * — engagement builds and records the message correctly and there is simply
 * nowhere to send it. This is the missing half.
 *
 * Registration happens after sign-in, not at launch: the token is stored
 * against a user, so asking before there is one would either fail or attach the
 * device to nobody.
 */
import * as Device from "expo-device";
import * as Notifications from "expo-notifications";
import * as SecureStore from "expo-secure-store";
import { Platform } from "react-native";

import { PUSH_TOKEN_KEY, currentToken, signOuts } from "./auth";

const AUTH_BASE =
  process.env.EXPO_PUBLIC_GATEWAY_API ?? "http://localhost:8000";

const TIMEOUT_MS = 10000;

/** Add or remove this phone's token. */
async function pushTokens(method: "POST" | "DELETE", jwt: string, body: unknown): Promise<Response> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), TIMEOUT_MS);
  try {
    return await fetch(`${AUTH_BASE}/v1/push-tokens`, {
      method,
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${jwt}`,
      },
      body: JSON.stringify(body),
      signal: controller.signal,
    });
  } finally {
    clearTimeout(timer);
  }
}

/**
 * One registration at a time: the removal of one that was signed out of must
 * reach the server before the next sign-in registers the same phone.
 */
let queue: Promise<unknown> = Promise.resolve();

/**
 * Ask for permission, get a token, and hand it to identity.
 *
 * Never throws. A customer who declines notifications, or a simulator with no
 * push support, must still be able to order — this is an enhancement to the
 * order flow, not a step in it. Returns whether a token was registered so a
 * caller can decide whether to explain what they will miss.
 */
export function registerForPush(): Promise<boolean> {
  // Counted at the call, so a sign-out while waiting in the queue counts too.
  const signOutsAtStart = signOuts();
  const run = queue.then(() => register(signOutsAtStart));
  queue = run;
  return run;
}

async function register(signOutsAtStart: number): Promise<boolean> {
  const signedOut = () => signOuts() !== signOutsAtStart;
  try {
    // Simulators cannot receive push. Bail before prompting, so nobody sees a
    // permission dialog that could never lead anywhere.
    if (!Device.isDevice) return false;

    const existing = await Notifications.getPermissionsAsync();
    let status = existing.status;
    if (status !== "granted") {
      status = (await Notifications.requestPermissionsAsync()).status;
    }
    if (status !== "granted") return false;

    const { data: token } = await Notifications.getExpoPushTokenAsync();
    if (!token) return false;

    const jwt = await currentToken();
    if (!jwt || signedOut()) return false;

    // Stored before the request: the server can record the token and the answer
    // still be lost, and sign-out has to name it then too. Naming one that was
    // never recorded removes nothing.
    await SecureStore.setItemAsync(PUSH_TOKEN_KEY, token);
    if (signedOut()) {
      // No newer sign-in can have written it: registrations are queued.
      await SecureStore.deleteItemAsync(PUSH_TOKEN_KEY);
      return false;
    }

    let registered = false;
    try {
      const res = await pushTokens("POST", jwt, {
        token,
        platform: Platform.OS,
        // "customer", matching the app column identity keys tokens on. A driver
        // value here would deliver a customer's order updates to the wrong app.
        app: "customer",
        device_id: Device.osInternalBuildId ?? undefined,
      });
      registered = res.ok;
    } finally {
      // Signed out while the request was out. The sign-out may have reached the
      // server first, and a request that failed may still have got there.
      if (signedOut()) await pushTokens("DELETE", jwt, { token });
    }
    return registered && !signedOut();
  } catch {
    // Swallowed on purpose, with the same reasoning: nothing here is worth
    // blocking an order over.
    return false;
  }
}
