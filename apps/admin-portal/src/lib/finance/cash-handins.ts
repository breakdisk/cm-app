/** Pure rules for the cash hand-in forms on the Finance page. */

export type ParsedAmount = { cents: number } | { error: string };

export function parseReceived(input: string, heldCents: number): ParsedAmount {
  const text = input.trim().replace(/,/g, "");
  const match = /^(\d+)(?:\.(\d{1,2}))?$/.exec(text);
  // Built from the digits: multiplying a float by 100 loses cents.
  const cents = match ? Number(match[1]) * 100 + Number((match[2] ?? "").padEnd(2, "0")) : 0;
  if (cents <= 0) return { error: "Enter an amount above zero." };
  if (cents > heldCents) return { error: `They hold only ₱${(heldCents / 100).toFixed(2)}.` };
  return { cents };
}

export function handinErrorMessage(status: number): string {
  if (status === 403) return "You need the payments:reconcile permission.";
  if (status === 409) return "This was already decided, or a hand-in is waiting. Refresh and check.";
  if (status === 422) return "That is more than the courier holds. Refresh and check.";
  return `HTTP ${status}`;
}
