import { describe, expect, it, jest } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import en from "../../../../messages/en.json";

// Required after the mocks: a jest imported from @jest/globals is not hoisted above imports.
jest.mock("../OpenCases", () => ({ OpenCases: () => null }));
jest.mock("../StorePicker", () => ({ StorePicker: () => null }));
const { HubStoreParcels } = jest.requireActual<typeof import("../HubStoreParcels")>("../HubStoreParcels");

const render = (canRead: boolean) =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale="en" timeZone="UTC" messages={en}>
      <HubStoreParcels hubId="h1" canRead={canRead} />
    </NextIntlClientProvider>,
  );

describe("the hub's scan choices", () => {
  it("start with scanning in, which needs no store", () => {
    const html = render(true);
    expect(html).toMatch(/checked=""[^>]*\/>Scan into the hub/);
    expect(html).not.toContain(en.stores.chooseStoreFirst);
    expect(html).not.toMatch(/<input[^>]*font-mono[^>]*disabled=""/);
  });

  it("leave scanning in out for someone who may not read shipments", () => {
    const html = render(false);
    expect(html).not.toContain(en.stores.action.induct);
    expect(html).toMatch(/checked=""[^>]*\/>Assign to a MicroHub/);
  });
});
