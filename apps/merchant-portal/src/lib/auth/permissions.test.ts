import { describe, expect, it } from "@jest/globals";
import { isVendorOnly, mayConnectShop, pageAccess, visibleMenu, type Access, type Storefront } from "./permissions";

const MERCHANT = ["shipments:create", "shipments:read", "shipments:cancel", "shipments:bulk", "marketplace:book"];
const OWNER = [...MERCHANT, "billing:view_own", "analytics:view", "customers:read", "segments:read", "engagement:read"];
const VENDOR = ["vendors:operate-own"];
const ADMIN = [...OWNER, "campaigns:create", "tenants:update-self"];

const access = (permissions: string[] | null, storefront: Storefront = false): Access => ({ permissions, storefront });
const labels = (a: Access) => visibleMenu(a).map((e) => e.label);

describe("menu", () => {
  it("gives a merchant no company-wide pages", () => {
    expect(labels(access(MERCHANT))).toEqual(["Overview", "Shipments", "Marketplace", "Billing", "Settings"]);
  });
  it("keeps the reads of a company of one", () => {
    expect(labels(access(OWNER))).toEqual([
      "Overview", "Shipments", "Marketplace", "Customers", "Segments", "Analytics", "Billing", "Settings",
    ]);
  });
  it("shows a vendor only its store", () => {
    expect(labels(access(VENDOR, false))).toEqual(["Open your store"]);
    expect(labels(access(VENDOR, true))).toEqual(["Storefront", "Orders"]);
    expect(labels(access(VENDOR, "unknown"))).toEqual(["Storefront", "Orders"]);
    expect(labels(access(VENDOR, null))).toEqual([]);
  });
  it("keeps everything a merchant who is also an admin may open", () => {
    expect(labels(access([...ADMIN], true))).toEqual([
      "Overview", "Shipments", "Marketplace", "Storefront", "Orders", "Customers", "Campaigns", "Segments",
      "Automations", "Journeys", "Analytics", "Billing", "Settings",
    ]);
  });
  it("shows nothing while permissions load", () => {
    expect(labels(access(null))).toEqual([]);
  });
});

describe("pageAccess", () => {
  it("refuses hidden pages by address", () => {
    expect(pageAccess("/customers/1", access(MERCHANT))).toBe("denied");
    expect(pageAccess("/settings", access(VENDOR, true))).toBe("denied");
    expect(pageAccess("/", access(VENDOR, true))).toBe("denied");
    expect(pageAccess("/fleet", access(VENDOR, true))).toBe("denied");
    expect(pageAccess("/storefront", access(MERCHANT, false))).toBe("denied");
    expect(pageAccess("/storefront/orders", access(VENDOR, false))).toBe("denied");
  });
  it("opens the store pages to those who run or may open one", () => {
    expect(pageAccess("/storefront", access(VENDOR, false))).toBe("allowed");
    expect(pageAccess("/storefront", access(MERCHANT, true))).toBe("allowed");
    expect(pageAccess("/storefront/orders", access(MERCHANT, null))).toBe("loading");
    expect(pageAccess("/shipments", access(null))).toBe("loading");
    expect(pageAccess("/crm", access(MERCHANT))).toBe("allowed");
  });
  it("tells a vendor from a merchant who also sells", () => {
    expect(isVendorOnly(access(VENDOR))).toBe(true);
    expect(isVendorOnly(access([...MERCHANT, ...VENDOR]))).toBe(false);
  });
});

describe("shop connection", () => {
  it("is for people who ship for the company, not for a vendor", () => {
    expect(mayConnectShop(MERCHANT)).toBe(true);
    expect(mayConnectShop(VENDOR)).toBe(false);
    expect(mayConnectShop(null)).toBe(false);
  });
});
