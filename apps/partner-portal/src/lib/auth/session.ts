/**
 * Which screens a session gets, decided by the permissions in its token.
 *
 * The token is only decoded, never verified: this chooses what to show. The
 * services verify it and enforce the same split.
 */

export function permissionsFromToken(token: string | undefined): string[] {
  try {
    const part = token?.split(".")[1] ?? "";
    const b64 = part.replace(/-/g, "+").replace(/_/g, "/");
    const claims = JSON.parse(atob(b64.padEnd(Math.ceil(b64.length / 4) * 4, "="))) as { permissions?: unknown };
    return Array.isArray(claims.permissions) ? claims.permissions.filter((p): p is string => typeof p === "string") : [];
  } catch {
    return [];
  }
}

export function isStoreSession(permissions: string[]): boolean {
  return permissions.includes("totes:read") && !permissions.includes("carriers:read") && !permissions.includes("*");
}

export type StoreSectionKey = "today" | "riders" | "earnings" | "settings";

const STORE_SECTIONS: { key: StoreSectionKey; href: string; needs: string }[] = [
  { key: "today",    href: "/store",          needs: "totes:read" },
  { key: "riders",   href: "/store/riders",   needs: "store_riders:manage" },
  { key: "earnings", href: "/store/earnings", needs: "store_ledger:read" },
  { key: "settings", href: "/store/settings", needs: "totes:read" },
];

export function storeSections(permissions: string[]) {
  return STORE_SECTIONS.filter((s) => permissions.includes(s.needs));
}

const under = (path: string, href: string) => path === href || path.startsWith(`${href}/`);

/** Where a session asking for `path` (without the base path) is sent instead. */
export function redirectFor(permissions: string[], path: string): string | null {
  if (!isStoreSession(permissions)) return under(path, "/store") ? "/" : null;
  if (!under(path, "/store")) return "/store";
  const refused = STORE_SECTIONS.some((s) => s.href !== "/store" && under(path, s.href) && !permissions.includes(s.needs));
  return refused ? "/store" : null;
}
