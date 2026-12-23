/**
 * A phone that signed out must stop being notified for that customer, including
 * when the sign-out lands while the registration is still on its way.
 */
import * as SecureStore from "expo-secure-store";

import { signOut } from "@/api/auth";
import { registerForPush } from "@/api/push";

jest.mock("expo-secure-store", () => {
  const store = new Map<string, string>();
  return {
    getItemAsync: jest.fn(async (k: string) => store.get(k) ?? null),
    setItemAsync: jest.fn(async (k: string, v: string) => {
      store.set(k, v);
    }),
    deleteItemAsync: jest.fn(async (k: string) => {
      store.delete(k);
    }),
  };
});
jest.mock("expo-device", () => ({ isDevice: true, osInternalBuildId: "build-1" }));
jest.mock("expo-notifications", () => ({
  getPermissionsAsync: jest.fn(async () => ({ status: "granted" })),
  requestPermissionsAsync: jest.fn(async () => ({ status: "granted" })),
  getExpoPushTokenAsync: jest.fn(async () => ({ data: "push-1" })),
}));

const fetchMock = jest.fn();
const ok = { ok: true, status: 200 };

/** "METHOD /path bearer", in the order the requests went out. */
const sent = () =>
  fetchMock.mock.calls.map(([url, init]) =>
    [init.method, new URL(url).pathname, init.headers.Authorization]
      .filter(Boolean)
      .join(" "),
  );

const tick = () => new Promise((resolve) => setImmediate(resolve));

async function signIn(jwt: string, refresh: string) {
  await SecureStore.setItemAsync("auth_token", jwt);
  await SecureStore.setItemAsync("refresh_token", refresh);
}

/** Holds the first registration's answer back. */
function holdFirstRegistration() {
  let answer!: (r: unknown) => void;
  let fail!: (e: unknown) => void;
  fetchMock.mockImplementationOnce(
    () =>
      new Promise((resolve, reject) => {
        answer = resolve;
        fail = reject;
      }),
  );
  return { answer: () => answer(ok), fail: () => fail(new TypeError("Aborted")) };
}

beforeEach(async () => {
  fetchMock.mockReset().mockResolvedValue(ok);
  global.fetch = fetchMock as unknown as typeof fetch;
  await SecureStore.deleteItemAsync("push_token");
  await signIn("access-1", "refresh-1");
});

it("sends the registered token with the sign-out and forgets it", async () => {
  await registerForPush();
  await expect(SecureStore.getItemAsync("push_token")).resolves.toBe("push-1");

  await signOut();

  const [, init] = fetchMock.mock.calls[1];
  expect(JSON.parse(init.body)).toEqual({ refresh_token: "refresh-1", push_token: "push-1" });
  await expect(SecureStore.getItemAsync("push_token")).resolves.toBeNull();
});

it("finishes signing out offline", async () => {
  await registerForPush();
  fetchMock.mockRejectedValue(new TypeError("Network request failed"));

  await expect(signOut()).resolves.toBeUndefined();

  await expect(SecureStore.getItemAsync("push_token")).resolves.toBeNull();
  await expect(SecureStore.getItemAsync("refresh_token")).resolves.toBeNull();
});

it("does not register when signed out before the request leaves", async () => {
  const registering = registerForPush();
  await signOut();

  await expect(registering).resolves.toBe(false);
  expect(sent()).toEqual(["POST /v1/auth/logout"]);
});

it.each(["answer", "fail"] as const)(
  "removes a registration signed out of while in flight (%s)",
  async (outcome) => {
    const held = holdFirstRegistration();
    const registering = registerForPush();
    await tick();

    await signOut();
    held[outcome]();

    await expect(registering).resolves.toBe(false);
    expect(sent()).toEqual([
      "POST /v1/push-tokens Bearer access-1",
      "POST /v1/auth/logout",
      "DELETE /v1/push-tokens Bearer access-1",
    ]);
    expect(JSON.parse(fetchMock.mock.calls[2][1].body)).toEqual({ token: "push-1" });
    await expect(SecureStore.getItemAsync("push_token")).resolves.toBeNull();
  },
);

it("registers a new sign-in only after the old one has been removed", async () => {
  const held = holdFirstRegistration();
  const old = registerForPush();
  await tick();
  await signOut();
  await signIn("access-2", "refresh-2");

  const next = registerForPush();
  await tick();
  held.answer();

  await expect(old).resolves.toBe(false);
  await expect(next).resolves.toBe(true);
  // The same customer signing in again has the same server row, so a DELETE
  // arriving after the new POST would remove it.
  expect(sent()).toEqual([
    "POST /v1/push-tokens Bearer access-1",
    "POST /v1/auth/logout",
    "DELETE /v1/push-tokens Bearer access-1",
    "POST /v1/push-tokens Bearer access-2",
  ]);
  await expect(SecureStore.getItemAsync("push_token")).resolves.toBe("push-1");
});

it("names the token at sign-out when the registration's answer was lost", async () => {
  fetchMock.mockRejectedValueOnce(new TypeError("Network request failed"));
  await expect(registerForPush()).resolves.toBe(false);

  await signOut();

  const [, init] = fetchMock.mock.calls[1];
  expect(JSON.parse(init.body)).toEqual({ refresh_token: "refresh-1", push_token: "push-1" });
});

it("sends nothing when signed out while the token was being stored", async () => {
  const store = SecureStore.setItemAsync as jest.Mock;
  const write = store.getMockImplementation() as (k: string, v: string) => Promise<void>;
  store.mockImplementationOnce(async (k: string, v: string) => {
    await write(k, v);
    await signOut();
  });

  await expect(registerForPush()).resolves.toBe(false);

  expect(sent()).toEqual(["POST /v1/auth/logout"]);
  await expect(SecureStore.getItemAsync("push_token")).resolves.toBeNull();
});

it("does not throw when the removal fails", async () => {
  const held = holdFirstRegistration();
  const registering = registerForPush();
  await tick();
  await signOut();
  fetchMock.mockRejectedValue(new TypeError("Network request failed"));
  held.answer();

  await expect(registering).resolves.toBe(false);
});
