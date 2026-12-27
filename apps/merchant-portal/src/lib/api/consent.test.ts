import { describe, it, expect, beforeEach } from "@jest/globals";
import { createApiClient } from "./client";
import { stopOffers } from "./consent";

// `jest` is hoisted-global at runtime (needed for jest.mock hoisting); only the type is declared.
declare const jest: typeof import("@jest/globals").jest;

jest.mock("./client", () => ({ createApiClient: jest.fn() }));

const post = jest.fn(async (_path: string, _body: unknown) => ({}));

beforeEach(() => {
  post.mockClear();
  (createApiClient as unknown as ReturnType<typeof jest.fn>).mockReturnValue({ post });
});

async function sent(contact: Parameters<typeof stopOffers>[0]) {
  await stopOffers(contact);
  return post.mock.calls[0][1];
}

describe("stopOffers", () => {
  it("sends a full phone together with the email", async () => {
    expect(await sent({ phone: "+971500000000", email: "a@example.com" }))
      .toEqual({ phone: "+971500000000", email: "a@example.com" });
  });

  it("still stops the email when the phone has no country code", async () => {
    expect(await sent({ phone: "0500000000", email: "a@example.com" })).toEqual({ email: "a@example.com" });
  });

  it("sends such a phone when there is nothing else, so staff see why it is refused", async () => {
    expect(await sent({ phone: "0500000000", email: null })).toEqual({ phone: "0500000000" });
  });
});
