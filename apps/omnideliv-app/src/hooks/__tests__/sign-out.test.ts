/**
 * Signing out ends the sign-in on the server too, without ever waiting for it.
 */
import * as SecureStore from "expo-secure-store";

import { isSignedIn, loadSession, refreshSession, signOut } from "@/api/auth";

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

const fetchMock = jest.fn();

beforeEach(async () => {
  fetchMock.mockReset().mockResolvedValue({ ok: true, status: 204 });
  global.fetch = fetchMock as unknown as typeof fetch;
  await SecureStore.setItemAsync("auth_token", "access-1");
  await SecureStore.setItemAsync("refresh_token", "refresh-1");
  await loadSession();
});

afterEach(() => jest.useRealTimers());

async function expectSignedOut() {
  expect(isSignedIn()).toBe(false);
  await expect(SecureStore.getItemAsync("auth_token")).resolves.toBeNull();
  await expect(SecureStore.getItemAsync("refresh_token")).resolves.toBeNull();
}

describe("signOut", () => {
  it("sends the stored refresh token to the server", async () => {
    await signOut();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toMatch(/\/v1\/auth\/logout$/);
    expect(init.method).toBe("POST");
    expect(JSON.parse(init.body)).toEqual({ refresh_token: "refresh-1" });
    expect(init.headers).not.toHaveProperty("Authorization");
    await expectSignedOut();
  });

  it("does not wait for the server, and gives up after five seconds", async () => {
    jest.useFakeTimers();
    fetchMock.mockReturnValue(new Promise(() => {}));

    await signOut();

    await expectSignedOut();
    const { signal } = fetchMock.mock.calls[0][1];
    jest.advanceTimersByTime(4_999);
    expect(signal.aborted).toBe(false);
    jest.advanceTimersByTime(1);
    expect(signal.aborted).toBe(true);
  });

  it.each([
    ["offline", () => Promise.reject(new TypeError("Network request failed"))],
    ["a server without the route", () => Promise.resolve({ ok: false, status: 404 })],
    ["a server that could not record it", () => Promise.resolve({ ok: false, status: 503 })],
  ])("signs out when %s", async (_name, response) => {
    fetchMock.mockImplementation(response);

    await expect(signOut()).resolves.toBeUndefined();

    await expectSignedOut();
  });

  it("calls nothing when there is no refresh token", async () => {
    await SecureStore.deleteItemAsync("refresh_token");

    await signOut();

    expect(fetchMock).not.toHaveBeenCalled();
    await expectSignedOut();
  });
});

describe("a refresh and a sign-out that overlap", () => {
  /** Holds the refresh answer back so sign-out can land in between. */
  function heldRefresh() {
    let answer!: (r: unknown) => void;
    let asked!: () => void;
    const sent = new Promise<void>((resolve) => (asked = resolve));
    fetchMock.mockImplementation((url: string) => {
      if (!url.endsWith("/v1/auth/refresh")) {
        return Promise.resolve({ ok: true, status: 204 });
      }
      asked();
      return new Promise((resolve) => (answer = resolve));
    });
    return { sent, answer: (r: unknown) => answer(r) };
  }

  it("does not restore the session", async () => {
    const held = heldRefresh();
    const refreshing = refreshSession();
    await held.sent;

    await signOut();
    held.answer({
      ok: true,
      status: 200,
      json: async () => ({ data: { access_token: "fresh", refresh_token: "refresh-2" } }),
    });

    await expect(refreshing).resolves.toBeNull();
    await expectSignedOut();
  });

  it("does not report a refused refresh as a second sign-out", async () => {
    const held = heldRefresh();
    const refreshing = refreshSession();
    await held.sent;

    await signOut();
    // Someone signs in again before the old refresh is refused.
    await SecureStore.setItemAsync("refresh_token", "next-session");
    held.answer({ ok: false, status: 401 });

    await expect(refreshing).resolves.toBeNull();
    await expect(SecureStore.getItemAsync("refresh_token")).resolves.toBe("next-session");
  });

  it.each([
    ["the server is broken", { ok: false, status: 503 }],
    ["too many requests were made", { ok: false, status: 429 }],
    ["a Wi-Fi sign-in page answers", { ok: true, status: 200, json: async () => { throw new Error("html"); } }],
  ])("keeps the session when %s", async (_why, answer) => {
    fetchMock.mockResolvedValueOnce(answer);

    await expect(refreshSession()).resolves.toBeNull();
    const kept = await SecureStore.getItemAsync("refresh_token");
    expect(kept).toBeTruthy();

    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({ data: { access_token: "fresh", refresh_token: "refresh-2" } }),
    });
    await expect(refreshSession()).resolves.toBe("fresh");
  });

  it("an automatic sign-out after a refused refresh tells the server nothing", async () => {
    fetchMock.mockResolvedValue({ ok: false, status: 401 });

    await expect(refreshSession()).resolves.toBeNull();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    await expectSignedOut();
  });
});
