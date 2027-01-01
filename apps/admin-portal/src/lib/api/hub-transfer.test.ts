import { describe, expect, it } from "@jest/globals";
import { CONTAINER_BOARD_COLUMNS, routingBody, type ContainerStatus } from "./hub-transfer";

// Every status: a new one does not compile until it is placed here.
const ON_BOARD: Record<ContainerStatus, boolean> = {
  planning: true, manifested: true, in_transit: true, arrived_at_port: true,
  customs: true, released: true, deconsolidated: true,
  loading: false, sealed: false, delivered: false,
};

describe("the container board", () => {
  it("starts with the containers being loaded", () => {
    expect(CONTAINER_BOARD_COLUMNS[0]).toEqual({ status: "planning", label: "Loading" });
  });

  it("has a column for every status a container can be in", () => {
    const shown = CONTAINER_BOARD_COLUMNS.map((c) => c.status).sort();
    const expected = Object.entries(ON_BOARD).filter(([, on]) => on).map(([s]) => s).sort();
    expect(shown).toEqual(expected);
  });
});

describe("a zone rule", () => {
  const form = { destination_zone: " Cebu ", window: "45", carrier_id: "c1" };

  it("sends carrier_id with a partner rule", () => {
    expect(routingBody("h1", { ...form, routing_type: "carrier" })).toEqual({
      hub_id: "h1", destination_zone: "Cebu", routing_type: "carrier", carrier_id: "c1", auto_fallback_window_mins: 45,
    });
  });

  it("is never a partner rule without a partner", () => {
    expect(routingBody("h1", { ...form, routing_type: "carrier", carrier_id: "" })).toBeNull();
    expect(routingBody("h1", { ...form, routing_type: "auto", carrier_id: "" })).not.toHaveProperty("carrier_id");
    expect(routingBody("h1", { ...form, routing_type: "own_driver" })).not.toHaveProperty("carrier_id");
  });

  it("needs a zone", () => {
    expect(routingBody("h1", { ...form, destination_zone: "  ", routing_type: "auto" })).toBeNull();
  });
});
