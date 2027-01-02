import { describe, expect, it } from "@jest/globals";
import { begin, closeForm, finish, hasForm, openForm, saved, type Desk } from "./desk";

const idle: Desk = { opened: "pickup", busy: null };
const uploading: Desk = { opened: "pickup", busy: "pickup" };

describe("the desk", () => {
  it("opens and closes a form while nothing runs", () => {
    expect(openForm(idle, "freight")).toEqual({ opened: "freight", busy: null });
    expect(closeForm(idle)).toEqual({ opened: null, busy: null });
  });

  it("keeps the open form while an upload or a save runs", () => {
    expect(openForm(uploading, "freight")).toBe(uploading);
    expect(closeForm(uploading)).toBe(uploading);
  });

  it("starts one thing at a time", () => {
    expect(begin(idle, "pickup")).toEqual(uploading);
    expect(begin(uploading, "freight")).toBeNull();
    expect(finish(uploading)).toEqual(idle);
  });

  it("closes only the form of the service that was saved", () => {
    expect(saved(idle, "pickup")).toEqual({ opened: null, busy: null });
    expect(saved({ opened: "freight", busy: null }, "pickup")).toEqual({ opened: "freight", busy: null });
  });

  it("has no form for a stopped service only", () => {
    expect(hasForm("stopped")).toBe(false);
    for (const state of ["not_offered", "draft", "waiting", "open", "sent_back", "paused", "expired"] as const) {
      expect(hasForm(state)).toBe(true);
    }
  });
});
