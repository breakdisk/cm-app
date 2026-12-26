/** The customer's box orders, newest first as the server lists them. */
import React, { useCallback, useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { listBoxOrders, type BoxOrder } from '../../services/api/boxOrders';
import { formatDay } from '../../utils/localDate';
import { isWaiting } from './PayChoice';
import { Button, Failed, Loading, Screen, s, stateLabel } from './ui';

const PAGE = 20;

export function BoxOrdersScreen() {
  const navigation = useNavigation<any>();
  const [orders, setOrders] = useState<BoxOrder[] | null>(null);
  const [total, setTotal] = useState(0);
  const [failed, setFailed] = useState(false);

  const load = useCallback((offset: number) => {
    setFailed(false);
    listBoxOrders({ limit: PAGE, offset })
      .then((list) => {
        setTotal(list?.total ?? 0);
        setOrders((now) => (offset ? [...(now ?? []), ...(list?.data ?? [])] : list?.data ?? []));
      })
      .catch(() => setFailed(true));
  }, []);

  useEffect(() => {
    load(0);
    return navigation.addListener?.('focus', () => load(0));
  }, [load, navigation]);

  return (
    <Screen title="My box orders">
      {failed && <Failed message="We couldn't load your box orders." onRetry={() => load(0)} />}
      {!orders ? (!failed && <Loading />) : orders.length === 0 ? (
        <Text style={s.muted}>No box orders yet.</Text>
      ) : (
        orders.map((order) => {
          const state = stateLabel(order);
          const count = `${order.boxes.length} box${order.boxes.length > 1 ? 'es' : ''}`;
          const payments = [order.packing?.payment, ...order.boxes.map((b) => b.payment)];
          const waiting = payments.some(isWaiting);
          const card = order.packing?.payment;
          // The title already says it where the packing itself waits.
          const paid = waiting ? (isWaiting(card) ? null : 'Waiting for payment')
            : card?.method === 'card' && card.status === 'paid' && order.state !== 'cancelled' ? 'Paid by card' : null;
          return (
            <Pressable key={order.id} onPress={() => navigation.navigate('BoxOrderDetail', { id: order.id })}
              accessibilityRole="button"
              accessibilityLabel={`${state}. ${paid ? `${paid}. ` : ''}${order.carrier_name}, ${count}, ordered ${formatDay(order.created_at)}`}
              style={s.card}>
              <Text style={s.cardTitle}>{state}</Text>
              {!!paid && <Text style={s.text}>{paid}</Text>}
              <View>
                <Text style={s.text}>{order.carrier_name}</Text>
                <Text style={s.muted}>{count} · Ordered {formatDay(order.created_at)}</Text>
              </View>
            </Pressable>
          );
        })
      )}
      {!!orders && orders.length < total && <Button label="Show more" secondary onPress={() => load(orders.length)} />}
      <Button label="Order packing" onPress={() => navigation.navigate('BoxOrder')} />
    </Screen>
  );
}
