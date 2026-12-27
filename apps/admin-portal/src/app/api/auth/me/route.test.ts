import { describe, expect, it } from "@jest/globals";
import { NextRequest } from "next/server";
import { GET } from "./route";

const session = (claims: object) =>
  new NextRequest("http://localhost/api/auth/me", {
    headers: { cookie: `__los_at=x.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.y` },
  });

describe("which area a session is for", () => {
  it("is read from the token", async () => {
    expect((await (await GET(session({ platform: true }))).json()).platform).toBe(true);
    expect((await (await GET(session({ platform: "true" }))).json()).platform).toBe(false);
    expect((await (await GET(session({}))).json()).platform).toBe(false);
  });
});
