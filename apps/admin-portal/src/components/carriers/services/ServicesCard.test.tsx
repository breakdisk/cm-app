import { describe, expect, it } from "@jest/globals";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import type { ServiceDocument, ServiceList, ServiceView } from "@/lib/api/partner-services";
import { buildEntityNames } from "@/lib/compliance/labels";
import en from "../../../../messages/en.json";
import ar from "../../../../messages/ar.json";
import { ServicesList } from "./ServicesCard";
import { DecisionBody, type DecisionBodyProps } from "./DecisionDialog";
import { WaitingLines } from "./WaitingList";
import { HISTORY_ACTIONS } from "./History";
import { fileFor } from "./DocumentRow";
import { RenewalsNote } from "./WaitingList";
import { closesBoxes, restingOn } from "@/lib/api/partner-services";

const render = (node: ReactElement, locale = "en") =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale={locale} messages={locale === "ar" ? ar : en} timeZone="UTC">
      {node}
    </NextIntlClientProvider>,
  );

const t = en.partnerServices;
const words = (s: string) => s.replace(/'/g, "&#x27;").replace(/"/g, "&quot;");

const doc = (state: ServiceDocument["state"], over: Partial<ServiceDocument> = {}): ServiceDocument => ({
  country: "PH", code: "PH_PARTNER_GOODS_INSURANCE", name: "Insurance", needs_end_date: true, state,
  document_id: "d1", expiry_date: "2027-12-31", rejection_reason: null, ...over,
});

const view = (over: Partial<ServiceView> = {}): ServiceView => ({
  service: "pickup", can_apply: true, state: "waiting", paused: false,
  details: { country: "PH", cities: ["Cebu"], modes: [], routes: "" }, pending_details: null,
  valid_until: null, carried_over: false, reason: null, version: 2, closed_because: "not_approved",
  documents: [doc("approved")], ...over,
});

const list = (services: ServiceView[], over: Partial<ServiceList> = {}): ServiceList => ({
  partner_active: true, enforced: true, documents_available: true, services, ...over,
});

const noop = () => {};
const card = (data: ServiceList, { manage = true, review = true, drivers = 2 as number | null, locale = "en" } = {}) =>
  render(
    <ServicesList carrierId="c1" list={data} drivers={drivers} canManage={manage} canReview={review} busy={false}
      today={new Date(2027, 0, 2)} onDecide={noop} onApproveDocument={noop} onRejectDocument={noop} />,
    locale,
  );

const dialog = (over: Partial<DecisionBodyProps> = {}, locale = "en") =>
  render(
    <DecisionBody kind="stop" view={view({ state: "open" })} partnerActive enforced drivers={2} reason="" busy={false}
      problem={null} work={{ carrier: { parcels: 0, truck_bookings: [], truck_bookings_total: 0 }, boxes: { data: [], total: 0 }, packing: 0, packingFailed: 0 }}
      unseen={false} today={new Date(2027, 0, 2)} onReason={noop} onUnseen={noop} onConfirm={noop} onClose={noop} {...over} />,
    locale,
  );

/** The opening tag of the button that says this. */
const button = (html: string, label: string) => html.match(new RegExp(`<button[^>]*>(?:(?!</button>).)*?>?${label}<`))?.[0] ?? "";
const off = (tag: string) => tag.includes('aria-disabled="true"');

describe("the services card", () => {
  it("marks carried over services 'Approved before proof was asked'", () => {
    expect(card(list([view({ state: "open", carried_over: true })]))).toContain(t.carriedOver);
  });

  it("warns from 30 days before the end date", () => {
    expect(card(list([view({ state: "open", valid_until: "2027-01-20" })]))).toContain("Proof ends on Jan 20, 2027.");
    expect(card(list([view({ state: "open", valid_until: "2027-01-20" })]))).toContain(words(t.renewSoon));
    expect(card(list([view({ state: "open", valid_until: "2027-06-20" })]))).not.toContain(words(t.renewSoon));
  });

  it("warns, but does not stop, when Pickup or Last mile has no active driver", () => {
    const html = card(list([view()]), { drivers: 0 });
    expect(html).toContain(words(t.noDriver));
    expect(off(button(html, t.action.approve))).toBe(false);
  });

  it("says why Approve is off, document by document", () => {
    const html = card(list([view({ documents: [doc("approved", { expiry_date: null })] })]));
    expect(off(button(html, t.action.approve))).toBe(true);
    expect(html).toContain(words(t.blocker.no_end_date));
  });

  it("says so when the documents cannot be read", () => {
    const html = card(list([view({ documents: [doc("unknown", { document_id: null })] })], { documents_available: false }));
    expect(html).toContain(words(t.documentsUnavailable));
    expect(off(button(html, t.action.approve))).toBe(true);
  });

  it("hides every decision button without carriers:manage", () => {
    const all = list([
      view({ documents: [doc("waiting")] }),
      view({ service: "freight", state: "open" }),
      view({ service: "last_mile", state: "stopped" }),
    ]);
    const html = card(all, { manage: false, review: false });
    for (const label of Object.values(t.action)) expect(button(html, label)).toBe("");
  });

  it("offers document review only with compliance:review", () => {
    const waiting = list([view({ documents: [doc("waiting")] })]);
    expect(button(card(waiting), t.document.approve)).not.toBe("");
    expect(button(card(waiting, { review: false }), t.document.approve)).toBe("");
    expect(button(card(waiting, { review: false }), t.document.open)).toBe("");
  });

  it("shows the old and the new details of a change", () => {
    const html = card(list([view({ state: "open", pending_details: { country: "PH", cities: ["Davao"], modes: [], routes: "" } })]));
    expect(html).toContain(t.approvedNow);
    expect(html).toContain(t.asked);
    expect(html).toContain("Davao");
    expect(html).toContain("Cebu");
  });

  it("claims no lost work while the checks are off", () => {
    expect(card(list([view({ state: "stopped" })], { enforced: false }))).toContain(words(t.notEnforced));
    expect(card(list([view({ state: "stopped" })]))).not.toContain(words(t.notEnforced));
    const stop = dialog({ enforced: false });
    expect(stop).toContain(words(t.dialog.stopNotEnforced));
    expect(stop).not.toContain(words(t.dialog.stopEnforced));
  });

  it("reads in Arabic", () => {
    const html = card(list([view({ state: "open", carried_over: true })]), { locale: "ar" });
    expect(html).toContain(ar.partnerServices.carriedOver);
    expect(html).toContain("rtl:tracking-normal");
  });
});

describe("a decision", () => {
  it("says the partner is not active yet on Approve", () => {
    const html = dialog({ kind: "approve", view: view(), partnerActive: false });
    expect(html).toContain(words(t.partnerNotActive));
    expect(dialog({ kind: "approve", view: view() })).not.toContain(words(t.partnerNotActive));
  });

  it("needs a reason to send back or stop", () => {
    expect(off(button(dialog(), t.dialog.confirm.stop))).toBe(true);
    expect(off(button(dialog({ reason: "No insurance" }), t.dialog.confirm.stop))).toBe(false);
    expect(off(button(dialog({ kind: "sendBack", view: view() }), t.dialog.confirm.sendBack))).toBe(true);
  });

  it("shows the open work before Stop can be confirmed", () => {
    const loading = dialog({ reason: "x", work: undefined });
    expect(loading).toContain(words(t.work.loading));
    expect(off(button(loading, t.dialog.confirm.stop))).toBe(true);

    const html = dialog({ reason: "x", work: {
      carrier: { parcels: 3, truck_bookings: [{ id: "t1", awb: "AWB-1", status: "accepted" }], truck_bookings_total: 340 },
      boxes: { data: [{ id: "b1", customer_name: "Sample Customer", boxes: 2 }], total: 140 }, packing: 0, packingFailed: 0,
    } });
    expect(html).toContain("Parcels on the way: 3");
    expect(html).toContain("1 of 340");
    expect(html).toContain("1 of 140");
    expect(html).toContain("AWB-1");
    expect(html).toContain("Sample Customer");
    expect(off(button(html, t.dialog.confirm.stop))).toBe(false);
  });

  it("asks for an extra tick when the open work cannot be loaded", () => {
    const work = { carrier: null, boxes: null, packing: null, packingFailed: null };
    const html = dialog({ reason: "x", work });
    expect(html).toContain(words(t.work.failed));
    expect(off(button(html, t.dialog.confirm.stop))).toBe(true);
    expect(off(button(dialog({ reason: "x", work, unseen: true }), t.dialog.confirm.stop))).toBe(false);
  });

  it("says a waiting change is dropped and accepted work continues", () => {
    const html = dialog({ view: view({ state: "open", pending_details: view().details }) });
    expect(html).toContain(words(t.dialog.dropsChange));
    expect(html).toContain(words(t.dialog.workContinues));
    expect(dialog()).not.toContain(words(t.dialog.dropsChange));
  });

  it("keeps the reason and shows the server's words after a conflict", () => {
    const html = dialog({ reason: "No insurance", problem: { kind: "changed", detail: "Changed elsewhere." } });
    expect(html).toContain("No insurance");
    expect(html).toContain("Changed elsewhere.");
    expect(html).toContain('role="alert"');
  });

  it("says in the reader's language that the newest version is loaded", () => {
    const over = { reason: "x", problem: { kind: "changed" as const, detail: "" } };
    expect(dialog(over)).toContain(words(t.problem.changed));
    expect(dialog(over, "ar")).toContain(ar.partnerServices.problem.changed);
    const more = dialog({ reason: "x", problem: { kind: "changed", detail: "These documents are not ready: Insurance." } });
    expect(more).toContain(words(t.problem.changed));
    expect(more).toContain("These documents are not ready: Insurance.");
  });

  it("compares the old and new details before sending a change back", () => {
    const changed = view({ state: "open", pending_details: { country: "PH", cities: ["Davao"], modes: [], routes: "" } });
    const html = dialog({ kind: "sendBack", view: changed });
    expect(html).toContain(t.approvedNow);
    expect(html).toContain("Davao");
  });

  it("names the approved services that a refused approved document sends back", () => {
    const over = { kind: "rejectDocument" as const, view: view(), affected: ["pickup", "freight"] as const };
    const html = dialog({ ...over, affected: [...over.affected], documentState: "approved" });
    expect(html).toContain(t.name.pickup);
    expect(html).toContain(t.name.freight);
    expect(html).toContain("Work already accepted continues.");
    expect(dialog({ ...over, affected: [...over.affected], documentState: "waiting" })).not.toContain("sends back");
    expect(dialog({ kind: "rejectDocument", view: view(), affected: [], documentState: "approved" })).not.toContain("sends back");
  });

  it("names the cut lists by how many are shown", () => {
    const html = dialog({ reason: "x", work: {
      carrier: { parcels: 0, truck_bookings: [{ id: "t1", awb: "A", status: "accepted" }], truck_bookings_total: 340 },
      boxes: { data: [{ id: "b1", customer_name: "Sample Customer", boxes: 1 }], total: 140 }, packing: 0, packingFailed: 0,
    } });
    expect(html).toContain('aria-label="Truck bookings: 1 of 340"');
    expect(html).toContain('aria-label="Box orders with the customer: 1 of 140"');
  });

  it("says that stopping Pickup also closes Balikbayan Box, and claims no loss while the checks are off", () => {
    expect(dialog({ closesBoxes: true })).toContain(words(t.dialog.closesBoxes));
    const off = dialog({ closesBoxes: true, enforced: false });
    expect(off).toContain(words(t.dialog.closesBoxesNotEnforced));
    expect(off).not.toContain(words(t.dialog.closesBoxes));
    expect(dialog()).not.toContain(words(t.dialog.closesBoxes));
  });

  it("drops the button when the decision no longer applies", () => {
    const html = dialog({ view: view({ state: "waiting" }), reason: "x" });
    expect(html).toContain(words(t.dialog.gone));
    expect(button(html, t.dialog.confirm.stop)).toBe("");
  });
});

describe("refusing an approved document", () => {
  const code = doc("approved").code;
  const services = [
    view({ state: "open" }),
    view({ service: "freight", state: "expired" }),
    view({ service: "last_mile", state: "paused" }),
    view({ service: "balikbayan_box", state: "waiting" }),
    view({ service: "hub", state: "open", carried_over: true }),
    view({ service: "microhub", state: "open", details: { country: "UAE", cities: [], modes: [], routes: "" } }),
  ];

  it("sends back only approved services that rest on the same document", () => {
    expect(restingOn(services, { country: "PH", code })).toEqual(["pickup", "freight", "last_mile"]);
    expect(restingOn(services, { country: "PH", code: "OTHER" })).toEqual([]);
  });
});

describe("Balikbayan Box when Pickup goes", () => {
  const box = view({ service: "balikbayan_box", state: "open" });
  const pickup = view({ state: "open" });
  const approved = doc("approved");

  it("closes with a stopped Pickup, or a refused document Pickup rests on", () => {
    expect(closesBoxes([pickup, box], "stop", "pickup")).toBe(true);
    expect(closesBoxes([pickup, box], "rejectDocument", "freight", approved)).toBe(true);
    expect(closesBoxes([pickup, box], "rejectDocument", "pickup", doc("waiting"))).toBe(false);
    expect(closesBoxes([view({ state: "waiting" }), box], "rejectDocument", "pickup", approved)).toBe(false);
    expect(closesBoxes([pickup], "stop", "pickup")).toBe(false);
  });

  it("is said in the dialog for the refusal too, by the same rule for the checks", () => {
    const over = { kind: "rejectDocument" as const, view: view(), closesBoxes: true };
    expect(dialog(over)).toContain(words(t.dialog.closesBoxes));
    expect(dialog({ ...over, enforced: false })).toContain(words(t.dialog.closesBoxesNotEnforced));
  });
});

describe("the driver count", () => {
  it("tells loading from a failed read", () => {
    const html = (drivers: number | null | undefined) =>
      render(<ServicesList carrierId="c1" list={list([])} drivers={drivers} canManage canReview busy={false}
        today={new Date(2027, 0, 2)} onDecide={noop} onApproveDocument={noop} onRejectDocument={noop} />);
    expect(html(undefined)).toContain(words(t.driversLoading));
    expect(html(undefined)).not.toContain(words(t.driversUnknown));
    expect(html(null)).toContain(words(t.driversUnknown));
  });
});

describe("the file shown under a document", () => {
  it("is never one read for another upload", () => {
    const old = { id: "d1", url: "blob:old" };
    expect(fileFor(old, "d1")).toBe(old);
    expect(fileFor(old, "d2")).toEqual({});
  });
});

describe("the history", () => {
  // Every action the carrier service writes.
  const written = ["saved", "submitted", "approved", "sent_back", "stopped", "paused", "resumed",
    "renewed", "proof_rejected", "carried_over"];

  it("names every action in both languages", () => {
    expect([...HISTORY_ACTIONS].sort()).toEqual([...written].sort());
    for (const action of written) {
      for (const messages of [en, ar]) {
        expect((messages.partnerServices.history.action as Record<string, string>)[action]).toBeTruthy();
      }
    }
  });
});

describe("the page headers on a phone", () => {
  const source = (path: string) => readFileSync(join(process.cwd(), "src/app/(dashboard)", path), "utf8");

  it("let the row wrap", () => {
    expect(source("carriers/[id]/page.tsx")).toContain('flex flex-wrap items-start justify-between gap-4');
    expect(source("carriers/page.tsx")).toContain('flex flex-wrap items-center justify-between gap-3');
  });
});

describe("the waiting list", () => {
  const line = { carrier_id: "c1", carrier_name: "Sample Partner", service: "pickup" as const, submitted_at: "2027-01-01T08:00:00Z", is_change: true };

  it("links to the partner and says when the list is cut", () => {
    const html = render(<WaitingLines applications={[line]} total={340} />);
    expect(html).toContain('href="/carriers/c1"');
    expect(html).toContain("Sample Partner");
    expect(html).toContain("1 of 340");
  });

  it("is hidden when empty", () => {
    expect(render(<WaitingLines applications={[]} total={0} />)).toBe("");
  });
});

describe("the partner page", () => {
  const page = readFileSync(join(process.cwd(), "src/app/(dashboard)/carriers/[id]/page.tsx"), "utf8");

  it("no longer shows or edits the old Compliance status", () => {
    expect(page).not.toMatch(/compliance_status|Compliance \/ KYB|ComplianceStatus/);
    expect(page).toContain("<ServicesCard");
    expect(page).toContain("Review &amp; Approve");
  });
});

describe("compliance names", () => {
  it("names a partner", () => {
    expect(buildEntityNames([], [{ id: "c1", name: "Sample Partner" }]).get("c1")).toBe("Sample Partner");
  });
});

describe("open work of box orders without their packing", () => {
  const work = (packing: number | null, packingFailed: number | null) => ({
    carrier: { parcels: 0, truck_bookings: [], truck_bookings_total: 0 }, boxes: { data: [], total: 0 }, packing, packingFailed,
  });

  it("has its own lines", () => {
    const html = dialog({ reason: "x", work: work(4, 2) });
    expect(html).toContain("Box orders, packing on its way: 4");
    expect(html).toContain("Box orders, packing failed: 2");
    expect(dialog({ reason: "x", work: work(4, 2) }, "ar")).toContain(ar.partnerServices.work.packing.split("{")[0]);
  });

  it("asks for the extra tick when one could not be counted", () => {
    const html = dialog({ reason: "x", work: work(null, 0) });
    expect(html).not.toContain("packing on its way");
    expect(html).toContain(words(t.work.failed));
    expect(off(button(html, t.dialog.confirm.stop))).toBe(true);
  });
});

describe("an end date that has passed", () => {
  it("says ended, also for a paused service and its document", () => {
    const html = card(list([view({
      state: "paused", paused: true, valid_until: "2027-01-01",
      documents: [doc("expired", { expiry_date: "2027-01-01" })],
    })]));
    expect(html).toContain("Proof ended on Jan 1, 2027.");
    expect(html).toContain("Ended Jan 1, 2027");
    expect(html).not.toContain("Proof ends on");
  });
});

describe("renewed documents", () => {
  it("are said to wait on the Compliance page", () => {
    const html = render(<RenewalsNote />);
    expect(html).toContain(words(t.waiting.renewals));
    expect(html).toContain('href="/compliance"');
  });
});
