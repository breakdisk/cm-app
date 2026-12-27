import { describe, expect, it } from "@jest/globals";
import {
  STATES, actionsFor, adminHelp, adminInviteText, afterDone, approveChoices, approvedText, dismissal, historyChanges, nameMatches, pastTrialDay,
  refusalKind, rejectedText, storedDay, utcDay, utcTime,
  type Action, type CompanyState, type Level, badCurrency
} from "./view";

describe("actionsFor", () => {
  const table: Record<CompanyState, Record<Level, Action[]>> = {
    draft:        { owner: [], reviewer: [] },
    under_review: { owner: ["approve", "reject"], reviewer: ["approve", "reject"] },
    rejected:     { owner: [], reviewer: [] },
    active:       { owner: ["plan", "restrict", "close"], reviewer: [] },
    restricted:   { owner: ["plan", "reopen", "close"], reviewer: [] },
    closed:       { owner: ["reopen"], reviewer: [] },
  };

  it.each(STATES.flatMap((s) => (["owner", "reviewer"] as const).map((l) => [s, l] as const)))(
    "%s for %s", (state, level) => {
      expect(actionsFor(state, level)).toEqual(table[state][level]);
    },
  );
});

describe("ready texts", () => {
  it("names the company that was approved, without a link", () => {
    const text = approvedText("Acme Movers");
    expect(text).toContain("Acme Movers");
    expect(text).toContain("CargoMarket");
    expect(text).not.toContain("LogisticOS");
    expect(text).not.toMatch(/https?:|www\./);
  });

  it("gives the company and the reason of a rejection", () => {
    const text = rejectedText("Acme Movers", "  The trade licence is missing. ");
    expect(text).toContain("Acme Movers");
    expect(text).toContain("The trade licence is missing.");
    expect(text).not.toMatch(/https?:|www\.|missing\.\./);
  });
});

describe("dates", () => {
  it("are read in UTC", () => {
    expect(utcDay("2030-01-31T23:59:59Z")).toBe("31 Jan 2030");
    expect(utcTime("2030-01-31T23:59:59Z")).toBe("31 Jan 2030, 23:59 UTC");
    expect(storedDay("2030-01-31T23:59:59Z")).toBe("2030-01-31");
    expect(storedDay(null)).toBe("");
  });
});

describe("historyChanges", () => {
  it("keeps what a person understands, and only what changed", () => {
    expect(historyChanges({
      old_value: { state: "under_review", status: "draft", review: "waiting", plan: "starter", trial_ends_at: null, currency: "AED" },
      new_value: { state: "active", status: "active", review: null, plan: "growth", trial_ends_at: "2030-02-01T23:59:59Z", currency: "AED" },
    })).toEqual([
      { field: "state", from: "under_review", to: "active" },
      { field: "plan", from: "starter", to: "growth" },
      { field: "trial_ends_at", from: null, to: "2030-02-01T23:59:59Z" },
    ]);
    expect(historyChanges({ old_value: null, new_value: null })).toEqual([]);
  });
});

describe("adminHelp", () => {
  const levels = ["owner", "reviewer"] as const;
  const open = (state: CompanyState) => state === "active" || state === "restricted";

  it.each(STATES.flatMap((s) => levels.map((l) => [s, l] as const)))("%s for %s", (state, level) => {
    const without = open(state) ? (level === "owner" ? "invite" : "warn") : "none";
    expect(adminHelp({ state, admin_count: 0 }, level)).toBe(without);
    expect(adminHelp({ state, admin_count: 0, admin_invitation: {} }, level)).toBe(open(state) ? "pending" : "none");
    expect(adminHelp({ state, admin_count: 1 }, level)).toBe("none");
    expect(adminHelp({ state }, level)).toBe("none");
  });
});

describe("adminInviteText", () => {
  it("is the whole message", () => {
    expect(adminInviteText({ firstName: "Ada", company: "Acme", email: "ada@example.test", link: "https://x.test/join?token=1" }))
      .toBe("Hi Ada, CargoMarket invited you to be the admin of Acme. Open this link and sign in with ada@example.test: " +
        "https://x.test/join?token=1 The link works for 7 days.");
  });
});

describe("historyChanges of an admin invitation", () => {
  it("shows the address added and removed", () => {
    const who = { admin_email: "ada@example.test" };
    expect(historyChanges({ old_value: null, new_value: who }))
      .toEqual([{ field: "admin_email", from: null, to: "ada@example.test" }]);
    expect(historyChanges({ old_value: who, new_value: null }))
      .toEqual([{ field: "admin_email", from: "ada@example.test", to: null }]);
  });

  it("keeps the address of a new link, which does not change it", () => {
    const who = { admin_email: "ada@example.test" };
    expect(historyChanges({ old_value: who, new_value: who }))
      .toEqual([{ field: "admin_email", from: "ada@example.test", to: "ada@example.test" }]);
  });
});

describe("refusalKind", () => {
  const body = (message: string, code = "FORBIDDEN") => JSON.stringify({ error: { code, message } });

  it.each([
    [401, "", "ended"],
    [403, body("Missing permission for platform_refused"), "ended"],
    [403, body("Missing permission for platform:manage"), "owner_only"],
    [403, body("x", "COMPANY_SESSION"), "company"],
    [403, "nonsense", "general"],
    [404, "", "not_found"],
    [409, body("This cannot be done while the company is closed.", "CONFLICT"), "conflict"],
    [422, "plain text", "invalid"],
    [400, "", "invalid"],
    [429, "", "busy"],
    [500, "", "general"],
    [0, "", "general"],
  ])("%s %s", (status, text, kind) => {
    expect(refusalKind(status, text)).toBe(kind);
  });
});

describe("closing a company", () => {
  it("needs its name typed, surrounding spaces aside", () => {
    expect(nameMatches(" Acme ", "Acme")).toBe(true);
    expect(nameMatches("acme", "Acme")).toBe(false);
    expect(nameMatches("", "Acme")).toBe(false);
  });
});

describe("a trial date", () => {
  // Already the 11th east of UTC.
  const now = new Date("2030-01-10T23:30:00Z");

  it("cannot be newly set before today, in UTC", () => {
    expect(pastTrialDay("2030-01-09", "", now)).toBe(true);
    expect(pastTrialDay("2030-01-10", "", now)).toBe(false);
    expect(pastTrialDay("", "", now)).toBe(false);
  });

  it("can stay as it is stored", () => {
    expect(pastTrialDay("2029-01-01", "2029-01-01", now)).toBe(false);
    expect(pastTrialDay("2029-01-02", "2029-01-01", now)).toBe(true);
  });
});

describe("approveChoices", () => {
  const typed = { plan: "growth", day: "2030-02-01", currency: "AED" } as const;

  it("sends an owner's choices, without the empty ones", () => {
    expect(approveChoices("owner", typed)).toEqual({ plan: "growth", trial_ends_on: "2030-02-01", currency: "AED" });
    expect(approveChoices("owner", { plan: "starter", day: "", currency: "" })).toEqual({ plan: "starter" });
  });

  it("sends nothing for a reviewer, whatever was typed before the level changed", () => {
    expect(approveChoices("reviewer", typed)).toEqual({});
  });
});

describe("a dialog with a change on its way", () => {
  it("cannot be dismissed", () => {
    let closed = 0;
    const close = () => { closed += 1; };
    dismissal(true, close)();
    expect(closed).toBe(0);
    dismissal(false, close)();
    expect(closed).toBe(1);
  });

  it("is the only one its success closes", () => {
    expect(afterDone("close", "close")).toBeNull();
    expect(afterDone("plan", "close")).toBe("plan");
    expect(afterDone(null, "close")).toBeNull();
  });
});

describe("badCurrency", () => {
  it("is true only for something typed that is not three letters", () => {
    for (const ok of ["", "PHP"]) expect(badCurrency(ok)).toBe(false);
    for (const bad of ["A", "A1", "PHPX", "12"]) expect(badCurrency(bad)).toBe(true);
  });
});
