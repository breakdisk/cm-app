import { beforeEach, describe, expect, it, jest } from "@jest/globals";
import { teamApi, type TeamMember } from "./team";
import { switchOffVendorLogin } from "./vendors";

describe("switching off a rejected vendor's login", () => {
  const setActive = jest.spyOn(teamApi, "setActive");
  const members = jest.spyOn(teamApi, "members");

  beforeEach(() => {
    setActive.mockReset().mockResolvedValue(undefined);
    members.mockReset();
  });

  it("switches a vendor off", async () => {
    members.mockResolvedValue([]);
    expect(await switchOffVendorLogin("v1")).toBe(true);
    expect(setActive).toHaveBeenCalledWith("v1", false);
  });

  it("leaves someone on the team alone", async () => {
    members.mockResolvedValue([{ id: "v1" } as TeamMember]);
    expect(await switchOffVendorLogin("v1")).toBe(false);
    expect(setActive).not.toHaveBeenCalled();
  });

  it("switches nobody off when the team cannot be read", async () => {
    members.mockRejectedValue(new Error("no answer"));
    await expect(switchOffVendorLogin("v1")).rejects.toThrow("no answer");
    expect(setActive).not.toHaveBeenCalled();
  });
});
