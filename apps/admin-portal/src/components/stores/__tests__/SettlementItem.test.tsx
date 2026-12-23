import { describe, expect, it } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import type { Settlement } from "@/lib/api/stores";
import en from "../../../../messages/en.json";
import { SettlementItem } from "../SettlementItem";

const draft = {
  id: "s1", status: "draft", total_cents: 5000, currency: "PHP", entry_count: 1,
  period_start: "2026-12-01T00:00:00Z", period_end: "2026-12-08T00:00:00Z",
} as Settlement;

function approveButton(draftedByMe: boolean) {
  const html = renderToStaticMarkup(
    <NextIntlClientProvider locale="en" messages={en} timeZone="UTC">
      <SettlementItem settlement={draft} storeName="A store" draftedByMe={draftedByMe} onChanged={() => {}} />
    </NextIntlClientProvider>,
  );
  const tag = html.match(/<button[^>]*>Approve<\/button>/)![0];
  return { html, tag, describedBy: tag.match(/aria-describedby="([^"]+)"/)?.[1] };
}

describe("approving a draft", () => {
  it("is closed to the person who drafted it, and says why", () => {
    const { html, tag, describedBy } = approveButton(true);
    expect(tag).toContain('disabled=""');
    expect(describedBy).toBeDefined();
    expect(html).toContain(`id="${describedBy}"`);
    expect(html).toContain(en.stores.secondApprover);
  });
  it("is open to anyone else", () => {
    const { html, tag, describedBy } = approveButton(false);
    expect(tag).not.toContain("disabled=");
    expect(describedBy).toBeUndefined();
    expect(html).not.toContain(en.stores.secondApprover);
  });
});
