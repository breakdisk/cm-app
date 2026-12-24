import { describe, expect, it } from "@jest/globals";
import type { TenantUser } from "@/lib/api/identity";
import { linkableUsers } from "../LinkMember";

const user = (id: string, roles: string[], is_active = true) => ({ id, roles, is_active }) as TenantUser;
const users = [
  user("manager", ["store_manager"]),
  user("removed", []),
  user("rider", ["driver"]),
  user("gone", [], false),
  user("admin", ["admin"]),
];
const ids = (role: Parameters<typeof linkableUsers>[1]) => linkableUsers(users, role).map((u) => u.id);

describe("linkableUsers", () => {
  it("offers a removed manager or clerk, who holds no role until linked again", () => {
    expect(ids("store_manager")).toEqual(["manager", "removed"]);
    expect(ids("store_clerk")).toEqual(["removed"]);
  });

  it("offers only drivers as riders", () => {
    expect(ids("store_rider")).toEqual(["rider"]);
  });
});
