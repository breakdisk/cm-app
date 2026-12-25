/** Card or cash for a box order, and what a payment says afterwards. */
import React from 'react';
import { Text, View } from 'react-native';
import type { BoxPayment, PaymentMethod } from '../../services/api/boxOrders';
import { money } from '../../services/api/price';
import { Button, Choice, Line, s } from './ui';

/** The bank page is only ever opened over https. */
export const bankPage = (payment?: BoxPayment | null) =>
  payment?.checkout_url?.startsWith('https://') ? payment.checkout_url : null;

export const isWaiting = (payment?: BoxPayment | null) =>
  payment?.method === 'card' && payment.status === 'waiting';

/** Nothing where card is not offered: the screen then reads as cash only. */
export function PayChoice({ cashLabel, available, value, onChange, total }: {
  cashLabel: string; available?: boolean; value: PaymentMethod; onChange: (value: PaymentMethod) => void;
  total?: string;
}) {
  if (!available) return null;
  const option = (method: PaymentMethod, label: string) => (
    <Choice selected={value === method} label={label} onPress={() => onChange(method)}>
      <Text style={s.text}>{label}</Text>
    </Choice>
  );
  return (
    <View style={s.card} accessibilityRole="radiogroup" accessibilityLabel="How do you want to pay?">
      <Text style={s.cardTitle}>How do you want to pay?</Text>
      {option('cash', cashLabel)}
      {option('card', 'Card now')}
      {!!total && <Line total label="Total" value={total} />}
    </View>
  );
}

/** A card payment still waiting: the bank page again, or cash. */
export function Waiting({ payment, currency, ends, busy, onPay, onCash }: {
  payment: BoxPayment; currency: string; ends: string; busy: boolean; onPay: (url: string) => void; onCash: () => void;
}) {
  const url = bankPage(payment);
  const until = payment.pay_until
    ? new Date(payment.pay_until).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : null;
  return (
    <View style={{ gap: 8 }}>
      <Text style={s.warning}>
        Card payment of {money(payment.amount_cents, currency)} is waiting.
        {until ? ` Pay before ${until}. ${ends}` : ''}
      </Text>
      {!!url && <Button label="Pay again" onPress={() => onPay(url)} disabled={busy} />}
      <Button label="Change to cash" secondary onPress={onCash} busy={busy} />
    </View>
  );
}
