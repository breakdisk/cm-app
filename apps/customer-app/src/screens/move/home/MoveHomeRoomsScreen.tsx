/**
 * Whole-home move, A2 — the rooms. A running total, one row per room with
 * its items and volume, and a declaration before pricing: the customer
 * confirms the list they are pricing, and any later change un-declares it.
 */
import React, { useEffect, useState } from 'react';
import { ActivityIndicator, Pressable, ScrollView, StyleSheet, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { getCatalogue, m3, roomTotals, totals, type HomeCatalogue } from '../../../services/api/homeMove';
import { HEADING, M } from '../theme';
import { Ambient, Panel, PrimaryButton, TopBar } from '../ui';
import { setDraft, useHomeDraft, routeReady } from './homeDraft';
import { apiMessage, CheckCard, h, HC, ReadBackPanel, Section } from './homeUi';

export function MoveHomeRoomsScreen({ navigation }: { navigation: any }) {
  const insets = useSafeAreaInsets();
  const d = useHomeDraft();
  const [catalogue, setCatalogue] = useState<HomeCatalogue | null | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    getCatalogue(d.property.type).then(setCatalogue).catch((e) => setError(apiMessage(e)));
  }, [d.property.type]);

  const all = totals(d.inventory, catalogue ?? null);
  const rooms = catalogue?.rooms ?? [];
  const packCount = Object.values(d.inventory).reduce(
    (n, room) => n + Object.values(room).reduce((m, it) => m + (it.packing ? it.qty : 0), 0), 0);
  const typeLabel = d.property.type === 'offices' ? 'Offices' : d.property.type === 'villa' ? 'Villa' : 'Apartment';
  const from = d.origin.city.trim();
  const to = d.destination.city.trim();
  const routeText = from && to ? `${from} → ${to}` : '';
  // Landing here straight from a sentence skips the property step, where the
  // addresses are written. The quote needs both ends, so ask for them first.
  const routed = routeReady(d);

  return (
    <View style={h.root}>
      <Ambient />
      <TopBar label="Inventory by room" onBack={() => navigation.goBack()} />
      <ScrollView contentContainerStyle={[h.content, { paddingBottom: 24 }]}>
        <ReadBackPanel read={d.read} onChangeProperty={() => navigation.navigate('MoveHomeSet')} />
        {error && <Panel tone="amber"><Text style={h.body}>{error}</Text></Panel>}

        <View style={x.totals}>
          <View style={x.totalsRow}>
            <Text style={x.volume}>{m3(all.volumeL)}</Text>
            <Text style={x.counts}>{all.count} item{all.count === 1 ? '' : 's'} · {all.weightKg.toLocaleString()} kg</Text>
          </View>
          <View style={x.routeRow}>
            <Ionicons name="bus-outline" size={15} color={HC.cyan} />
            <Text style={x.routeText}>
              {[typeLabel, d.property.size, routeText].filter(Boolean).join(' · ')}
            </Text>
          </View>
          <Text style={x.totalsNote}>The quote sizes the trucks and loads from this volume and weight, door to door.</Text>
        </View>

        <Section>{d.property.type === 'offices' ? 'Areas' : 'Rooms'}</Section>
        {catalogue === undefined && !error && <ActivityIndicator color={M.accent} />}
        <View style={{ gap: 9 }}>
          {rooms.map((r) => {
            const t = roomTotals(d.inventory, r);
            const has = t.count > 0;
            return (
              <Pressable
                key={r.key}
                onPress={() => navigation.navigate('MoveHomeRoom', { room: r.key })}
                accessibilityRole="button"
                accessibilityLabel={`${r.name}, ${t.count} items`}
                style={({ pressed }) => [x.room, { borderColor: has ? 'rgba(255,255,255,0.1)' : 'rgba(255,255,255,0.06)' }, pressed && { transform: [{ scale: 0.98 }] }]}
              >
                <View style={h.row}>
                  <View style={{ flex: 1, minWidth: 0 }}>
                    <Text style={[x.roomName, { color: has ? M.ink : 'rgba(242,246,250,0.45)' }]}>{r.name}</Text>
                    <Text style={[x.roomMeta, { color: has ? 'rgba(242,246,250,0.5)' : 'rgba(242,246,250,0.3)' }]}>
                      {has ? `${t.count} item${t.count === 1 ? '' : 's'} · ${m3(t.volumeL)}` : 'Nothing captured yet'}
                    </Text>
                  </View>
                  <Ionicons name="chevron-forward" size={16} color="rgba(242,246,250,0.4)" />
                </View>
                <View style={h.bar}>
                  <View style={[h.barFill, { width: `${Math.min(100, (t.volumeL / 8000) * 100)}%` }]} />
                </View>
              </Pressable>
            );
          })}
        </View>

        <View style={{ marginTop: 10 }}>
          <CheckCard
            label="I have declared every item needing special packing or special handling"
            note={packCount > 0
              ? `${packCount} item${packCount === 1 ? '' : 's'} flagged for special packing. Anything undeclared that needs it is handled on the day at the day rate.`
              : 'Nothing flagged yet. Glass, stone tops, screens, art, instruments and safes all need declaring.'}
            value={d.declared}
            onChange={(declared) => setDraft({ declared })}
          />
        </View>
      </ScrollView>
      <View style={[h.footer, { paddingBottom: insets.bottom + 12 }]}>
        <PrimaryButton
          label={!d.declared ? 'DECLARE TO CONTINUE' : routed ? 'PRICE THE MOVE' : 'ADD THE ADDRESSES'}
          disabled={!d.declared || all.count === 0}
          onPress={() => navigation.navigate(routed ? 'MoveHomeQuote' : 'MoveHomeSet')}
        />
      </View>
    </View>
  );
}

const x = StyleSheet.create({
  totals:     { borderRadius: 20, padding: 18, borderWidth: 1, borderColor: 'rgba(255,255,255,0.1)', backgroundColor: 'rgba(255,255,255,0.05)' },
  totalsRow:  { flexDirection: 'row', alignItems: 'baseline', justifyContent: 'space-between', gap: 12, flexWrap: 'wrap' },
  volume:     { fontFamily: HEADING, fontWeight: '700', fontSize: 34, color: M.ink },
  counts:     { fontSize: 12, color: 'rgba(242,246,250,0.5)' },
  routeRow:   { marginTop: 12, flexDirection: 'row', gap: 8, alignItems: 'center' },
  routeText:  { flexShrink: 1, fontSize: 13, color: HC.cyan },
  totalsNote: { marginTop: 8, fontSize: 11, lineHeight: 16, color: 'rgba(242,246,250,0.42)' },
  room:       { borderRadius: 16, paddingVertical: 15, paddingHorizontal: 16, borderWidth: 1, backgroundColor: 'rgba(255,255,255,0.02)' },
  roomName:   { fontSize: 15 },
  roomMeta:   { fontSize: 11, marginTop: 3 },
});
