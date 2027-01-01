import { describe, expect, it } from "@jest/globals";
import { CONTAINER_BOARD_COLUMNS, type ContainerStatus } from "./hub-transfer";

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
