import { describe, expect, it } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";

declare const jest: typeof import("@jest/globals")["jest"];
let identity: { user: { platform?: boolean } | null; loading: boolean; failed?: boolean };
jest.mock("@/hooks/usePermissions", () => ({ usePermissions: () => identity }));
jest.mock("next/navigation", () => ({ useRouter: () => ({ replace: jest.fn() }) }));
jest.mock("@/lib/auth/sign-out", () => ({ signOut: jest.fn() }));

// eslint-disable-next-line @typescript-eslint/no-require-imports
const { CompanyArea } = require("./company-area") as typeof import("./company-area");

const render = () => renderToStaticMarkup(<CompanyArea><p>dashboard</p></CompanyArea>);

describe("CompanyArea", () => {
  it("shows the dashboard to a company session", () => {
    identity = { user: { platform: false }, loading: false };
    expect(render()).toContain("dashboard");
  });

  it.each([
    ["not yet known", { user: null, loading: true }],
    ["a platform session", { user: { platform: true }, loading: false }],
    ["unreadable", { user: {}, loading: false, failed: true }],
  ])("mounts nothing of the dashboard while the session is %s", (_, who) => {
    identity = who;
    expect(render()).not.toContain("dashboard");
  });

  it("offers to try again, and to sign out, when the session could not be read", () => {
    identity = { user: {}, loading: false, failed: true };
    const html = render();
    expect(html).toContain("We couldn&#x27;t check your access");
    expect(html).toContain("Try again");
    expect(html).toContain("Sign out");
  });
});
