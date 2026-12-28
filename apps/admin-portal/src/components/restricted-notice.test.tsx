import { describe, expect, it } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import en from "../../messages/en.json";
import { RestrictedBanner } from "./restricted-notice";
import { refusalText } from "@/lib/team/view";

const render = (standing?: { state: string; restriction_note?: string | null }) =>
  renderToStaticMarkup(
    <NextIntlClientProvider locale="en" messages={en}>
      <RestrictedBanner standing={standing} />
    </NextIntlClientProvider>,
  );

describe("the notice of a restricted company", () => {
  it("is shown with the reason", () => {
    const html = render({ state: "restricted", restriction_note: "An invoice is overdue." });
    expect(html).toContain("Your company can finish its current work but cannot take new orders.");
    expect(html).toContain("An invoice is overdue.");
  });

  it("reads well for staff, who get no reason", () => {
    const html = render({ state: "restricted" });
    expect(html).toContain(en.restricted.message);
    expect(html).not.toContain("Reason");
  });

  it("is not shown otherwise", () => {
    expect(render({ state: "active" })).toBe("");
    expect(render(undefined)).toBe("");
  });
});

describe("a refused invitation", () => {
  it("shows the gateway's sentence", () => {
    const sentence = "This company cannot take new orders right now. Work already accepted can be finished.";
    expect(refusalText(403, JSON.stringify({ error: { code: "COMPANY_RESTRICTED", message: sentence } }))).toBe(sentence);
    expect(refusalText(403, JSON.stringify({ error: { code: "FORBIDDEN", message: "insufficient permissions for x" } })))
      .toBe("You don't have permission to do this.");
  });
});
