import { describe, it, expect, beforeEach } from "@jest/globals";

// Global `jest` (not imported) so next/jest hoists the mock above the module import.
declare const jest: typeof import("@jest/globals")["jest"];
const mockPost = jest.fn<(url: string, body: unknown) => Promise<{ data: unknown }>>();
jest.mock("./client", () => ({ createApiClient: () => ({ post: (u: string, b: unknown) => mockPost(u, b) }) }));

import { linkPartnerUser } from "./carriers";

describe("linkPartnerUser", () => {
  beforeEach(() => mockPost.mockReset());

  it("posts the user id to the carrier's members route", async () => {
    mockPost.mockResolvedValue({ data: {} });
    await expect(linkPartnerUser("c1", "u1")).resolves.toBeNull();
    expect(mockPost).toHaveBeenCalledWith("/v1/carriers/c1/members", { user_id: "u1" });
  });

  it("returns the reason instead of throwing when the link fails", async () => {
    mockPost.mockRejectedValue({ message: "Conflict: this user already acts for a different partner", status: 409 });
    await expect(linkPartnerUser("c1", "u1")).resolves.toBe("Conflict: this user already acts for a different partner");
  });

  it("has a reason even when the error carries none", async () => {
    mockPost.mockRejectedValue(undefined);
    await expect(linkPartnerUser("c1", "u1")).resolves.toBe("The link request failed.");
  });
});
