/**
 * Offline bookings saved by an older app version. Only a summary was kept, so
 * they cannot be sent; the customer is told to book them again.
 */
import React, { useEffect, useState } from 'react';
import { Pressable, StyleSheet, Text, View } from 'react-native';
import { getShipmentsToRebook, removeShipmentToRebook } from '../db/sync';
import { getStoredCustomerId } from '../services/api/auth';

interface Row { id: string; recipientName: string; destination: string }

export function RebookNotice() {
  const [customerId, setCustomerId] = useState<string | null>(null);
  const [rows, setRows] = useState<Row[]>([]);

  useEffect(() => {
    let live = true;
    (async () => {
      const id = await getStoredCustomerId();
      if (!id) return;
      const found = await getShipmentsToRebook(id);
      if (live) { setCustomerId(id); setRows(found); }
    })().catch(() => {}); // No local store (web): nothing to show.
    return () => { live = false; };
  }, []);

  async function remove(rowId: string) {
    if (!customerId) return;
    await removeShipmentToRebook(rowId, customerId);
    setRows(current => current.filter(r => r.id !== rowId));
  }

  return (
    <>
      {rows.map(r => (
        <View key={r.id} style={s.card}>
          <Text style={s.title}>Not sent. Please book again.</Text>
          <Text style={s.body}>
            Your offline booking for {r.recipientName} ({r.destination}) was saved by an older version of
            the app and cannot be sent.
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
