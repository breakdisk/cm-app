/** What a store session may do, by the permission each route asks for. */
export function storeCan(permissions: string[]) {
  const has = (p: string) => permissions.includes(p);
  return {
    view: has("totes:read"),
    receive: has("totes:receive"),
    release: has("totes:release"),
    riders: has("store_riders:manage"),
    assign: has("store_batches:assign"),
    money: has("store_ledger:read"),
  };
}

export type TodayTab = "receive" | "handover";

export function todayTabs(permissions: string[]): TodayTab[] {
  return storeCan(permissions).release ? ["receive", "handover"] : ["receive"];
}
