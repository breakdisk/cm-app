import { describe, expect, it } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { RestrictedBanner } from "./restricted-notice";

const render = (standing?: { state: string; restriction_note?: string | null }) =>
  renderToStaticMarkup(<RestrictedBanner standing={standing} />);

describe("the notice of a restricted company", () => {
  it("is shown with the reason", () => {
    const html = render({ state: "restricted", restriction_note: "An invoice is overdue." });
    expect(html).toContain("Your company can finish its current work but cannot take new orders.");
    expect(html).toContain("An invoice is overdue.");
  });

  it("reads well for staff, who get no reason", () => {
    const html = render({ state: "restricted" });
    expect(html).toContain("cannot take new orders.");
    expect(html).not.toContain("Reason");
  });

  it("is not shown otherwise", () => {
    expect(render({ state: "active" })).toBe("");
    expect(render(undefined)).toBe("");
  });
});
