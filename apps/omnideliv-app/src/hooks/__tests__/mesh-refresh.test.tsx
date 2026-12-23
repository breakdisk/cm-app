/**
 * The mesh stream does not go through `apiFetch`, but it must share its
 * refresh: the server rotates the refresh token on use, so two at once would
 * leave one presenting a spent token and sign the customer out.
 */
import * as SecureStore from "expo-secure-store";
import { fetch as expoFetch } from "expo/fetch";

import { apiFetch } from "@/api/client";
import { useMeshRun } from "@/hooks/useMeshRun";

// Required, not imported: the package ships no types.
const { act, create } = require("react-test-renderer");

jest.mock("expo/fetch", () => ({ fetch: jest.fn() }));
jest.mock("expo-secure-store", () => {
  const store: Record<string, string> = {};
  return {
    getItemAsync: jest.fn(async (k: string) => store[k] ?? null),
    setItemAsync: jest.fn(async (k: string, v: string) => {
      store[k] = v;
    }),
    deleteItemAsync: jest.fn(async (k: string) => {
      delete store[k];
    }),
  };
});

const answer = (status: number, body: unknown) => ({
  ok: status < 300,
  status,
  json: async () => body,
  text: async () => "",
});

it("shares one refresh with the other requests", async () => {
  await SecureStore.setItemAsync("auth_token", "expired");
  await SecureStore.setItemAsync("refresh_token", "refresh-1");
  (expoFetch as jest.Mock).mockResolvedValue(answer(401, {}));
  let refreshes = 0;
  global.fetch = jest.fn(async (url: string, init?: RequestInit) => {
    if (String(url).endsWith("/v1/auth/refresh")) {
      refreshes += 1;
      return answer(200, { data: { access_token: "fresh", refresh_token: "refresh-2" } });
    }
    const auth = (init?.headers as Record<string, string>).Authorization;
    return auth === "Bearer fresh" ? answer(200, {}) : answer(401, {});
  }) as unknown as typeof fetch;

  let mesh!: ReturnType<typeof useMeshRun>;
  const Screen = () => {
    mesh = useMeshRun();
    return null;
  };
  await act(async () => {
    create(<Screen />);
  });
  await act(async () => {
    await Promise.all([mesh.run("eggs", { lat: 14.5, lng: 121 }), apiFetch("/v1/omnideliv/orders")]);
  });

  expect(refreshes).toBe(1);
});
