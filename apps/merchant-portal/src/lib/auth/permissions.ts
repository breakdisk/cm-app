/** What the signed-in person may open: the menu, its rules, and where they come from. */
import { useEffect, useState } from "react";
import { authFetch, basePathPrefix } from "@/lib/auth/auth-fetch";

/** Whether the login runs a store. `null` while asking, "unknown" when the question failed. */
export type Storefront = boolean | "unknown" | null;

export interface Access {
  /** `null` while loading. */
  permissions: string[] | null;
  storefront: Storefront;
}

type Rule = (access: Access) => boolean;

const has = (a: Access, permission: string) =>
  !!a.permissions && (a.permissions.includes(permission) || a.permissions.includes("*"));

const needs = (permission: string): Rule => (a) => has(a, permission);

/** Runs a store and ships nothing. */
export function isVendorOnly(a: Access): boolean {
  return has(a, "vendors:operate-own") && !has(a, "shipments:read");
}

/** A shop connection belongs to the whole company, not to one store. */
export function mayConnectShop(permissions: string[] | null): boolean {
  return has({ permissions, storefront: null }, "shipments:bulk");
}

/** Pages for shipping merchants; everyone but a plain vendor. */
const parcel: Rule = (a) => !!a.permissions && !isVendorOnly(a);

const runsStore: Rule = (a) =>
  a.storefront === true || (a.storefront === "unknown" && has(a, "vendors:operate-own"));

export interface MenuEntry {
  label: string;
  href: string;
  shows: Rule;
}

export const MENU: MenuEntry[] = [
  { label: "Overview", href: "/", shows: parcel },
  { label: "Shipments", href: "/shipments", shows: needs("shipments:read") },
  { label: "Marketplace", href: "/marketplace", shows: needs("marketplace:book") },
  // Only a login that runs a store has a catalog and an order queue.
  { label: "Storefront", href: "/storefront", shows: runsStore },
  // Its own entry: a kitchen leaves this open all service.
  { label: "Orders", href: "/storefront/orders", shows: runsStore },
  // The same page before there is a store. Venues live in the admin portal.
  { label: "Open your store", href: "/storefront", shows: (a) => a.storefront === false && has(a, "vendors:operate-own") },
  { label: "Customers", href: "/customers", shows: needs("customers:read") },
  { label: "Campaigns", href: "/campaigns", shows: needs("campaigns:create") },
  { label: "Segments", href: "/crm/segments", shows: needs("segments:read") },
  { label: "Automations", href: "/crm/automations", shows: needs("tenants:update-self") },
  { label: "Journeys", href: "/crm/journeys", shows: needs("campaigns:create") },
  { label: "Analytics", href: "/analytics", shows: needs("analytics:view") },
  { label: "Billing", href: "/billing", shows: parcel },
  { label: "Settings", href: "/settings", shows: parcel },
];

export function visibleMenu(access: Access): MenuEntry[] {
  return MENU.filter((entry) => entry.shows(access));
}

export type PageAccess = "allowed" | "denied" | "loading";

const under = (pathname: string, href: string) => pathname === href || pathname.startsWith(`${href}/`);

/** Whether the page at this address may be shown. */
export function pageAccess(pathname: string, access: Access): PageAccess {
  // No longer in the menu, but still reachable by address.
  const pages = [...MENU.filter((e) => e.label !== "Open your store"), { href: "/fleet", shows: parcel }];
  const page = pages
    .filter((e) => (e.href === "/" ? pathname === "/" : under(pathname, e.href)))
    .sort((a, b) => b.href.length - a.href.length)[0];
  if (!page) return "allowed";
  if (!access.permissions) return "loading";
  if (page.href === "/storefront" || page.href === "/storefront/orders") {
    // A vendor opens its store page before it has one.
    if (page.href === "/storefront" && has(access, "vendors:operate-own")) return "allowed";
    if (access.storefront === null) return "loading";
    return access.storefront === false ? "denied" : "allowed";
  }
  return page.shows(access) ? "allowed" : "denied";
}

/** The signed-in person's permissions. */
export function usePermissions(): { permissions: string[] | null; failed: boolean } {
  const [state, setState] = useState<{ permissions: string[] | null; failed: boolean }>({
    permissions: null,
    failed: false,
  });

  useEffect(() => {
    let live = true;
    // authFetch renews an expired session and asks again.
    authFetch(`${basePathPrefix()}/api/auth/me`, { cache: "no-store" })
      .then(async (res) => {
        if (!res.ok) throw new Error(String(res.status));
        const me = (await res.json()) as { permissions?: string[] };
        if (live) setState({ permissions: me.permissions ?? [], failed: false });
      })
      .catch(() => {
        if (live) setState({ permissions: [], failed: true });
      });
    return () => {
      live = false;
    };
  }, []);

  return state;
}
