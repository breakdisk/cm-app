import { describe, expect, it } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import ar from "../../../messages/ar.json";
import en from "../../../messages/en.json";
import { FirstAdmin } from "@/components/platform/first-admin";
import { PlatformContext } from "@/components/platform/session";
import type { CompanyDetail } from "@/lib/api/platform";
import type { Level } from "@/lib/platform/view";

const invitation = {
  id: "i", email: "ada@example.test", first_name: "Ada", last_name: "L",
  expires_at: "2030-01-31T10:00:00Z", state: "open" as const,
};

const render = (level: Level, over: Partial<CompanyDetail> = {}) =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale="ar" messages={ar}>
      <PlatformContext.Provider value={{ me: { id: "1", email: "o@example.test", level }, reloadMe: () => {} }}>
        <FirstAdmin
          company={{ id: "c", name: "Acme", state: "active", admin_count: 0, ...over } as CompanyDetail}
          onReload={async () => ({}) as CompanyDetail}
        />
      </PlatformContext.Provider>
    </NextIntlClientProvider>,
  );

const t = ar.platform.admin;

describe("a company without an admin", () => {
  it("warns an owner and offers to invite", () => {
    const html = render("owner");
    expect(html).toContain(t.missing);
    expect(html).toContain(t.invite);
  });

  it("warns a reviewer without a button", () => {
    const html = render("reviewer");
    expect(html).toContain(t.missing);
    expect(html).not.toContain("<button");
  });

  it("shows the pending address with both buttons to an owner", () => {
    const html = render("owner", { admin_invitation: invitation });
    expect(html).toContain("<bdi>ada@example.test</bdi>");
    expect(html).toContain(t.newLink);
    expect(html).toContain(t.cancel);
    expect(html).not.toContain(t.invite + "</button>");
  });

  it("shows a reviewer the pending address without buttons", () => {
    const html = render("reviewer", { admin_invitation: invitation });
    expect(html).toContain("<bdi>ada@example.test</bdi>");
    expect(html).not.toContain("<button");
  });

  it("says that an invitation has expired", () => {
    const html = render("owner", { admin_invitation: { ...invitation, state: "expired" } });
    expect(html).toContain(t.expired.split(" <v>")[0].split("{email}")[0]);
    expect(html).toContain(t.newLink);
  });

  it("offers only to cancel an invitation that no longer counts", () => {
    const html = render("owner", { admin_invitation: { ...invitation, state: "cancelled" } });
    expect(html).toContain(t.void.split(" <v>")[0].split("{email}")[0]);
    expect(html).toContain(t.cancel);
    expect(html).not.toContain(t.newLink);
  });

  it("renders nothing for a company with an admin, or without the count", () => {
    expect(render("owner", { admin_count: 1 })).toBe("");
    expect(render("owner", { admin_count: undefined })).toBe("");
  });
});

describe("the platform texts", () => {
  const keys = (value: object, at = ""): string[] =>
    Object.entries(value).flatMap(([k, v]) => (typeof v === "object" ? keys(v, `${at}${k}.`) : [at + k]));

  it("exist in both languages", () => {
    expect(keys(ar.platform).sort()).toEqual(keys(en.platform).sort());
  });
});
