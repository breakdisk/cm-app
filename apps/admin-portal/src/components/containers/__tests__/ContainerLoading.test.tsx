import { describe, expect, it } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import type { ComponentProps } from "react";
import type { LoadingView } from "@/lib/api/container-loading";
import en from "../../../../messages/en.json";
import { ContainerLoadingView } from "../ContainerLoading";

const view = (status: LoadingView["status"]): LoadingView => ({
  id: "0a1b2c3d-0000-0000-0000-000000000000",
  status,
  transport_mode: "sea",
  origin_hub_id: "h1",
  origin_hub_name: "Dubai",
  destination_hub_id: "h2",
  destination_hub_name: "Manila",
  carrier_ref: null,
  estimated_arrival: null,
  pallet_count: 0,
  shipments: [
    { master_awb: "CM-AE1-B0000001X", expected_pieces: 1, loaded_pieces: 1, pieces: ["CM-AE1-B0000001X-001"] },
    {
      master_awb: "CM-AE1-B0000002Y", expected_pieces: 3, loaded_pieces: 2,
      pieces: ["CM-AE1-B0000002Y-001", "CM-AE1-B0000002Y-002"],
    },
  ],
});

const nothing = () => undefined;

const render = (props: Partial<ComponentProps<typeof ContainerLoadingView>> & { view: LoadingView }) =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale="en" timeZone="UTC" messages={en}>
      <ContainerLoadingView
        waiting={0}
        onScan={nothing}
        onUnload={nothing}
        onClose={nothing}
        onReopen={nothing}
        onDepart={nothing}
        {...props}
      />
    </NextIntlClientProvider>,
  );

const t = en.containers;

describe("a container being loaded", () => {
  it("can be scanned into and closed", () => {
    const html = render({ view: view("planning") });
    expect(html).toMatch(/<input[^>]*font-mono/);
    expect(html).toContain("2 of 3 boxes");
    expect(html).toContain(t.close);
    expect(html).toContain(`${t.takeOff} CM-AE1-B0000002Y-002`);
    expect(html).not.toContain(t.depart);
    expect(html).not.toContain(t.reopen);
  });

  it("lists shipments with missing boxes first", () => {
    const html = render({ view: view("planning") });
    expect(html.indexOf("CM-AE1-B0000002Y")).toBeLessThan(html.indexOf("CM-AE1-B0000001X"));
  });

  it("keeps the scan field on while something is being saved", () => {
    const html = render({ view: view("planning"), busy: true, waiting: 2 });
    expect(html).not.toMatch(/<input[^>]*font-mono[^>]*disabled/);
    expect(html).toContain("2 scans waiting");
  });

  it("announces the last scan in large type", () => {
    const html = render({ view: view("planning"), last: { awb: "X", tone: "error", message: "Scan it into the hub first." } });
    expect(html).toMatch(/role="status"[^>]*>.*text-2xl.*Scan it into the hub first\./);
    const lost = render({ view: view("planning"), last: { awb: "X", tone: "error", lost: true } });
    expect(lost).toContain("Not saved. Scan it again.");
  });

  it("names the shipments that stop it from closing", () => {
    const refusal = { status: 409, code: "part_loaded", message: "Some shipments are missing boxes.", awbs: ["CM-AE1-B0000009Z"] };
    const html = render({ view: view("planning"), refusal });
    expect(html).toMatch(/role="alert".*Some shipments are missing boxes\..*CM-AE1-B0000009Z/);
  });
});

describe("a closed container", () => {
  it("can be reopened or sent off, and nothing goes in or out", () => {
    const html = render({ view: view("manifested") });
    expect(html).not.toContain("<input");
    expect(html).not.toContain(t.takeOff);
    expect(html).toContain(t.reopen);
    expect(html).toContain(t.depart);
  });
});

describe("a container that left", () => {
  it("shows only its list", () => {
    const html = render({ view: view("in_transit") });
    expect(html).toContain("CM-AE1-B0000001X");
    expect(html).not.toContain("<input");
    expect(html).not.toContain("<button");
  });
});

describe("boxes that were refused", () => {
  const refused = [
    { awb: "CM-AE1-B0000003Z-001", tone: "error" as const, message: "Some shipments have an unpaid invoice." },
    { awb: "CM-AE1-B0000004A-001", tone: "error" as const, lost: true as const },
  ];

  it("stay on screen after a later box is loaded, and hold up closing", () => {
    const html = render({ view: view("planning"), refused, last: { awb: "X", tone: "ok" } });
    expect(html).toContain("CM-AE1-B0000003Z-001");
    expect(html).toContain("Some shipments have an unpaid invoice.");
    expect(html).toContain("CM-AE1-B0000004A-001");
    expect(html).toContain("Not saved. Scan it again.");
    expect(html).toMatch(new RegExp(`<button[^>]*disabled=""[^>]*>${t.close}`));
  });

  it("stay on screen when someone else closed the container", () => {
    const html = render({ view: view("manifested"), refused });
    expect(html).toContain("CM-AE1-B0000003Z-001");
    expect(html).toContain("Some shipments have an unpaid invoice.");
  });
});
