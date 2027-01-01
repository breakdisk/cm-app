import { describe, expect, it } from "@jest/globals";
import type { ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import en from "../../../messages/en.json";
import { NotSentNotice, PartnerField, partnerChoices } from "./PartnerField";

const render = (node: ReactElement) =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale="en" messages={en} timeZone="UTC">
      {node}
    </NextIntlClientProvider>,
  );

const t = en.hubRouting;
const open = [{ carrier_id: "c1", name: "Open Partner" }];
const names = new Map([["c1", "Open Partner"], ["c2", "Closed Partner"]]);

describe("the partner of a zone rule", () => {
  it("offers only partners with last mile open in a zone rule, and sends carrier_id", () => {
    const html = render(<PartnerField open={open} names={names} required value="" onChange={() => {}} onRetry={() => {}} />);
    expect(html).toContain('value="c1"');
    expect(html).not.toContain("Closed Partner");
    expect(html).toContain("required");
  });

  it("keeps a stored partner that is no longer open, by name and marked", () => {
    expect(partnerChoices(open, "c2", names, "?")).toEqual([
      { id: "c2", name: "Closed Partner", open: false },
      { id: "c1", name: "Open Partner", open: true },
    ]);
    const html = render(<PartnerField open={open} names={names} required value="c2" onChange={() => {}} onRetry={() => {}} />);
    expect(html).toContain("Closed Partner (not open for last mile)");
  });

  it("says so when the list cannot be loaded, and keeps the stored partner", () => {
    const html = render(<PartnerField open={null} names={names} required value="c2" onChange={() => {}} onRetry={() => {}} />);
    expect(html).toContain(t.listFailed);
    expect(html).toContain("Closed Partner");
    expect(html).not.toContain("not open for last mile");
  });

  it("says why parcels went to own drivers", () => {
    const html = render(<NotSentNotice text="The partner is paused. The parcels went to your own drivers." onClose={() => {}} />);
    expect(html).toContain("The parcels went to your own drivers.");
    expect(html).toContain('role="alert"');
  });
});
