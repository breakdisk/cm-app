/**
 * Offline bookings that can no longer be sent: saved by an older app version,
 * which kept only a summary, or missing the passport photo deleted at sign-out.
 * Also those waiting because the price went up: sent only if confirmed.
 */
import React, { useEffect, useState } from 'react';
import { Pressable, StyleSheet, Text, View } from 'react-native';
import {
  getShipmentsToRebook, removeShipmentToRebook,
  getShipmentsAwaitingPrice, confirmQueuedPrice, removeQueuedPrice, onQueueChanged,
} from '../db/sync';
import { money } from '../services/api/price';
import { getStoredCustomerId } from '../services/api/auth';

interface Row { id: string; recipientName: string; destination: string }
interface Priced extends Row { fee: number; currency: string; requestJson: string }

export function RebookNotice() {
  const [customerId, setCustomerId] = useState<string | null>(null);
  const [rows, setRows] = useState<Row[]>([]);
  const [priced, setPriced] = useState<Priced[]>([]);
  const [version, setVersion] = useState(0);

  useEffect(() => onQueueChanged(() => setVersion(v => v + 1)), []);

  useEffect(() => {
    let live = true;
    (async () => {
      const id = await getStoredCustomerId();
      if (!id) return;
      const found = await getShipmentsToRebook(id);
      const waiting = await getShipmentsAwaitingPrice(id);
      if (live) { setCustomerId(id); setRows(found); setPriced(waiting); }
    })().catch(() => {}); // No local store (web): nothing to show.
    return () => { live = false; };
  }, [version]);

  async function answer(rowId: string, act: typeof confirmQueuedPrice) {
    if (!customerId) return;
    setPriced(current => current.filter(r => r.id !== rowId));
    // Not sent (no connection): it is in the queue and goes with the next sync.
    await act(rowId, customerId).catch(() => {});
  }

  async function remove(rowId: string) {
    if (!customerId) return;
    await removeShipmentToRebook(rowId, customerId);
    setRows(current => current.filter(r => r.id !== rowId));
  }

  return (
    <>
      {priced.map(r => {
        const now = money(Math.round(r.fee * 100), r.currency);
        // 0: the price could not be shown when it was saved.
        const saw = JSON.parse(r.requestJson).expected_fee_cents;
        return (
          <View key={r.id} style={s.card}>
            <Text style={s.title}>Check the price. Not booked yet.</Text>
            <Text style={s.body}>
              Your offline booking for {r.recipientName} ({r.destination}) is waiting.
              It is now {now}{saw ? ` (you saw ${money(saw, r.currency)})` : ''}.
            </Text>
            <Pressable onPress={() => answer(r.id, confirmQueuedPrice)} accessibilityRole="button" hitSlop={8}>
              <Text style={s.remove}>Book for {now}</Text>
            </Pressable>
            <Pressable onPress={() => answer(r.id, removeQueuedPrice)} accessibilityRole="button" hitSlop={8}>
              <Text style={s.body}>Don't book</Text>
            </Pressable>
          </View>
        );
      })}
      {rows.map(r => (
        <View key={r.id} style={s.card}>
          <Text style={s.title}>Not sent. Please book again.</Text>
          <Text style={s.body}>
            Your offline booking for {r.recipientName} ({r.destination}) was not kept completely and
            cannot be sent.
          </Text>
          <Pressable onPress={() => remove(r.id)} accessibilityRole="button" hitSlop={8}>
            <Text style={s.remove}>Remove</Text>
          </Pressable>
        </View>
      ))}
    </>
  );
}

const s = StyleSheet.create({
  card:   { marginHorizontal: 16, marginBottom: 12, padding: 14, gap: 6, borderRadius: 14, borderWidth: 1, borderColor: '#FFAB0066', backgroundColor: '#FFAB0014' },
  title:  { color: '#FFAB00', fontSize: 13, fontWeight: '700' },
  body:   { color: '#9CA3AF', fontSize: 12, lineHeight: 17 },
  remove: { color: '#FFAB00', fontSize: 12, fontWeight: '600', paddingVertical: 4 },
});
