import { describe, expect, it } from "@jest/globals";
import type { ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import type { ServiceDocument, ServiceList, ServiceName, ServiceView } from "@/lib/api/partner-services";
import en from "../../../../messages/en.json";
import ar from "../../../../messages/ar.json";
import { ServiceForm } from "../ServiceForm";
import { NotRefreshed } from "../DocumentField";
import { markFailed } from "@/lib/api/partner-services";
import { ServiceNoticeView } from "../ServiceNotice";
import { ServicesView } from "../ServicesView";

const render = (node: ReactElement, locale = "en") =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale={locale} messages={locale === "ar" ? ar : en} timeZone="UTC">
      {node}
    </NextIntlClientProvider>,
  );

const t = en.services;
const words = (s: string) => s.replace(/'/g, "&#x27;").replace(/"/g, "&quot;");

const doc = (code: string, state: ServiceDocument["state"], over: Partial<ServiceDocument> = {}): ServiceDocument => ({
  country: "PH", code, name: `Server name of ${code}`, needs_end_date: true, state,
  document_id: null, expiry_date: null, rejection_reason: null, ...over,
});

const view = (service: ServiceName, over: Partial<ServiceView> = {}): ServiceView => ({
  service, can_apply: !["microhub", "hub", "relocation", "fulfillment"].includes(service),
  state: "not_offered", paused: false,
  details: { country: "PH", cities: ["Cebu"], modes: [], routes: "" }, pending_details: null,
  valid_until: null, carried_over: false, reason: null, version: 0, closed_because: "not_offered",
  documents: [], ...over,
});

const list = (services: ServiceView[], over: Partial<ServiceList> = {}): ServiceList => ({
  partner_active: true, enforced: false, documents_available: true, services, ...over,
});

const noop = async () => null;
const page = (data: ServiceList, locale = "en", today = new Date(2027, 0, 2)) =>
  render(<ServicesView list={data} today={today} onSave={noop} onSwitch={noop} onUpload={noop} onRetry={() => {}} />, locale);

const form = (v: ServiceView, locale = "en") =>
  render(<ServiceForm view={v} busy={false} today={new Date(2027, 0, 2)} onSave={noop} onUpload={noop} onClose={() => {}} />, locale);

const files = (html: string) => (html.match(/type="file"/g) ?? []).length;

describe("ServicesView", () => {
  it("offers no tick for a service that is not open yet", () => {
    const html = page(list([view("hub"), view("microhub")]));
    expect(html).not.toContain('type="checkbox"');
    expect(html).toContain(t.notOpenYet);
    expect(page(list([view("pickup")]))).toContain('type="checkbox"');
  });

  it("shows the company's reason on a service sent back", () => {
    const html = page(list([view("freight", { state: "sent_back", version: 2, reason: "Insurance is for another name." })]));
    expect(html).toContain(t.state.sent_back);
    expect(html).toContain("Insurance is for another name.");
    expect(html).toContain(t.action.fix);
  });

  it("warns from 30 days before the end date, not earlier", () => {
    const open = (valid_until: string) => page(list([view("pickup", { state: "open", version: 2, valid_until })]));
    expect(open("2027-02-01")).toContain("Upload the new one before then");
    expect(open("2027-02-02")).not.toContain("Upload the new one before then");
  });

  it("says documents cannot be shown, and keeps the list, when documents_available is false", () => {
    const html = page(list([view("pickup", { state: "open", version: 1 })], { documents_available: false }));
    expect(html).toContain(words(t.documentsUnavailable));
    expect(html).toContain(t.name.pickup);
  });

  it("asks a carried-over service for documents without saying it will close", () => {
    const html = page(list([view("pickup", { state: "open", version: 1, carried_over: true })]));
    expect(html).toContain(words(t.carriedOver));
    expect(html).toContain(t.action.addDocuments);
  });

  it("tells a partner waiting for activation when services bring work", () => {
    const html = page(list([view("pickup")], { partner_active: false }));
    expect(html).toContain(words(t.beforeActivation));
    expect(page(list([view("pickup")]))).not.toContain(words(t.beforeActivation));
  });

  it("offers pause on an open service and resume on a paused one", () => {
    expect(page(list([view("pickup", { state: "open", version: 1 })]))).toContain(t.action.pause);
    expect(page(list([view("pickup", { state: "paused", paused: true, version: 1 })]))).toContain(t.action.resume);
  });

  it("is complete in Arabic", () => {
    const html = page(list([view("balikbayan_box"), view("hub")]), "ar");
    expect(html).toContain(ar.services.sell);
    expect(html).toContain(ar.services.name.balikbayan_box);
    expect(html).toContain(ar.services.notOpenYet);
  });
});

describe("a replacement that waits for the check", () => {
  const replaced = [doc("PH_PARTNER_GOODS_INSURANCE", "waiting", { expiry_date: "2028-01-01" })];
  const pickup = (state: "open" | "expired", valid_until: string) =>
    page(list([view("pickup", { state, version: 2, valid_until, documents: replaced })]));

  it("asks for no new upload", () => {
    const ending = pickup("open", "2027-01-20");
    expect(ending).toContain("being checked");
    expect(ending).not.toContain("Upload the new one");
    const ran = pickup("expired", "2027-01-01");
    expect(ran).toContain("being checked");
    expect(ran).not.toContain("Upload a new one");
  });
});

describe("a list that could not be read again", () => {
  it("says so above the list", () => {
    const html = render(
      <ServicesView list={list([view("pickup")])} today={new Date(2027, 0, 2)} reloadFailed
        onSave={noop} onSwitch={noop} onUpload={noop} onRetry={() => {}} />,
    );
    expect(html).toContain(t.loadFailed);
    expect(html.indexOf(t.loadFailed)).toBeLessThan(html.indexOf(t.name.pickup));
  });
});

describe("ServiceForm", () => {
  it("refuses too many cities in both languages, for a draft too", () => {
    const cities = Array.from({ length: 51 }, (_, i) => `C${i}`);
    const over = view("pickup", { details: { country: "PH", cities, modes: [], routes: "" } });
    for (const [locale, messages] of [["en", en], ["ar", ar]] as const) {
      const html = form(over, locale);
      expect(html).toContain(messages.services.missing.cities_too_many);
      expect(html.match(/aria-disabled="true"/g)).toHaveLength(2);
    }
  });

  it("asks only for the documents still missing", () => {
    const html = form(view("freight", {
      documents: [
        doc("PH_PARTNER_BUSINESS_REGISTRATION", "approved"),
        doc("PH_PARTNER_GOODS_INSURANCE", "waiting"),
        doc("PH_PARTNER_TRANSPORT_LICENSE", "missing"),
        doc("UAE_PARTNER_TRADE_LICENSE", "missing", { country: "UAE" }),
      ],
    }));
    expect(files(html)).toBe(1);
    expect(html).toContain(t.docState.approved);
    expect(html).toContain(t.docState.waiting);
    expect(html).not.toContain(t.documents.UAE_PARTNER_TRADE_LICENSE);
  });

  it("uses the server's name for a document it does not know", () => {
    expect(form(view("pickup", { documents: [doc("PH_NEW", "missing")] }))).toContain("Server name of PH_NEW");
  });

  it("shows why a document was refused", () => {
    const refused = doc("PH_PARTNER_GOODS_INSURANCE", "rejected", { rejection_reason: "Too blurry" });
    expect(form(view("pickup", { documents: [refused] }))).toContain("Too blurry");
  });

  it("does not allow sending while documents cannot be read", () => {
    const html = form(view("pickup", { documents: [doc("PH_PARTNER_GOODS_INSURANCE", "unknown")] }));
    expect(files(html)).toBe(0);
    expect(html).toContain(words(t.missing.documents_unknown));
    expect(html).toMatch(/aria-disabled="true"[^>]*>Send for approval/);
  });

  it("offers no draft for a service that is approved or waiting", () => {
    expect(form(view("pickup", { state: "not_offered" }))).toContain(t.action.saveDraft);
    for (const state of ["open", "waiting", "paused", "expired"] as const) {
      expect(form(view("pickup", { state, version: 1 }))).not.toContain(t.action.saveDraft);
    }
  });
});

describe("the help under an approved service", () => {
  const proof = [doc("PH_PARTNER_GOODS_INSURANCE", "approved", { expiry_date: "2027-06-01" })];
  const approved = (over: Partial<ServiceView>) =>
    form(view("pickup", { state: "open", version: 1, valid_until: "2027-06-01", documents: proof, ...over }));
  const stays = words(t.form.changeHelp);
  const renews = words(t.form.renewHelp);

  it("promises both only for an open service with proof", () => {
    expect(approved({})).toContain(stays);
    expect(approved({})).toContain(renews);
  });

  it("does not speak of an old document to a carried-over service", () => {
    const html = approved({ carried_over: true, valid_until: null });
    expect(html).toContain(stays);
    expect(html).not.toContain(renews);
    expect(html).not.toContain("old one");
  });

  it("says nothing about staying open when expired or paused", () => {
    for (const html of [approved({ state: "expired" }), approved({ state: "paused", paused: true })]) {
      expect(html).not.toContain("stays open");
    }
  });
});

describe("ServiceNotice", () => {
  const closed = view("freight", { closed_because: "not_approved", state: "waiting" });
  const notice = (data: ServiceList) => render(<ServiceNoticeView list={data} service="freight" />);

  it("shows the notice only when checks are on and the service is not open", () => {
    expect(notice(list([closed], { enforced: true }))).toContain('href="/services"');
    expect(notice(list([closed], { enforced: false }))).toBe("");
    expect(notice(list([view("freight", { closed_because: null, state: "open" })], { enforced: true }))).toBe("");
  });
});

describe("a save that is running", () => {
  const freight = view("freight", { state: "draft", version: 1 });
  const busy = (v: ServiceView) =>
    render(<ServiceForm view={v} busy today={new Date(2027, 0, 2)} onSave={noop} onUpload={noop} onClose={() => {}} />);
  const tags = (html: string, tag: RegExp) => html.match(tag) ?? [];

  it("keeps what is typed from changing under it", () => {
    const [cities] = tags(busy(view("pickup", { state: "draft", version: 1 })), /<input[^>]*cities-help[^>]*>/g);
    expect(cities).toContain("readonly");
    const html = busy(freight);
    expect(tags(html, /<textarea[^>]*>/g)[0]).toContain("readonly");
    const modes = tags(html, /<input[^>]*type="checkbox"[^>]*>/g);
    expect(modes).toHaveLength(3);
    for (const mode of modes) expect(mode).toContain('aria-disabled="true"');
    expect(form(freight)).not.toContain("readonly");
  });
});

describe("an upload whose list could not be read again", () => {
  it("says so beside the document, with Try again", () => {
    const html = render(<NotRefreshed onRetry={() => {}} />);
    expect(html).toContain(t.upload.notRefreshed);
    expect(html).toContain(t.retry);
    expect(html).toContain('role="alert"');
  });

  it("marks the failed read for the page, also after a change", async () => {
    let marked = 0;
    await expect(markFailed(async () => { throw new Error("offline"); }, () => { marked += 1; })()).rejects.toThrow("offline");
    await markFailed(async () => {}, () => { marked += 1; })();
    expect(marked).toBe(1);
  });
});

describe("a stopped service", () => {
  const proof = [
    doc("PH_PARTNER_BUSINESS_REGISTRATION", "approved", { expiry_date: "2028-01-01" }),
    doc("PH_PARTNER_GOODS_INSURANCE", "expired", { expiry_date: "2026-12-01" }),
  ];
  const stopped = (over: Partial<ServiceView> = {}, locale = "en") =>
    page(list([view("pickup", { state: "stopped", version: 3, documents: proof, ...over })]), locale);

  it("takes the missing proof and nothing else", () => {
    const html = stopped();
    expect(html).toContain(words(t.stoppedProofHelp));
    expect(html).not.toContain(words(t.stoppedHelp));
    expect(files(html)).toBe(1);
    expect(html).not.toContain("<select");
    expect(html).not.toContain(t.form.cities);
    expect(html).not.toContain(t.action.send);
    expect(stopped({}, "ar")).toContain(ar.services.stoppedProofHelp);
  });

  it("keeps the old words when it needs no proof", () => {
    for (const over of [{ carried_over: true }, { documents: [] }]) {
      const html = stopped(over);
      expect(html).toContain(words(t.stoppedHelp));
      expect(html).not.toContain(words(t.stoppedProofHelp));
      expect(files(html)).toBe(0);
    }
  });

  it("shows no service date, which stays old until the company reopens it", () => {
    for (const valid_until of ["2026-12-01", "2027-01-20", "2027-06-01"]) {
      for (const carried_over of [false, true]) {
        const html = stopped({ valid_until, carried_over, documents: [] });
        expect(html).not.toContain("Proof end");
        expect(html).not.toContain("Upload the new one");
      }
    }
  });

  it("keeps the state of each document", () => {
    const html = stopped({ valid_until: "2026-12-01" });
    expect(html).not.toContain("Proof ended on");
    expect(html).toContain(t.docState.expired);
  });
});

describe("an end date that has passed", () => {
  const paused = (valid_until: string, locale = "en") =>
    page(list([view("pickup", { state: "paused", paused: true, version: 2, valid_until })]), locale);

  it("says ended, also for a paused service", () => {
    expect(paused("2027-01-01")).toContain("Proof ended on");
    expect(paused("2027-01-01", "ar")).toContain(ar.services.endedOn.split("{")[0]);
    expect(paused("2027-06-01")).toContain("Proof ends on");
  });

  it("still says ends on the last day itself", () => {
    expect(paused("2027-01-02")).not.toContain("Proof ended on");
  });
});
