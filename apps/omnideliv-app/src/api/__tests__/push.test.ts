/**
 * The token has to reach the path the gateway actually routes, and a sign-in
 * has to register it without waiting for the next launch.
 */
import { registerForPush } from "@/api/push";

jest.mock("expo-device", () => ({ isDevice: true, osInternalBuildId: "build-1" }));
jest.mock("expo-notifications", () => ({
  getPermissionsAsync: jest.fn(async () => ({ status: "granted" })),
  requestPermissionsAsync: jest.fn(async () => ({ status: "granted" })),
  getExpoPushTokenAsync: jest.fn(async () => ({ data: "ExponentPushToken[abc]" })),
}));
jest.mock("expo-secure-store", () => ({ setItemAsync: jest.fn(async () => {}) }));
jest.mock("@/api/auth", () => ({
  PUSH_TOKEN_KEY: "push_token",
  currentToken: jest.fn(async () => "jwt-1"),
  signOuts: () => 0,
}));

const fetchMock = jest.fn();

beforeEach(() => {
  fetchMock.mockReset().mockResolvedValue({ ok: true, status: 200 });
  global.fetch = fetchMock as unknown as typeof fetch;
});

it("registers under /v1, where identity is routed", async () => {
  await expect(registerForPush()).resolves.toBe(true);

  const [url, init] = fetchMock.mock.calls[0];
  expect(new URL(url).pathname).toBe("/v1/push-tokens");
  expect(JSON.parse(init.body)).toMatchObject({ app: "customer" });
});

it("tries again on the next call after a failure", async () => {
  fetchMock.mockRejectedValueOnce(new TypeError("Network request failed"));

  await expect(registerForPush()).resolves.toBe(false);
  await expect(registerForPush()).resolves.toBe(true);
});
