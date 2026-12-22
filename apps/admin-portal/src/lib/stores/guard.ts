/** While a call is running, further calls return it instead of sending again. */
export function singleFlight<A extends unknown[], R>(fn: (...args: A) => Promise<R>): (...args: A) => Promise<R> {
  let running: Promise<R> | null = null;
  return (...args: A) => {
    running ??= fn(...args).finally(() => {
      running = null;
    });
    return running;
  };
}
