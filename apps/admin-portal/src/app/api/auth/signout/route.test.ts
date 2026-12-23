import { describe, expect, it } from "@jest/globals";
import { POST } from "./route";

describe("POST /api/auth/signout", () => {
  it("expires every sign-in cookie on the whole site", async () => {
    const res = await POST();

    expect(res.status).toBe(200);
    for (const name of ["__session", "__los_at", "__los_rt"]) {
      const cookie = res.cookies.get(name);
      expect(cookie).toMatchObject({ value: "", maxAge: 0, path: "/" });
    }
    expect(res.headers.get("set-cookie")).toContain("Max-Age=0");
  });
});
