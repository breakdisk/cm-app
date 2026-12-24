/**
 * What an order was made of.
 *
 * The grand total alone told a customer what they owed and never what for —
 * which reads as a mistake the moment a modifier has folded a large-size delta
 * into a line price and the number no longer matches the menu.
 *
 * The rail is named out loud on the last line. A money panel that does not say
 * how it is paid is what invites the assumption that a balance sits behind it.
 */
import { Text, View } from "react-native";

import type { PaymentStatus } from "@/api/orders";
import { money } from "@/money";
import { theme } from "@/theme";

export interface ReceiptProps {
  goods_total_cents: number;
  delivery_fee_cents: number;
  tip_cents: number;
  grand_total_cents: number;
  /**
   * What the courier still collects at the door — server-computed, and equal to
   * the grand total for a COD order. This, not the grand total, is the number
   * to put in front of someone about to find cash: telling a customer who has
   * already paid by card to have the full amount ready is the one thing this
   * line must never do.
   */
  cod_amount_cents: number;
  prepaid_amount_cents: number;
  payment_status: PaymentStatus;
  /** Cash is only still owed while the order is in flight. */
  settled: boolean;
  /** Every restaurant refused, so nothing is coming to the door. */
  refused?: boolean;
}

/**
 * The one sentence that says who is owed what. Split out so the rule is
 * testable without rendering: getting it wrong sends a customer to the door
 * with cash they do not need, or without cash they do.
 */
export function settlementLine(p: {
  cod_amount_cents: number;
  payment_status: PaymentStatus;
  settled: boolean;
  refused?: boolean;
}): { text: string; owed: boolean } {
  if (p.cod_amount_cents === 0) {
    // Fully prepaid. `captured` is money actually taken; `authorized` is a hold
    // that becomes a charge when a courier accepts. Neither leaves anything to
    // find at the door, and saying so is the point.
    if (p.payment_status === "captured") return { text: "Paid by card", owed: false };
    if (p.payment_status === "voided")
      return { text: "Hold released. You weren't charged.", owed: false };
    if (p.payment_status === "authorized")
      return { text: "Held on your card — charged when a courier accepts", owed: false };
    return { text: "Nothing to pay at the door", owed: false };
  }
  if (p.settled) return { text: "Paid in cash on delivery", owed: false };
  // No food is coming, so no courier is coming to collect cash for it.
  if (p.refused) {
    return { text: "Nothing to pay. The restaurant couldn't take your order.", owed: false };
  }
  return {
    text: `Please have ${money(p.cod_amount_cents)} in cash ready.`,
    owed: true,
  };
}

/** What separates the total from the cash at the door. */
export function receiptAdjustments(p: {
  grand_total_cents: number;
  prepaid_amount_cents: number;
  cod_amount_cents: number;
}): { paidOnline: number; notSupplied: number } {
  return {
    paidOnline: p.prepaid_amount_cents,
    notSupplied: Math.max(0, p.grand_total_cents - p.prepaid_amount_cents - p.cod_amount_cents),
  };
}

export function Receipt(p: ReceiptProps) {
  const line = settlementLine(p);
  const { paidOnline, notSupplied } = receiptAdjustments(p);
  return (
    <View
      style={{
        backgroundColor: theme.surface,
        borderColor: theme.border,
        borderWidth: 1,
        borderRadius: theme.radius.md,
        padding: 14,
        gap: 8,
      }}
    >
      <Line label="Goods" value={money(p.goods_total_cents)} />
      <Line label="Delivery fee" value={money(p.delivery_fee_cents)} />
      {/* Zero tip is shown rather than hidden: a missing line reads as a
          number that was rolled into something else. */}
      <Line label="Tip" value={money(p.tip_cents)} />

      <View style={{ height: 1, backgroundColor: theme.border, marginVertical: 2 }} />

      <View style={{ flexDirection: "row", justifyContent: "space-between" }}>
        <Text style={{ color: theme.text, fontSize: 14, fontWeight: "800" }}>Total</Text>
        <Text style={{ color: theme.text, fontSize: 14, fontWeight: "800" }}>
          {money(p.grand_total_cents)}
        </Text>
      </View>

      {notSupplied > 0 && <Line label="Not supplied by the store" value={`-${money(notSupplied)}`} />}
      {paidOnline > 0 && <Line label="Paid online" value={money(paidOnline)} />}

      <Text style={{ color: line.owed ? theme.amber : theme.faint, fontSize: 12 }}>
        {line.text}
      </Text>
    </View>
  );
}

function Line({ label, value }: { label: string; value: string }) {
  return (
    <View style={{ flexDirection: "row", justifyContent: "space-between" }}>
      <Text style={{ color: theme.muted, fontSize: 13 }}>{label}</Text>
      <Text style={{ color: theme.text, fontSize: 13, fontWeight: "700" }}>{value}</Text>
    </View>
  );
}
