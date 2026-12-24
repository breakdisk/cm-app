/** Runs one call per key at a time, so a double tap cannot send twice. */
export function singleFlight() {
  const running = new Set<string>();
  return async function run(key: string, action: () => Promise<unknown>): Promise<void> {
    if (running.has(key)) return;
    running.add(key);
    try {
      await action();
    } finally {
      running.delete(key);
    }
  };
}
