import { describe, expect, it, jest } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import type { ReactNode } from "react";
import type { Store } from "@/lib/api/stores";
import en from "../../../../messages/en.json";
import ar from "../../../../messages/ar.json";

let currency: string | undefined = "AED";
jest.mock("@/hooks/usePermissions", () => ({ usePermissions: () => ({ user: { currency } }) }));
// Required after the mock: a jest imported from @jest/globals is not hoisted above imports.
const { HubDropFeePanel } = jest.requireActual<typeof import("../HubDropFeePanel")>("../HubDropFeePanel");
const { Checklist } = jest.requireActual<typeof import("../Checklist")>("../Checklist");

const render = (node: ReactNode, locale = "en") =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale={locale} messages={locale === "ar" ? ar : en} timeZone="UTC">
      {node}
    </NextIntlClientProvider>,
  );
const panel = (data: { amount_cents: number; currency: string; effective_from: string } | null) =>
  render(<HubDropFeePanel fee={{ data, loading: false, failure: undefined, reload: async () => {} }} onAdded={() => {}} />);

describe("HubDropFeePanel", () => {
  it("says when no fee is set and offers no default amount", () => {
    const html = panel(null);
    expect(html).toContain(en.stores.hubDropNone);
    expect(html).toMatch(/<input[^>]*value=""/);
  });
  it("shows the fee in force", () => {
    expect(panel({ amount_cents: 750, currency: "AED", effective_from: "2026-12-01T00:00:00Z" })).toContain("7.50");
  });
  it("cannot be saved without the tenant's currency", () => {
    currency = undefined;
    expect(panel(null)).toMatch(/<button[^>]*disabled=""/);
    currency = "AED";
  });
});

describe("the checklist's hub-drop fee step", () => {
  const store = { status: "applied", rate: { id: "r" } } as unknown as Store;
  const members = [{ user_id: "u1", role: "store_manager" as const, linked_at: "" }];
  const list = (missing: boolean, locale = "en") =>
    render(<Checklist store={store} members={members} rates={[]} hubDropFeeMissing={missing} />, locale);

  it("is listed while missing, in both languages", () => {
    expect(list(true)).toContain(en.stores.blocker.hubDropFee.replace("'", "&#x27;"));
    expect(list(true)).not.toContain(en.stores.checklistReady);
    expect(list(true, "ar")).toContain(ar.stores.blocker.hubDropFee);
  });
  it("is gone once set", () => {
    expect(list(false)).toContain(en.stores.checklistReady);
  });
});
