export const PORTALS = ["merchant", "admin", "partner", "customer"] as const;
export type Portal = (typeof PORTALS)[number];

/** A portal name from the address bar or a request, or null if it is not one. */
export function asPortal(value: unknown): Portal | null {
  return PORTALS.find((p) => p === value) ?? null;
}

const under = (path: string, base: string) => path === base || path.startsWith(`${base}/`) || path.startsWith(`${base}?`);

/**
 * Where to go after signing in to a portal. `returnTo` comes from the address
 * bar, so it only ever chooses a page inside that portal: anything else gives
 * the portal's home. Portal middleware leaves out the portal's own prefix.
 */
export function returnPath(portal: Portal, returnTo: string | null): string {
  if (!asPortal(portal)) return "/";
  const home = `/${portal}`;
  if (!returnTo?.startsWith("/")) return home;
  if (under(returnTo, home)) return returnTo;
  if (PORTALS.some((p) => under(returnTo, `/${p}`))) return home;
  return returnTo === "/" ? home : `${home}${returnTo}`;
}
