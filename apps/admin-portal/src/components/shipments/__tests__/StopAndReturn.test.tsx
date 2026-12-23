import { describe, expect, it, jest } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import en from "../../../../messages/en.json";

let permissions: string[] = [];
jest.mock("@/hooks/usePermissions", () => ({
  usePermissions: () => ({ hasPermission: (p: string) => permissions.includes(p) }),
}));
// Required after the mock: a jest imported from @jest/globals is not hoisted above imports.
const { StopAndReturn } = jest.requireActual<typeof import("../StopAndReturn")>("../StopAndReturn");

const render = () =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale="en" messages={en}>
      <StopAndReturn shipment={{ id: "1", awb: "CM-1", status: "at_hub", service_type: "standard" }} onStopped={() => {}} />
    </NextIntlClientProvider>,
  );

describe("StopAndReturn", () => {
  it("shows nothing without dispatch:reroute", () => {
    permissions = ["shipments:update", "shipments:cancel"];
    expect(render()).toBe("");
  });
  it("shows the action with it", () => {
    permissions = ["dispatch:reroute"];
    expect(render()).toContain(en.shipments.stop.button);
  });
});
