/** One box order: where it stands, what was bought, and what can be done now. */
import React, { useCallback, useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import {
  cancelBoxOrder, closeBoxOrder, getBoxOrder, payWithCash, refusalCode, type BoxOrder, type BoxPayment,
} from '../../services/api/boxOrders';
import { money } from '../../services/api/price';
import { formatDay } from '../../utils/localDate';
import { Waiting, isWaiting } from './PayChoice';
import { Button, Card, Failed, Line, Loading, Notice, Rows, Screen, s, stateLabel } from './ui';

const CONFIRM = {
  cancel: { ask: 'Cancel this order?', yes: 'Yes, cancel it', run: cancelBoxOrder },
  close: { ask: 'Close this order? The boxes not sent yet stay with you.', yes: 'Yes, close it', run: closeBoxOrder },
};

/** The total of the packing, by how it is paid. */
function packingLabel(payment?: BoxPayment | null) {
  if (payment?.method !== 'card') return 'Cash on delivery';
  return { due: 'To pay by card', waiting: 'To pay by card', paid: 'Paid by card', not_paid: 'Not paid', refunded: 'Refunded' }[payment.status];
}

/** What a payment that is not waiting still has to say. */
function paymentNote(payment: BoxPayment | null | undefined, currency: string, cancelled: boolean) {
  if (!payment) return null;
  if (payment.method === 'cash') {
    return payment.status === 'due' && !cancelled ? `Pay ${money(payment.amount_cents, currency)} in cash` : null;
  }
  if (payment.status === 'refunded' || (cancelled && payment.status === 'paid')) {
    return 'Your money is on its way back to your card.';
  }
  return payment.status === 'not_paid' ? 'You were not charged.' : null;
}

/** The order screen filled with what this one held. */
function orderAgain(order: BoxOrder) {
  const { address } = order;
  const sizes: Record<string, number> = {};
  order.boxes.forEach((b) => { sizes[b.size_id] = (sizes[b.size_id] ?? 0) + 1; });
  // An extra's row carries its name, and "x 3" for how many.
  const extras: Record<string, number> = {};
  order.packing?.rows.forEach((r) => {
    const qty = Number(/^x (\d+)$/.exec(r.note)?.[1]);
    if (qty) extras[r.label] = qty;
  });
  return {
    prefill: {
      from_name: order.customer_name, from_phone: order.customer_phone, from_line: address.line1,
      from_city: address.city, from_zip: address.postal_code === '0000' ? '' : address.postal_code,
      from_country: address.country_code, pin_lat: address.pin_lat, pin_lng: address.pin_lng,
    },
    again: { carrier_id: order.carrier_id, origin_name: order.origin_name, sizes, extras },
  };
}

export function BoxOrderDetailScreen({ route }: { route?: any }) {
  const navigation = useNavigation<any>();
  const id: string = route?.params?.id;
  const [order, setOrder] = useState<BoxOrder | null>(null);
  const [failed, setFailed] = useState(false);
  const [confirm, setConfirm] = useState<keyof typeof CONFIRM | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  const load = useCallback(() => {
    setFailed(false);
    getBoxOrder(id).then(setOrder).catch(() => setFailed(true));
  }, [id]);

  useEffect(() => {
    load();
    return navigation.addListener?.('focus', load);
  }, [load, navigation]);

  async function run(action: keyof typeof CONFIRM) {
    setBusy(true);
    setNotice(null);
    try {
      await CONFIRM[action].run(id);
    } catch (error: any) {
      setNotice(error?.message ?? "That didn't work. Please try again.");
    } finally {
      setConfirm(null);
      setBusy(false);
      load();
    }
  }

  async function changeToCash(shipmentId: string) {
    setBusy(true);
    setNotice(null);
    try {
      setOrder(await payWithCash(id, shipmentId));
    } catch (error: any) {
      setNotice(refusalCode(error) === 'ALREADY_PAID' ? 'This is already paid. There is nothing more to pay.'
        : error?.message ?? "That didn't work. Please try again.");
    } finally {
      setBusy(false);
      load();
    }
  }

  if (!order) {
    return (
      <Screen title="Box order">
        {failed ? <Failed message="We couldn't load this order." onRetry={load} /> : <Loading />}
      </Screen>
    );
  }
  const open = order.boxes.some((b) => !b.shipment_id);
  const { address } = order;
  // Where the packing is taken off the shipping price, that line says it instead.
  const refundDue = !order.taken_off_shipping && !['cancelled', 'closed', 'packing_failed'].includes(order.state);
  const cancelled = order.state === 'cancelled';
  const payNotes = (payment: BoxPayment | null | undefined, shipmentId: string | null, ends: string) => {
    if (payment && isWaiting(payment) && shipmentId) {
      return (
        <Waiting payment={payment} currency={order.currency} ends={ends} busy={busy}
          onPay={(checkoutUrl) => navigation.navigate('PaymentWebView', { checkoutUrl, shipmentId, orderId: id })}
          onCash={() => changeToCash(shipmentId)} />
      );
    }
    const note = paymentNote(payment, order.currency, cancelled);
    return note ? <Text style={s.text}>{note}</Text> : null;
  };
  const unpaid = cancelled && order.packing?.payment?.method === 'card' && order.packing.payment.status === 'not_paid';

  return (
    <Screen title={stateLabel(order)} sub={order.carrier_name}>
      {failed && <Failed message="We couldn't refresh this order." onRetry={load} />}
      <Notice text={notice} />
      {unpaid && <Button label="Order again" onPress={() => navigation.replace('BoxOrder', orderAgain(order))} />}
      {order.can_ready && <Button label="My box is ready" onPress={() => navigation.navigate('BoxReady', { id })} />}

      <Card title="Boxes">
        {order.boxes.map((b, i) => (
          <View key={b.id}>
            <Line label={`Box ${i + 1} · ${b.size_name}`} value={b.tracking_number ?? 'Not sent yet'} />
            {refundDue && !b.shipment_id && b.credit_cents > 0 && (
              <Text style={s.muted}>{money(b.credit_cents, order.currency)} back at pickup</Text>
            )}
            {b.payment?.method === 'card' && b.payment.status === 'paid' && !cancelled && (
              <Text style={s.text}>Paid by card</Text>
            )}
            {payNotes(b.payment, b.shipment_id, 'After that the box is free to send again.')}
          </View>
        ))}
        {open && !!order.price_holds_until && (
          <Text style={s.muted}>Shipping price held until {formatDay(order.price_holds_until)}</Text>
        )}
        {order.taken_off_shipping && <Text style={s.muted}>Packing is taken off the shipping price.</Text>}
      </Card>

      {order.packing && (
        <Card title="Packing">
          <Rows rows={order.packing.rows} totalCents={order.packing.total_cents}
            totalLabel={packingLabel(order.packing.payment)} currency={order.currency} />
          {payNotes(order.packing.payment, order.packing.shipment_id, 'After that this order ends.')}
          {!!order.packing.tracking_number && <Line label="Tracking number" value={order.packing.tracking_number} />}
          {!!order.visit_on && <Line label="Delivery day" value={formatDay(order.visit_on)} />}
        </Card>
      )}

      <Card title="Your address">
        <Text style={s.text}>{order.customer_name} · {order.customer_phone}</Text>
        <Text style={s.muted}>{[address.line1, address.city, address.postal_code].filter(Boolean).join(', ')}</Text>
      </Card>

      {confirm ? (
        <View style={s.card}>
          <Text style={s.text}>{CONFIRM[confirm].ask}</Text>
          <Button label={CONFIRM[confirm].yes} onPress={() => run(confirm)} busy={busy} />
          <Button label="Keep it" secondary onPress={() => setConfirm(null)} />
        </View>
      ) : (
        <>
          {order.can_cancel && <Button label="Cancel order" secondary onPress={() => setConfirm('cancel')} />}
          {order.can_close && <Button label="Close order" secondary onPress={() => setConfirm('close')} />}
        </>
      )}
    </Screen>
  );
}
