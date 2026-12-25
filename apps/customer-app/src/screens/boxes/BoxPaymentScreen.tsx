/**
 * After the bank page. The return to the app says nothing about the money, so
 * the order is read until the server has the bank's answer.
 */
import React, { useEffect, useState } from 'react';
import { Text } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { getBoxOrder, type BoxOrder, type BoxOrderBox } from '../../services/api/boxOrders';
import { money } from '../../services/api/price';
import { BoxConfirmed } from './BoxConfirmed';
import { isWaiting } from './PayChoice';
import { Button, Card, Loading, Screen, s } from './ui';

const EVERY_MS = 2_000;
const FOR_MS = 60_000;

// The bank page may have stayed open past the limit, so a charge cannot be ruled out.
const NOT_PAID = 'This was not paid in time. If your bank took the money, it goes back to your card by itself.';

type Answer =
  | { paid: true; packing: boolean; boxes: BoxOrderBox[]; total: string }
  | { paid?: false; title: string; text: string };

/** What the order says once there is an answer, else null. */
function answer(order: BoxOrder, shipmentId: string): Answer | null {
  const part = order.packing?.shipment_id === shipmentId
    ? order.packing : order.boxes.find((b) => b.shipment_id === shipmentId);
  // A box not paid in time is free again, and no longer has the shipment.
  if (!part) return { title: 'Not paid', text: NOT_PAID };
  const payment = part.payment;
  if (!payment || isWaiting(payment)) return null;
  if (payment.status === 'refunded' || (order.state === 'cancelled' && payment.status === 'paid')) {
    return { title: 'Cancelled', text: 'Your money is on its way back to your card.' };
  }
  if (payment.method === 'cash') {
    const amount = money(payment.amount_cents, order.currency);
    return {
      title: 'Cash',
      text: payment.status === 'paid' ? 'Paid in cash'
        : part === order.packing ? `Pay ${amount} in cash` : `Cash at pickup: ${amount}`,
    };
  }
  if (payment.status === 'paid') {
    return {
      paid: true, packing: part === order.packing, total: money(payment.amount_cents, order.currency),
      boxes: order.boxes.filter((b) => b.shipment_id === shipmentId),
    };
  }
  return payment.status === 'not_paid' ? { title: 'Not paid', text: NOT_PAID } : null;
}

export function BoxPaymentScreen({ route }: { route?: any }) {
  const navigation = useNavigation<any>();
  const { orderId, shipmentId, confirm } = route.params;
  const [result, setResult] = useState<Answer | null>(null);
  const [late, setLate] = useState(false);

  useEffect(() => {
    let over = false;
    const stop = () => { over = true; clearInterval(timer); clearTimeout(limit); };
    const check = () => getBoxOrder(orderId)
      .then((order) => {
        const found = over ? null : answer(order, shipmentId);
        if (found) { stop(); setResult(found); }
      })
      .catch(() => {}); // the next read tries again
    const timer = setInterval(check, EVERY_MS);
    const limit = setTimeout(() => { stop(); setLate(true); }, FOR_MS);
    void check();
    return stop;
  }, [orderId, shipmentId]);

  // A box just booked ends on its confirmation. Packing, or a box paid later
  // from the order (the receiver's phone is not at hand), ends on the order.
  const confirmed = !!result?.paid && !result.packing && !!confirm;
  useEffect(() => {
    if (result?.paid && !confirmed) navigation.goBack();
  }, [result, confirmed, navigation]);

  if (result?.paid && confirmed) {
    return <BoxConfirmed boxes={result.boxes} total={result.total} byCard day={confirm.day} phone={confirm.phone} />;
  }
  const said = result && 'title' in result ? result : null;

  return (
    <Screen title={said?.title ?? 'Your payment'}>
      <Card>
        {said ? (
          <Text style={s.text} accessibilityLiveRegion="polite">{said.text}</Text>
        ) : late ? (
          <Text style={s.text} accessibilityLiveRegion="polite">
            We're still waiting for your bank. We'll update this order when it answers.
          </Text>
        ) : (
          <>
            <Loading />
            <Text style={s.muted}>Confirming your payment…</Text>
          </>
        )}
      </Card>
      <Button label="Back to my order" secondary={!result && !late} onPress={() => navigation.goBack()} />
    </Screen>
  );
}
