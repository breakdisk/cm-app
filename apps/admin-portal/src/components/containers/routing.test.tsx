import { describe, expect, it } from "@jest/globals";
import type { ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import en from "../../../messages/en.json";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { outcomeUnknown } from "@/lib/api/hub-transfer";
import { NotSentNotice, PartnerField, partnerChoices, rulePartner } from "./PartnerField";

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

describe("the partner shown on a stored rule", () => {
  const say = (key: string, values?: { name: string }) => (values ? `${key}:${values.name}` : key);

  it("says that no partner is chosen on a carrier rule without one", () => {
    expect(rulePartner({ routing_type: "carrier", carrier_id: null }, open, names, say)).toBe("noPartnerChosen");
  });

  it("names the partner, and marks a closed one", () => {
    expect(rulePartner({ routing_type: "auto", carrier_id: "c1" }, open, names, say)).toBe("Open Partner");
    expect(rulePartner({ routing_type: "carrier", carrier_id: "c2" }, open, names, say)).toBe("notOpen:Closed Partner");
    expect(rulePartner({ routing_type: "auto", carrier_id: null }, open, names, say)).toBeNull();
    expect(rulePartner({ routing_type: "own_driver", carrier_id: "c1" }, open, names, say)).toBeNull();
  });
});

describe("what is known after a failed send", () => {
  it("is nothing after a timeout or a server error", () => {
    expect(outcomeUnknown({ message: "timeout of 15000ms exceeded" })).toBe(true);
    expect(outcomeUnknown({ status: 500 })).toBe(true);
    expect(outcomeUnknown({ status: 504 })).toBe(true);
    for (const status of [400, 403, 404, 409, 422]) expect(outcomeUnknown({ status })).toBe(false);
  });
});

describe("the hub transfer page", () => {
  const page = readFileSync(join(process.cwd(), "src/app/(dashboard)/hub-transfer/page.tsx"), "utf8");

  it("starts the routing form afresh for another hub", () => {
    expect(page).toContain("<RoutingConfigView key={hubId}");
  });

  it("moves to the form on Edit and says that it is editing", () => {
    expect(page).toContain("formTitle.current?.focus()");
    expect(page).toContain('t("editRule"');
  });

  it("does not call an unknown result a failure", () => {
    expect(page).toContain('t("openUnknown")');
    expect(page).toContain('t("saveUnknown")');
  });
});
