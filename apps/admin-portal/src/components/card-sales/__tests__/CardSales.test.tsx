import { describe, expect, it } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import {
  answered, emptyPanel, failed, loading, type CardSalesPage, type Panel,
} from "@/lib/api/card-sales";
import en from "../../../../messages/en.json";
import ar from "../../../../messages/ar.json";
import { CardSalesBody, CardSalesView } from "../CardSales";

const render = (data: CardSalesPage, locale = "en") =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale={locale} messages={locale === "ar" ? ar : en} timeZone="UTC">
      <CardSalesBody data={data} />
    </NextIntlClientProvider>,
  );

const row = { currency: "AED", shipment_id: "s1", awb: "AWB1", occurred_at: "2026-12-26T08:00:00Z" };
const page: CardSalesPage = {
  balances: [{ currency: "AED", balance_cents: 43650 }],
  data: [
    { ...row, id: "1", entry_type: "card_sale", amount_cents: 48500 },
    { ...row, id: "2", entry_type: "commission", amount_cents: -4850, commission_bps: 1000 },
  ],
  total: 2,
};

describe("CardSalesBody", () => {
  it("shows the balance and one line, as a table and as cards", () => {
    const html = render(page);
    expect(html).toContain("<table");
    expect(html).toContain("sm:hidden");
    expect(html).toContain("485.00");
    expect(html).toContain("436.50");
    expect(html).toContain("10%");
    expect(html).toContain("Partner&#x27;s share");
    expect(html).not.toContain(en.cardSales.halfNote);
  });

  it("says why a share is missing, when there is another page", () => {
    const half = { ...page, data: page.data.slice(0, 1) };
    const many = render({ ...half, total: 21 });
    expect(many).toContain(en.cardSales.halfNote);
    expect(many).toContain(en.cardSales.notHere);
    expect(render(half)).not.toContain(en.cardSales.halfNote);
    expect(many).not.toContain("\u2014");
  });

  it("lists a refund and a payout on their own lines", () => {
    const html = render({
      ...page,
      data: [
        { ...row, id: "3", entry_type: "refund", amount_cents: -8500, reason: "Damaged" },
        { ...row, id: "4", entry_type: "payout", amount_cents: -10000, shipment_id: null, awb: null },
      ],
    });
    expect(html).toContain(`${en.cardSales.type.refund}: Damaged`);
    expect(html).toContain(en.cardSales.type.payout);
    expect(html).toContain("85.00");
    expect(html).toContain("100.00");
    expect(html).toContain(en.cardSales.none);
  });

  it("says when there is nothing, in both languages", () => {
    const none = { balances: [], data: [], total: 0 };
    expect(render(none)).toContain(en.cardSales.empty);
    expect(render(none, "ar")).toContain(ar.cardSales.empty);
  });
});

const view = (panel: Panel) =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale="en" messages={en} timeZone="UTC">
      <CardSalesView panel={panel} onRetry={() => {}} onPage={() => {}} />
    </NextIntlClientProvider>,
  );

describe("the card sales panel", () => {
  const first = loading(emptyPanel, "a");

  it("is hidden before an answer and for a server without card sales", () => {
    expect(view(first)).toBe("");
    expect(view(answered(first, 1, null))).toBe("");
  });

  it("offers to try again after a failure, and clears it on an answer", () => {
    const broken = failed(first);
    expect(view(broken)).toContain(en.cardSales.loadFailed);
    expect(view(broken)).toContain(en.cardSales.retry);
    const again = loading(broken, "a");
    expect(view(again)).toContain(en.cardSales.retry);
    expect(view(answered(again, 1, page))).not.toContain(en.cardSales.loadFailed);
  });

  it("keeps the rows and the pager while another page loads", () => {
    const shown = answered(first, 1, { ...page, total: 45 });
    expect(view(shown)).toContain("Page 1 of 3");
    expect(view(shown)).toMatch(/aria-disabled="true"[^>]*>Previous/);
    expect(view(shown)).toMatch(/aria-disabled="false"[^>]*>Next/);
    const busy = view(loading(shown, "a"));
    expect(busy).toContain('aria-busy="true"');
    expect(busy).toContain("AWB1");
    expect(busy).toMatch(/aria-disabled="true"[^>]*>Next/);
    expect(busy).not.toContain('disabled=""');
  });

  it("drops the former partner's figures and stays on screen", () => {
    const other = loading(answered(first, 1, page), "b");
    expect(other).toMatchObject({ data: null, shown: true, busy: true });
    expect(view(other)).not.toContain("AWB1");
  });
});
