import { describe, expect, test } from "@jest/globals";

import { defaultOffset, localTimeAt, offsetLabel, offsetOptions, OFFSETS } from "@/lib/venues/timezone";

describe("defaultOffset", () => {
  test("follows the operator's own clock", () => {
    // getTimezoneOffset is negative east of UTC.
    expect(defaultOffset(-240)).toBe(240);
    expect(defaultOffset(-480)).toBe(480);
    expect(defaultOffset(0)).toBe(0);
  });

  test("falls back to the first choice for an offset we do not offer", () => {
    expect(defaultOffset(300)).toBe(480);
  });
});

describe("offsetOptions", () => {
  test("is the plain list when the venue's offset is in it", () => {
    expect(offsetOptions(240)).toEqual(OFFSETS);
  });

  test("keeps an unlisted offset selectable, so opening the page cannot change it", () => {
    expect(offsetOptions(330)[0]).toEqual({ label: "UTC+05:30", minutes: 330 });
    expect(offsetOptions(330)).toHaveLength(OFFSETS.length + 1);
  });
});

test("offsetLabel handles both sides of UTC", () => {
  expect(offsetLabel(240)).toBe("UTC+04:00");
  expect(offsetLabel(-210)).toBe("UTC\u221203:30");
});

test("localTimeAt crosses midnight in both directions", () => {
  const now = new Date("2026-12-24T22:30:00Z");
  expect(localTimeAt(240, now)).toBe("02:30");
  expect(localTimeAt(0, now)).toBe("22:30");
  expect(localTimeAt(-240, new Date("2026-12-24T01:00:00Z"))).toBe("21:00");
});
