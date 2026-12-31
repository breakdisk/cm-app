import { describe, expect, it, jest } from "@jest/globals";
import type { AxiosRequestConfig } from "axios";

const post = jest.fn<(url: string, body?: unknown, config?: AxiosRequestConfig) => Promise<{ status: number; data: unknown }>>();
jest.mock("./client", () => ({ createApiClient: () => ({ post, get: jest.fn(), put: jest.fn() }) }));
const { createContainerLoadingApi } =
  jest.requireActual<typeof import("./container-loading")>("./container-loading");

describe("a refused close", () => {
  it("names the shipments to fix", async () => {
    post.mockResolvedValue({
      status: 409,
      data: { error: { code: "part_loaded", message: "Some shipments are missing boxes.", awbs: ["CM-1"] } },
    });
    await expect(createContainerLoadingApi().close("c1")).rejects.toEqual({
      status: 409, code: "part_loaded", message: "Some shipments are missing boxes.", awbs: ["CM-1"],
    });
  });

  it("leaves sign-in problems to the shared client", async () => {
    await createContainerLoadingApi().close("c1").catch(() => undefined);
    const accepts = post.mock.lastCall![2]!.validateStatus!;
    expect([200, 402, 409, 422].map(accepts)).toEqual([true, true, true, true]);
    expect([401, 403, 404, 500, 503].map(accepts)).toEqual([false, false, false, false, false]);
  });
});
