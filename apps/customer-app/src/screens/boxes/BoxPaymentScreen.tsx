/**
 * After the bank page. The return to the app says nothing about the money, so
 * the order is read until the server has the bank's answer.
 */
import React, { useEffect, useState } from 'react';
import { Text } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { getBoxOrder, type BoxOrder } from '../../services/api/boxOrders';
import { money } from '../../services/api/price';
import { isWaiting } from './PayChoice';
import { Button, Card, Line, Loading, Screen, s } from './ui';

const EVERY_MS = 2_000;
const FOR_MS = 60_000;

const NOT_CHARGED = 'This was not paid in time. You were not charged.';

/** What to say once there is an answer, else null. */
function answer(order: BoxOrder, shipmentId: string): { title: string; text: string; tracking?: string | null } | null {
  const part = order.packing?.shipment_id === shipmentId
    ? order.packing : order.boxes.find((b) => b.shipment_id === shipmentId);
  // A box not paid in time is free again, and no longer has the shipment.
  if (!part) return { title: 'Not paid', text: NOT_CHARGED };
  const payment = part.payment;
  if (!payment || isWaiting(payment)) return null;
  if (payment.status === 'refunded' || (order.state === 'cancelled' && payment.status === 'paid')) {
    return { title: 'Cancelled', text: 'Your money is on its way back to your card.' };
  }
  if (payment.method === 'cash') {
    return { title: 'Cash', text: `Pay ${money(payment.amount_cents, order.currency)} in cash` };
  }
  if (payment.status === 'paid') {
    return { title: 'Paid by card', text: `${money(payment.amount_cents, order.currency)} paid.`, tracking: part.tracking_number };
  }
  return payment.status === 'not_paid' ? { title: 'Not paid', text: NOT_CHARGED } : null;
}

export function BoxPaymentScreen({ route }: { route?: any }) {
  const navigation = useNavigation<any>();
  const { orderId, shipmentId } = route.params;
  const [result, setResult] = useState<ReturnType<typeof answer>>(null);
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

  return (
    <Screen title={result?.title ?? 'Your payment'}>
      <Card>
        {result ? (
          <>
            <Text style={s.text} accessibilityLiveRegion="polite">{result.text}</Text>
            {!!result.tracking && <Line label="Tracking number" value={result.tracking} />}
          </>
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
