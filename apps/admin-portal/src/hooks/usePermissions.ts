"use client";
import { useState, useEffect, useCallback } from "react";
import { authFetch } from "@/lib/auth/auth-fetch";
import { roleLabel } from "@/lib/team/view";

// Mirror of libs/auth/src/rbac.rs::default_permissions_for_role.
// Used as a fallback when the JWT doesn't include a `permissions` claim.
const TENANT_ADMIN = [
  "shipments:create", "shipments:read", "shipments:update", "shipments:cancel", "shipments:bulk", "shipments:export",
  "dispatch:assign", "dispatch:reroute", "dispatch:view",
  "drivers:create", "drivers:read", "drivers:manage",
  "fleet:read", "fleet:manage",
  "payments:read", "payments:reconcile", "payments:export", "payments:admin",
  "analytics:view", "analytics:export",
  "campaigns:create", "campaigns:send",
  "engagement:read", "engagement:send", "engagement:templates:write",
  "users:invite", "users:manage",
  "tenants:update-self",
  "api_keys:manage",
  "vendors:manage",
  "carriers:manage", "carriers:read",
  "marketplace:book",
  "billing:subscribe",
  "customers:read", "customers:manage",
  "segments:read", "segments:manage",
  "compliance:review", "compliance:admin",
  "webhooks:read", "webhooks:manage",
];

export const ROLE_PERMISSIONS: Record<string, string[]> = {
  admin: TENANT_ADMIN,
  tenant_admin: TENANT_ADMIN,
  dispatcher: [
    "shipments:read", "shipments:update",
    "dispatch:assign", "dispatch:reroute", "dispatch:view",
    "drivers:read", "fleet:read",
  ],
  merchant: [
    "shipments:create", "shipments:read", "shipments:cancel", "shipments:bulk",
    "marketplace:book",
  ],
  merchant_owner: [
    "billing:view_own", "analytics:view", "customers:read", "segments:read", "engagement:read",
  ],
  vendor: ["vendors:operate-own"],
  driver: ["shipments:read", "dispatch:view", "payments:cod-read-own"],
  finance: ["payments:read", "payments:reconcile", "payments:export", "payments:admin", "analytics:view"],
  readonly: ["shipments:read", "dispatch:view", "analytics:view"],
  customer: [
    "shipments:create", "shipments:read", "shipments:cancel",
    "engagement:read-own", "payments:read-own",
  ],
  // Self-scoped: `carriers:manage-own` reaches only the carrier named on the token.
  partner: ["carriers:read", "carriers:manage-own", "shipments:read"],
  hub_scanner: ["shipments:read", "shipments:update"],
  store_manager: ["totes:read", "totes:receive", "store_riders:manage", "store_batches:assign", "store_ledger:read"],
  store_clerk: ["totes:read", "totes:receive", "totes:release"],
};

export interface UserIdentity {
  sub:        string | null;
  email:      string | null;
  first_name: string | null;
  last_name:  string | null;
  name:       string | null;
  roles:       string[];
  permissions: string[];
  tenant_id:  string | null;
  /** The tenant's billing currency, when the token carries one. */
  currency?:  string | null;
  /** A session of CargoMarket's own staff, which has no company. */
  platform?:  boolean;
}

export interface PermissionsHook {
  user:          UserIdentity | null;
  loading:       boolean;
  /** True when we could not find out who is signed in. */
  failed:        boolean;
  hasPermission: (perm: string) => boolean;
  hasRole:       (role: string) => boolean;
  displayName:   string;
  displayRole:   string;
}

const EMPTY_USER: UserIdentity = {
  sub: null, email: null, first_name: null, last_name: null,
  name: null, roles: [], permissions: [], tenant_id: null,
};

function expandPermissions(identity: UserIdentity): UserIdentity {
  if (identity.permissions.length > 0) return identity;
  const expanded = new Set<string>();
  for (const role of identity.roles) {
    for (const perm of (ROLE_PERMISSIONS[role] ?? [])) {
      expanded.add(perm);
    }
  }
  return { ...identity, permissions: Array.from(expanded) };
}

function basePath(): string {
  if (typeof window === "undefined") return "";
  const m = window.location.pathname.match(/^\/(merchant|admin|customer|partner)(?=\/|$)/);
  return m ? m[0] : "";
}

// Module-level cache so all hook instances share one fetch.
let cachedIdentity: UserIdentity | null = null;
let fetchInFlight: Promise<UserIdentity> | null = null;

function fetchIdentity(): Promise<UserIdentity> {
  if (!fetchInFlight) {
    // authFetch renews an expired session and asks again.
    fetchInFlight = authFetch(`${basePath()}/api/auth/me`, { cache: "no-store" })
      .then(async (res) => {
        if (!res.ok) return EMPTY_USER;
        const raw = (await res.json()) as UserIdentity;
        return expandPermissions(raw);
      })
      .catch(() => EMPTY_USER)
      .then((identity) => {
        // A failed answer is not kept, so the next page asks again.
        cachedIdentity = identity === EMPTY_USER ? null : identity;
        fetchInFlight  = null;
        return identity;
      });
  }
  return fetchInFlight;
}

export function usePermissions(): PermissionsHook {
  const [user, setUser]       = useState<UserIdentity | null>(cachedIdentity);
  const [loading, setLoading] = useState(!cachedIdentity);

  useEffect(() => {
    if (cachedIdentity) {
      setUser(cachedIdentity);
      setLoading(false);
      return;
    }
    fetchIdentity().then((identity) => {
      setUser(identity);
      setLoading(false);
    });
  }, []);

  const hasPermission = useCallback(
    (perm: string) => user?.permissions.some((p) => p === perm || p === "*") ?? false,
    [user],
  );

  const hasRole = useCallback(
    (role: string) => user?.roles.includes(role) ?? false,
    [user],
  );

  const displayName = user
    ? (user.first_name && user.last_name
        ? `${user.first_name} ${user.last_name}`
        : user.name ?? user.email ?? "Ops User")
    : "Ops User";

  const displayRole = !user?.roles.length
    ? "—"
    : roleLabel(user.roles.find((r) => r === "admin" || r === "tenant_admin") ?? user.roles[0]);
  const failed = user === EMPTY_USER;

  return { user, loading, failed, hasPermission, hasRole, displayName, displayRole };
}

/** Call after sign-out to force a fresh fetch on next mount. */
export function clearPermissionsCache(): void {
  cachedIdentity = null;
  fetchInFlight  = null;
}
