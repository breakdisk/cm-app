import { describe, expect, it } from "@jest/globals";
import { canOpenPath, firstPage } from "./menu";
import { ROLE_PERMISSIONS } from "@/hooks/usePermissions";
import { filterNav } from "@/lib/stores/access";

const as = (role: string) => (p: string) => (ROLE_PERMISSIONS[role] ?? []).includes(p);

describe("firstPage", () => {
  it("is the first page each staff role may open", () => {
    expect(firstPage(as("tenant_admin"))).toBe("/dispatch");
    expect(firstPage(as("dispatcher"))).toBe("/dispatch");
    expect(firstPage(as("readonly"))).toBe("/dispatch");
    expect(firstPage(as("finance"))).toBe("/finance");
    expect(firstPage(as("hub_scanner"))).toBe("/shipments");
    expect(firstPage(as("vendor"))).toBeNull();
  });
});

describe("canOpenPath", () => {
  it("follows the longest menu entry", () => {
    expect(canOpenPath("/finance/cash", as("finance"))).toBe(true);
    expect(canOpenPath("/finance", as("dispatcher"))).toBe(false);
    expect(canOpenPath("/venues/123", as("dispatcher"))).toBe(false);
    expect(canOpenPath("/marketplace", as("finance"))).toBe(false);
    expect(canOpenPath("/", as("vendor"))).toBe(true);
  });
  it("opens Settings with either permission", () => {
    expect(canOpenPath("/settings", (p) => p === "users:manage")).toBe(true);
    expect(canOpenPath("/settings", (p) => p === "api_keys:manage")).toBe(true);
    expect(canOpenPath("/settings", as("dispatcher"))).toBe(false);
    expect(filterNav([{ requiredPermission: ["a", "b"] }], (p) => p === "b")).toHaveLength(1);
  });
});
