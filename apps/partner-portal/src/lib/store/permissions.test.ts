import { describe, expect, it } from "@jest/globals";
import { storeCan, todayTabs } from "./permissions";

const manager = ["totes:read", "totes:receive", "store_riders:manage", "store_batches:assign", "store_ledger:read"];
const clerk = ["totes:read", "totes:receive", "totes:release"];

describe("what each store role sees", () => {
  it("gives a manager riders and money but no hand over", () => {
    expect(storeCan(manager)).toEqual({ view: true, receive: true, release: false, riders: true, assign: true, money: true });
    expect(todayTabs(manager)).toEqual(["receive"]);
  });

  it("gives counter staff receiving and hand over, nothing financial", () => {
    expect(storeCan(clerk)).toEqual({ view: true, receive: true, release: true, riders: false, assign: false, money: false });
    expect(todayTabs(clerk)).toEqual(["receive", "handover"]);
  });

  it("gives a user with both roles everything", () => {
    expect(Object.values(storeCan([...manager, ...clerk])).every(Boolean)).toBe(true);
  });
});
