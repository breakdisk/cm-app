import { peso, monthToDate, cashDue, findCashDue } from "../money";
import type { OrderListItem } from "../api/orders";

function order(p: Partial<OrderListItem>): OrderListItem {
  return {
    order_id: "id",
    status: "delivered",
    grand_total_cents: 1000,
    goods_total_cents: 800,
    delivery_fee_cents: 150,
    tip_cents: 50,
    stops_total: 1,
    vendor_names: "Kuya's",
    payment_method: "cod",
    payment_status: "pending",
    prepaid_amount_cents: 0,
    cod_amount_cents: 1000,
    placed_at: new Date().toISOString(),
    delivered_at: null,
    ...p,
  };
}

describe("peso", () => {
  it("formats cents as pesos with two decimals", () => {
    expect(peso(41200)).toBe("₱412.00");
    expect(peso(0)).toBe("₱0.00");
    expect(peso(5)).toBe("₱0.05");
  });
});

describe("monthToDate", () => {
  it("counts only delivered orders", () => {
    const rollup = monthToDate([
      order({ status: "delivered", grand_total_cents: 1000 }),
      order({ status: "cancelled", grand_total_cents: 9999 }),
      order({ status: "delivering", grand_total_cents: 5000 }),
    ]);
    expect(rollup.cents).toBe(1000);
    expect(rollup.count).toBe(1);
  });

  it("excludes orders from previous months", () => {
    const old = new Date();
    old.setMonth(old.getMonth() - 2);
    const rollup = monthToDate([
      order({ status: "delivered", grand_total_cents: 1000 }),
      order({ status: "delivered", grand_total_cents: 7777, placed_at: old.toISOString() }),
    ]);
    expect(rollup.cents).toBe(1000);
  });

  it("is zero for no orders rather than throwing", () => {
    expect(monthToDate([])).toEqual({ cents: 0, count: 0 });
  });
});

describe("cashDue", () => {
  it("finds the order still in flight", () => {
    const inflight = order({ status: "delivering", order_id: "live", grand_total_cents: 4200 });
    expect(cashDue([order({}), inflight])?.order_id).toBe("live");
  });

  it("is null when everything is finished", () => {
    expect(cashDue([order({ status: "delivered" }), order({ status: "cancelled" })])).toBeNull();
  });

  /** Newest first is how the list arrives; the newest live one is the answer. */
  it("picks the most recent when several are in flight", () => {
    const newer = order({ status: "collecting", order_id: "newer" });
    const older = order({ status: "delivering", order_id: "older" });
    expect(cashDue([newer, older])?.order_id).toBe("newer");
  });

  /**
   * The wrong-money bug this filter exists to stop: a card-paid order is in
   * flight exactly like a cash one, and before `cod_amount_cents` existed the
   * panel showed its grand total under "CASH DUE AT THE DOOR" — telling
   * someone who had already paid to go and find the full amount.
   */
  it("ignores an in-flight order that was already paid online", () => {
    const prepaid = order({
      status: "delivering",
      order_id: "prepaid",
      grand_total_cents: 4200,
      payment_method: "online",
      payment_status: "captured",
      prepaid_amount_cents: 4200,
      cod_amount_cents: 0,
    });
    expect(cashDue([prepaid])).toBeNull();
  });

  /** A partly prepaid order still owes the remainder, and only the remainder. */
  it("still finds an in-flight order that is only partly prepaid", () => {
    const mixed = order({
      status: "delivering",
      order_id: "mixed",
      grand_total_cents: 4200,
      payment_method: "online",
      payment_status: "captured",
      prepaid_amount_cents: 4000,
      cod_amount_cents: 200,
    });
    expect(cashDue([mixed])?.cod_amount_cents).toBe(200);
  });
});

describe("findCashDue", () => {
  const a = order({ order_id: "a", status: "placed", vendor_names: "Refused Diner" });
  const b = order({ order_id: "b", status: "collecting", vendor_names: "Kuya's" });

  it("skips an order every restaurant refused and falls back to the next", async () => {
    const asked: string[] = [];
    const due = await findCashDue([a, b], async (id) => {
      asked.push(id);
      return id === "a";
    });
    expect(due?.order_id).toBe("b");
    expect(asked).toEqual(["a", "b"]);
  });

  it("is null when the only in-flight cash order was refused", async () => {
    expect(await findCashDue([a], async () => true)).toBeNull();
  });

  it("keeps the order when the refusal check fails, rather than hiding cash owed", async () => {
    const due = await findCashDue([a], async () => {
      throw new Error("offline");
    });
    expect(due?.order_id).toBe("a");
  });

  it("never asks about an order with nothing owed", async () => {
    const asked: string[] = [];
    await findCashDue([order({ status: "delivered" })], async (id) => {
      asked.push(id);
      return false;
    });
    expect(asked).toEqual([]);
  });
});

describe("monthToDate after a refusal", () => {
  it("counts the cash actually handed over, not the original total", () => {
    const rollup = monthToDate([order({ grand_total_cents: 1000, cod_amount_cents: 600 })]);
    expect(rollup.cents).toBe(600);
  });
});
