/**
 * A camera reads the same barcode many times a second. A code counts once, and
 * again only after it has been out of view for `gapMs`.
 */
export function createHoldFilter(gapMs = 2000) {
  const lastSeen = new Map<string, number>();
  return (code: string, now: number): boolean => {
    const last = lastSeen.get(code);
    lastSeen.set(code, now);
    return last === undefined || now - last > gapMs;
  };
}
