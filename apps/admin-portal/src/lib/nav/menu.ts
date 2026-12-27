/** The admin menu and what each page needs, kept apart from the layout so it can be tested. */
import { STORES_PERMISSION, filterNav } from "@/lib/stores/access";

export const CASH_PATH = "/finance/cash";

export interface MenuEntry {
  label: string;
  href: string;
  /** Any one of these opens the page. None means everyone signed in. */
  requiredPermission?: string | string[];
}

export const ADMIN_MENU: MenuEntry[] = [
  { label: "Dispatch Console", href: "/dispatch", requiredPermission: "dispatch:view" },
  { label: "Shipments", href: "/shipments", requiredPermission: "shipments:read" },
  { label: "Box Orders", href: "/box-orders", requiredPermission: "shipments:update" },
  { label: "Drivers", href: "/drivers", requiredPermission: "drivers:read" },
  // Separate from Drivers: those are employees on routes, these are gig couriers (ADR-0015).
  { label: "OmniDeliv Couriers", href: "/couriers", requiredPermission: "drivers:read" },
  { label: "Compliance", href: "/compliance", requiredPermission: "compliance:review" },
  { label: "Fleet", href: "/fleet", requiredPermission: "fleet:read" },
  { label: "Hubs", href: "/hubs", requiredPermission: "dispatch:view" },
  { label: "Hub Transfer", href: "/hub-transfer", requiredPermission: "dispatch:view" },
  { label: "Carriers", href: "/carriers", requiredPermission: "carriers:read" },
  { label: "Marketplace", href: "/marketplace", requiredPermission: "carriers:manage" },
  // Neighborhood MicroHubs; the label is translated in the layout.
  { label: "MicroHubs", href: "/stores", requiredPermission: STORES_PERMISSION },
  { label: "OmniDeliv Vendors", href: "/vendors", requiredPermission: "vendors:manage" },
  { label: "Delivery orders", href: "/omnideliv-orders", requiredPermission: "vendors:manage" },
  // Operator-owned: a foodcourt venue spans many vendors.
  { label: "Venues & Tables", href: "/venues", requiredPermission: "vendors:manage" },
  // Move app promotions: codes, the loyalty ladder, company rates, credit.
  { label: "Promotions", href: "/promotions", requiredPermission: "campaigns:create" },
  { label: "Finance", href: "/finance", requiredPermission: "payments:read" },
  { label: "Driver cash", href: CASH_PATH, requiredPermission: "payments:reconcile" },
  { label: "Analytics", href: "/analytics", requiredPermission: "analytics:view" },
  { label: "AI Agents", href: "/ai-agents", requiredPermission: "users:manage" },
  { label: "Automation", href: "/automation", requiredPermission: "users:manage" },
  { label: "Alerts", href: "/alerts", requiredPermission: "shipments:read" },
  { label: "Map View", href: "/map", requiredPermission: "dispatch:view" },
  { label: "Settings", href: "/settings", requiredPermission: ["users:manage", "api_keys:manage"] },
];

type Has = (permission: string) => boolean;

/** The first menu page this person may open, or null when there is none. */
export function firstPage(has: Has): string | null {
  return filterNav(ADMIN_MENU, has)[0]?.href ?? null;
}

/** Whether this address may be opened. An address under no menu entry is left to the page. */
export function canOpenPath(pathname: string, has: Has): boolean {
  const entry = ADMIN_MENU
    .filter((e) => pathname === e.href || pathname.startsWith(`${e.href}/`))
    .sort((a, b) => b.href.length - a.href.length)[0];
  return !entry || filterNav([entry], has).length > 0;
}
