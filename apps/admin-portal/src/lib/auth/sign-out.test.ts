import { beforeEach, describe, expect, it } from "@jest/globals";
import { signOut } from "./sign-out";
import { clearAuthCache } from "@/lib/auth/auth-fetch";
import { clearPermissionsCache } from "@/hooks/usePermissions";

// Global `jest` (not imported) so next/jest hoists these above the imports.
declare const jest: typeof import("@jest/globals")["jest"];
jest.mock("@/lib/auth/auth-fetch", () => ({ clearAuthCache: jest.fn() }));
jest.mock("@/hooks/usePermissions", () => ({ clearPermissionsCache: jest.fn() }));

const fetchMock = jest.fn<(url: string, init: RequestInit) => Promise<{ ok: boolean }>>();
let location: { pathname: string; href: string };

beforeEach(() => {
  jest.clearAllMocks();
  location = { pathname: "/admin/dispatch", href: "" };
  Object.assign(global, { window: { location }, fetch: fetchMock });
  fetchMock.mockReset().mockResolvedValue({ ok: true });
});

function expectSignedOutOfPage() {
  expect(clearPermissionsCache).toHaveBeenCalled();
  expect(clearAuthCache).toHaveBeenCalled();
  expect(location.href).toBe("/login?role=admin");
}

describe("signOut", () => {
  it("posts under the base path, then clears state and leaves", async () => {
    await signOut();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith(
      "/admin/api/auth/signout",
      expect.objectContaining({ method: "POST", credentials: "same-origin" }),
    );
    expectSignedOutOfPage();
  });

  it("posts without a prefix when there is no base path", async () => {
    location.pathname = "/dispatch";

    await signOut();

    expect(fetchMock).toHaveBeenCalledWith("/api/auth/signout", expect.anything());
  });

  it("does not leave before the server has answered", async () => {
    let answer: (res: { ok: boolean }) => void = () => {};
    fetchMock.mockReturnValue(new Promise((resolve) => { answer = resolve; }));

    const done = signOut();
    expect(location.href).toBe("");

    answer({ ok: true });
    await done;
    expectSignedOutOfPage();
  });

  it("retries a refused response once", async () => {
    fetchMock.mockResolvedValueOnce({ ok: false });

    await signOut();

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expectSignedOutOfPage();
  });

  it("leaves after a second refusal", async () => {
    fetchMock.mockResolvedValue({ ok: false });

    await signOut();

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expectSignedOutOfPage();
  });

  it("leaves when the request fails", async () => {
    fetchMock.mockRejectedValue(new Error("offline"));

    await signOut();

    expectSignedOutOfPage();
  });
});
