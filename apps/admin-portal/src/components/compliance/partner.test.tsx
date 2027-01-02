import { describe, expect, it } from "@jest/globals";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import { canSuspend } from "@/lib/compliance/labels";
import { needsEndDate } from "@/lib/compliance/upload";
import en from "../../../messages/en.json";
import { ReplaceWarning } from "./upload-document-modal";

// The global `jest`: an imported one is not moved above the imports, and the
// mock would come too late.
declare const jest: (typeof import("@jest/globals"))["jest"];
jest.mock("@/lib/auth/auth-fetch", () => ({
  authFetch: async () => ({
    ok: false,
    status: 422,
    json: async () => ({ error: { message: "Business rule violation: Already reviewed" } }),
  }),
}));

const warning = (entityType: string) =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale="en" messages={en} timeZone="UTC">
      <ReplaceWarning entityType={entityType} name="Insurance" />
    </NextIntlClientProvider>,
  );

describe("a partner in the compliance console", () => {
  it("has no Suspend or Reinstate; a driver keeps them", () => {
    expect(canSuspend("partner")).toBe(false);
    expect(canSuspend("driver")).toBe(true);
    const panel = readFileSync(join(process.cwd(), "src/components/compliance/document-detail-panel.tsx"), "utf8");
    expect(panel).toContain("canSuspend(profile.entity_type)");
  });

  it("is not called a courier when a document is replaced", () => {
    expect(warning("partner")).not.toMatch(/courier|driver/i);
    expect(warning("partner")).toContain("Insurance");
    expect(warning("driver")).toContain("courier");
  });
});

describe("a partner's end date on upload", () => {
  it("is needed when the type has one; drivers are as before", () => {
    expect(needsEndDate("partner", { has_expiry: true })).toBe(true);
    expect(needsEndDate("partner", { has_expiry: false })).toBe(false);
    expect(needsEndDate("partner", undefined)).toBe(false);
    expect(needsEndDate("driver", { has_expiry: true })).toBe(false);
  });
});

describe("a refused document review", () => {
  it("keeps the HTTP status, with the same words", async () => {
    // Loaded after the mock above is in place.
    const { approveDocument } = await import("@/lib/api/compliance");
    await expect(approveDocument("d1")).rejects.toMatchObject({
      status: 422,
      message: "Business rule violation: Already reviewed",
    });
    await expect(approveDocument("d1")).rejects.toBeInstanceOf(Error);
  });
});
