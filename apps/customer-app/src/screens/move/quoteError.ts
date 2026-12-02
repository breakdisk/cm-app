/**
 * The quote refusal, in words a customer can act on.
 *
 * order-intake passes the carrier service's refusal through verbatim, so the
 * message can arrive as
 *   Business rule violation: carrier quote returned 422 Unprocessable Entity:
 *   {"error":{"code":"BUSINESS_RULE_VIOLATION","message":"Business rule
 *   violation: No listed vehicle is available right now that can carry 1 kg"}}
 * The innermost message is the one that means something.
 */
export interface QuoteProblem {
  text: string;
  /** No vehicle can take the load right now; a parcel might still go. */
  noVehicle: boolean;
}

function innermost(raw: string): string {
  const messages = [...raw.matchAll(/"message"\s*:\s*"((?:[^"\\]|\\.)*)"/g)].map((m) => m[1]);
  const last = messages.length ? messages[messages.length - 1] : raw;
  return last.replace(/^(?:\s*Business rule violation:\s*)+/i, '').trim();
}

export function quoteProblem(raw: string): QuoteProblem {
  const inner = innermost(raw);
  if (/no listed vehicle|no vehicle/i.test(inner)) {
    return { text: 'No vehicle is free for this load right now.', noVehicle: true };
  }
  const text = inner ? inner.charAt(0).toUpperCase() + inner.slice(1) : 'The price could not be worked out.';
  return { text, noVehicle: false };
}
