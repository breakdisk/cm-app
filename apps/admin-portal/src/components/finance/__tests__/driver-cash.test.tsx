import { describe, expect, it, jest } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import type { ReactElement } from "react";
import en from "../../../../messages/en.json";
import ar from "../../../../messages/ar.json";
import { cashErrorKey, parseCashAmount } from "@/lib/finance/driver-cash";

let permissions: string[] = [];
jest.mock("@/hooks/usePermissions", () => ({
  usePermissions: () => ({ loading: false, hasPermission: (p: string) => permissions.includes(p) }),
}));

// What the dialog hands the hook is what Escape calls.
let escape = () => {};
jest.mock("@/lib/hooks/use-dialog-a11y", () => ({
  useDialogA11y: (_open: boolean, onClose: () => void) => {
    escape = onClose;
    return { current: null };
  },
}));

// Required after the mock: an imported `jest` does not get hoisted above imports.
// eslint-disable-next-line @typescript-eslint/no-require-imports
const CashPage = require("@/app/(dashboard)/finance/cash/page").default as () => ReactElement;
// eslint-disable-next-line @typescript-eslint/no-require-imports
const { Dialog, RecordCashDialog } = require("../driver-cash") as typeof import("../driver-cash");

function render(node: ReactElement, locale: "en" | "ar" = "en") {
  return renderToStaticMarkup(
    <NextIntlClientProvider locale={locale} messages={locale === "en" ? en : ar} timeZone="UTC">
      {node}
    </NextIntlClientProvider>,
  );
}

describe("/finance/cash", () => {
  it("shows the screen only to people who may reconcile payments", () => {
    permissions = ["payments:read"];
    expect(render(<CashPage />)).toContain(en.cash.noAccess);
    expect(render(<CashPage />)).not.toContain(en.cash.payoutsTitle);
    permissions = ["payments:reconcile"];
    expect(render(<CashPage />)).toContain(en.cash.driversTitle);
    expect(render(<CashPage />)).toContain(en.cash.payoutsTitle);
    expect(render(<CashPage />, "ar")).toContain(ar.cash.payoutsTitle);
  });

  it("opens the hand-in dialog with what the driver holds filled in", () => {
    const html = render(
      <RecordCashDialog driverId="d1" name="Juan" heldCents={38_900} currency="AED" onClose={() => {}} onDone={() => {}} />,
    );
    expect(html).toContain("AED");
    expect(html).toContain('role="dialog"');
    expect(html).toContain('value="389.00"');
    expect(html).toContain(en.cash.confirmReceived);
  });
});

describe("a cash dialog", () => {
  it("does not close while its request is running", () => {
    let closed = 0;
    const onClose = () => {
      closed += 1;
    };
    render(<Dialog title="t" busy onClose={onClose}>x</Dialog>);
    escape();
    expect(closed).toBe(0);
    render(<Dialog title="t" busy={false} onClose={onClose}>x</Dialog>);
    escape();
    expect(closed).toBe(1);
  });
});

describe("parseCashAmount", () => {
  it("reads an amount into cents, up to what is held", () => {
    expect(parseCashAmount("389", 38_900)).toBe(38_900);
    expect(parseCashAmount(" 1,000.5 ", 200_000)).toBe(100_050);
    expect(parseCashAmount("0.29", 29)).toBe(29);
  });
  it("refuses nothing, zero, too many decimals and more than is held", () => {
    for (const bad of ["", "0", "-5", "1.234", "abc", "1e3", "10.01"]) {
      expect(parseCashAmount(bad, 1_000)).toBeNull();
    }
  });
});

describe("cashErrorKey", () => {
  it("names the refusals the service can give", () => {
    expect([403, 404, 409, 422, 500, undefined].map(cashErrorKey)).toEqual(
      ["forbidden", "notFound", "conflict", "refused", "unknown", "noAnswer"],
    );
  });
});
