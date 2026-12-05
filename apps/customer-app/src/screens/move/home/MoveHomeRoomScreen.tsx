/**
 * Whole-home move, A3 — one room. Tap a preset to add it; set how many and
 * whether it is dismantled and rebuilt or specially packed. Sizes and
 * weights are the catalogue's, served per tenant — nothing here is typed.
 *
 * The design's other capture modes (scan, photo, voice) resolve a detection
 * to a catalogue entry; they need a detection service that does not exist,
 * so those segments are drawn but say so, and send you back to the list.
 */
import React, { useEffect, useState } from 'react';
import { ActivityIndicator, Pressable, ScrollView, StyleSheet, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { getCatalogue, m3, roomTotals, type HomeCatalogue } from '../../../services/api/homeMove';
import { M } from '../theme';
import { Ambient, Panel, PrimaryButton, Stepper } from '../ui';
import { setItem, useHomeDraft } from './homeDraft';
import { apiMessage, h, HC, RoomBar, Section } from './homeUi';

type Mode = 'list' | 'scan' | 'photo' | 'voice';

const MODES: { value: Mode; label: string }[] = [
  { value: 'list', label: 'List' },
  { value: 'scan', label: 'Scan' },
  { value: 'photo', label: 'Photo' },
  { value: 'voice', label: 'Voice' },
];

const HINTS: Record<Mode, string> = {
  list: 'Tap to add. Hold nothing back — the count is the quote.',
  // The design's copy for these promises a capture that does not exist yet;
  // until a detection service does, say so rather than promise it.
  scan: 'Scanning comes later. The List adds the same items today.',
  photo: 'Photo capture comes later. The List adds the same items today.',
  voice: 'Voice capture comes later. The List adds the same items today.',
};

/** Item volumes as the design prints them: two decimals, so a 0.12 m³
 *  curtain fixture does not read as 0.1. Room totals stay at one. */
function m3Item(litres: number): string {
  return `${(litres / 1000).toFixed(2)} m³`;
}

const SOON: Record<Exclude<Mode, 'list'>, { icon: 'scan-outline' | 'camera-outline' | 'mic-outline'; text: string }> = {
  scan: { icon: 'scan-outline', text: "Scanning isn't available yet — add items from the List." },
  photo: { icon: 'camera-outline', text: "Photo capture isn't available yet — add items from the List." },
  voice: { icon: 'mic-outline', text: "Voice capture isn't available yet — add items from the List." },
};

export function MoveHomeRoomScreen({ navigation, route }: { navigation: any; route: any }) {
  const insets = useSafeAreaInsets();
  const d = useHomeDraft();
  const roomKey: string = route.params?.room;
  const [catalogue, setCatalogue] = useState<HomeCatalogue | null | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);
  const [mode, setMode] = useState<Mode>('list');

  useEffect(() => {
    getCatalogue(d.property.type).then(setCatalogue).catch((e) => setError(apiMessage(e)));
  }, [d.property.type]);

  const room = catalogue?.rooms.find((r) => r.key === roomKey);
  const listed = d.inventory[roomKey] ?? {};
  const t = room ? roomTotals(d.inventory, room) : { volumeL: 0, count: 0 };
  const listedItems = room ? room.items.filter((i) => listed[i.key]) : [];

  return (
    <View style={h.root}>
      <Ambient />
      <RoomBar
        title={room?.name ?? 'Room'}
        meta={`${t.count} item${t.count === 1 ? '' : 's'} · ${m3(t.volumeL)}`}
        onBack={() => navigation.goBack()}
      />

      <View style={s.modeWrap}>
        <View style={s.modes} accessibilityRole="tablist">
          {MODES.map((m) => {
            const on = m.value === mode;
            return (
              <Pressable
                key={m.value}
                onPress={() => setMode(m.value)}
                accessibilityRole="tab"
                accessibilityState={{ selected: on }}
                accessibilityLabel={m.value === 'list' ? 'List' : `${m.label}, not available yet`}
                style={[s.mode, on && s.modeOn]}
              >
                <Text style={[s.modeText, on && { color: HC.cyan }]} numberOfLines={1}>{m.label}</Text>
              </Pressable>
            );
          })}
        </View>
      </View>

      <ScrollView contentContainerStyle={[h.content, { paddingBottom: 24, paddingTop: 0, gap: 0 }]}>
        <Text style={s.hint}>{HINTS[mode]}</Text>
        {error && <Panel tone="amber"><Text style={h.body}>{error}</Text></Panel>}
        {!room && !error && <ActivityIndicator color={M.accent} style={{ marginTop: 24 }} />}
        {room && (
          <>
            {mode === 'list' ? (
              <View style={s.grid}>
                {room.items.map((item) => (
                  <Pressable
                    key={item.key}
                    onPress={() => setItem(roomKey, item.key, { qty: (listed[item.key]?.qty ?? 0) + 1 }, { dismantle: item.assembly, packing: item.packing })}
                    accessibilityRole="button"
                    accessibilityLabel={`Add ${item.name}`}
                    style={({ pressed }) => [s.preset, !!listed[item.key] && s.presetOn, pressed && { transform: [{ scale: 0.96 }] }]}
                  >
                    <Text style={s.presetName} numberOfLines={2}>{item.name}</Text>
                    <Text style={s.presetMeta}>{m3Item(item.volume_l)} · {item.weight_kg} kg{listed[item.key] ? ` · ×${listed[item.key].qty}` : ''}</Text>
                  </Pressable>
                ))}
              </View>
            ) : (
              <View style={s.soon}>
                <Ionicons name={SOON[mode].icon} size={30} color="rgba(242,246,250,0.5)" />
                <Text style={s.soonText}>{SOON[mode].text}</Text>
                <Pressable
                  onPress={() => setMode('list')}
                  accessibilityRole="button"
                  accessibilityLabel="Use the list"
                  hitSlop={8}
                  style={s.soonLink}
                >
                  <Text style={s.soonLinkText}>USE THE LIST</Text>
                </Pressable>
              </View>
            )}

            <Section>In this room</Section>
            {listedItems.length === 0 && (
              <Text style={s.empty}>Nothing captured yet. Tap an item above to add it — every mode writes to the same list.</Text>
            )}
            <View style={{ gap: 9, marginTop: 11 }}>
              {listedItems.map((item) => {
                const line = listed[item.key];
                return (
                  <View key={item.key} style={s.card}>
                    <View style={s.cardTop}>
                      <View style={{ flex: 1, minWidth: 0 }}>
                        <Text style={s.cardName}>{item.name}</Text>
                        <Text style={s.cardMeta}>{m3Item(line.qty * item.volume_l)} · {(line.qty * item.weight_kg).toLocaleString()} kg</Text>
                      </View>
                      <Stepper label={item.name} value={line.qty} min={0} max={200} onChange={(qty) => setItem(roomKey, item.key, { qty })} />
                    </View>
                    <View style={s.pillRow}>
                      {item.assembly && (
                        <OptPill
                          label="Dismantle & rebuild"
                          a11y={`Dismantle ${item.name}`}
                          on={line.dismantle}
                          onPress={() => setItem(roomKey, item.key, { dismantle: !line.dismantle })}
                        />
                      )}
                      <OptPill
                        label="Special packing"
                        a11y={`Pack ${item.name}`}
                        on={line.packing}
                        onPress={() => setItem(roomKey, item.key, { packing: !line.packing })}
                      />
                    </View>
                  </View>
                );
              })}
            </View>
          </>
        )}
      </ScrollView>
      <View style={[h.footer, { paddingBottom: insets.bottom + 12 }]}>
        <PrimaryButton label="ROOM DONE" onPress={() => navigation.goBack()} />
      </View>
    </View>
  );
}

function OptPill({ label, a11y, on, onPress }: { label: string; a11y: string; on: boolean; onPress: () => void }) {
  return (
    <Pressable
      onPress={onPress}
      accessibilityRole="checkbox"
      accessibilityState={{ checked: on }}
      accessibilityLabel={a11y}
      style={({ pressed }) => [s.opt, on ? s.optOn : s.optOff, pressed && { opacity: 0.8 }]}
    >
      <Text style={[s.optText, { color: on ? HC.cyan : 'rgba(242,246,250,0.55)' }]}>{label}</Text>
    </Pressable>
  );
}

const s = StyleSheet.create({
  modeWrap:   { paddingHorizontal: 18, paddingTop: 6 },
  modes:      { flexDirection: 'row', gap: 4, padding: 4, borderRadius: 14, backgroundColor: 'rgba(255,255,255,0.04)', borderWidth: 1, borderColor: 'rgba(255,255,255,0.07)' },
  mode:       { flex: 1, minHeight: 40, borderRadius: 10, alignItems: 'center', justifyContent: 'center', borderWidth: 1, borderColor: 'transparent', paddingHorizontal: 2 },
  modeOn:     { backgroundColor: 'rgba(45,212,232,0.16)', borderColor: 'rgba(45,212,232,0.36)' },
  modeText:   { fontSize: 12, color: 'rgba(242,246,250,0.5)' },
  hint:       { marginTop: 9, marginBottom: 14, fontSize: 11, lineHeight: 16.5, color: 'rgba(242,246,250,0.42)' },
  grid:       { flexDirection: 'row', flexWrap: 'wrap', gap: 8 },
  preset:     { width: '48%', flexGrow: 1, minHeight: 64, padding: 13, borderRadius: 14, borderWidth: 1, borderColor: 'rgba(255,255,255,0.09)', backgroundColor: 'rgba(255,255,255,0.03)' },
  presetOn:   { borderColor: M.accentBorder, backgroundColor: M.accentTint },
  presetName: { fontSize: 13, lineHeight: 17, color: M.ink },
  presetMeta: { fontSize: 10, color: 'rgba(242,246,250,0.42)', marginTop: 5 },
  soon:       { minHeight: 150, borderRadius: 18, borderWidth: 1, borderStyle: 'dashed', borderColor: 'rgba(255,255,255,0.16)', backgroundColor: 'rgba(255,255,255,0.03)', alignItems: 'center', justifyContent: 'center', gap: 10, padding: 16 },
  soonText:   { fontSize: 12, lineHeight: 17, color: 'rgba(242,246,250,0.5)', textAlign: 'center', flexShrink: 1 },
  soonLink:   { minHeight: 36, justifyContent: 'center', paddingHorizontal: 8 },
  soonLinkText: { fontSize: 11, letterSpacing: 1.6, color: HC.cyan },
  empty:      { marginTop: 11, fontSize: 13, lineHeight: 20, color: 'rgba(242,246,250,0.35)' },
  card:       { borderRadius: 16, paddingVertical: 14, paddingHorizontal: 15, borderWidth: 1, borderColor: 'rgba(255,255,255,0.09)', backgroundColor: 'rgba(255,255,255,0.025)' },
  cardTop:    { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: 12 },
  cardName:   { fontSize: 14, color: M.ink, flexShrink: 1 },
  cardMeta:   { fontSize: 11, color: 'rgba(242,246,250,0.45)', marginTop: 3 },
  pillRow:    { flexDirection: 'row', flexWrap: 'wrap', gap: 7, marginTop: 12 },
  opt:        { flexGrow: 1, flexBasis: 120, minHeight: 36, paddingVertical: 6, paddingHorizontal: 6, borderRadius: 9, borderWidth: 1, alignItems: 'center', justifyContent: 'center' },
  optOn:      { backgroundColor: 'rgba(45,212,232,0.12)', borderColor: 'rgba(45,212,232,0.36)' },
  optOff:     { backgroundColor: 'transparent', borderColor: 'rgba(255,255,255,0.12)' },
  optText:    { fontSize: 11, letterSpacing: 0.4, textAlign: 'center' },
});
