/** One box order: where it stands, what was bought, and what can be done now. */
import React, { useCallback, useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { cancelBoxOrder, closeBoxOrder, getBoxOrder, type BoxOrder } from '../../services/api/boxOrders';
import { money } from '../../services/api/price';
import { formatDay } from '../../utils/localDate';
import { Button, Card, Failed, Line, Loading, Notice, Rows, Screen, s, stateLabel } from './ui';

const CONFIRM = {
  cancel: { ask: 'Cancel this order?', yes: 'Yes, cancel it', run: cancelBoxOrder },
  close: { ask: 'Close this order? The boxes not sent yet stay with you.', yes: 'Yes, close it', run: closeBoxOrder },
};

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
  return (
    <Screen title={stateLabel(order)} sub={order.carrier_name}>
      {failed && <Failed message="We couldn't refresh this order." onRetry={load} />}
      <Notice text={notice} />
      {order.can_ready && <Button label="My box is ready" onPress={() => navigation.navigate('BoxReady', { id })} />}

      <Card title="Boxes">
        {order.boxes.map((b, i) => (
          <View key={b.id}>
            <Line label={`Box ${i + 1} · ${b.size_name}`} value={b.tracking_number ?? 'Not sent yet'} />
            {refundDue && !b.shipment_id && b.credit_cents > 0 && (
              <Text style={s.muted}>{money(b.credit_cents, order.currency)} back at pickup</Text>
            )}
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
            totalLabel="Cash on delivery" currency={order.currency} />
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
