import { describe, expect, it } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import type { CardSalesPage } from "@/lib/api/card-sales";
import en from "../../../../messages/en.json";
import ar from "../../../../messages/ar.json";
import { CardSalesBody } from "../CardSales";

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

  it("says why a share is missing", () => {
    const html = render({ ...page, data: page.data.slice(0, 1) });
    expect(html).toContain(en.cardSales.halfNote);
  });

  it("says when there is nothing, in both languages", () => {
    const none = { balances: [], data: [], total: 0 };
    expect(render(none)).toContain(en.cardSales.empty);
    expect(render(none, "ar")).toContain(ar.cardSales.empty);
  });
});
