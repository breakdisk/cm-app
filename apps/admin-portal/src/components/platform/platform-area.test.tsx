import { beforeAll, describe, expect, it } from "@jest/globals";
import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import ar from "../../../messages/ar.json";
import PlatformLayout from "@/app/(platform)/platform/layout";
import { ConfirmDialog } from "@/components/dialog";
import { NoAccess } from "@/components/no-access";

declare const jest: typeof import("@jest/globals")["jest"];
let identity: { user: { platform?: boolean } | null; loading: boolean; failed: boolean };
jest.mock("@/hooks/usePermissions", () => ({ usePermissions: () => identity }));
jest.mock("next/navigation", () => ({ usePathname: () => "/platform" }));
jest.mock("@/lib/auth/sign-out", () => ({ signOut: jest.fn() }));
// No document here: the dialog is drawn where it stands.
jest.mock("react-dom", () => ({ createPortal: (node: ReactNode) => node }));
jest.mock("@/lib/hooks/use-dialog-a11y", () => ({ useDialogA11y: () => ({ current: null }) }));

const layout = () =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale="ar" messages={ar}>
      <PlatformLayout><p>inside</p></PlatformLayout>
    </NextIntlClientProvider>,
  );

describe("the platform area for a company session", () => {
  it("refuses in Arabic and offers the way back", () => {
    identity = { user: { platform: false }, loading: false, failed: false };
    const html = layout();
    expect(html).toContain(ar.platform.noAccess.title);
    expect(html).toContain(ar.platform.goCompany);
    expect(html).toContain('href="/"');
    expect(html).not.toContain("inside");
    expect(html).not.toContain("You don");
  });

  it("does not claim to know the session when it could not be read", () => {
    identity = { user: {}, loading: false, failed: true };
    const html = layout();
    expect(html).toContain(ar.platform.noAccess.uncheckedTitle);
    expect(html).not.toContain(ar.platform.goCompany);
  });
});

describe("shared components", () => {
  // The portal asks for document.body before the mock can ignore it.
  beforeAll(() => { Object.assign(global, { document: { body: null } }); });
  const dialog = (labels: { backLabel?: string; closeLabel?: string }) =>
    renderToStaticMarkup(
      <ConfirmDialog title="t" body="b" confirmLabel="c" onConfirm={async () => {}} onClose={() => {}} {...labels} />,
    );

  it("keep their words unless given others", () => {
    expect(dialog({})).toContain(">Back<");
    expect(dialog({})).toContain('aria-label="Close"');
    expect(renderToStaticMarkup(<NoAccess />)).toContain("Ask your company admin");
  });

  it("take others", () => {
    const html = dialog({ backLabel: "رجوع", closeLabel: "إغلاق" });
    expect(html).toContain(">رجوع<");
    expect(html).toContain('aria-label="إغلاق"');
  });
});
