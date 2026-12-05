/**
 * Whole-home move, A1 — the property and the route. The route is part of the
 * intake because a home move is priced door to door and every load is a
 * round trip over it; the server geocodes both ends and measures it.
 */
import React, { useEffect, useState } from 'react';
import { ActivityIndicator, KeyboardAvoidingView, PixelRatio, Platform, ScrollView, StyleSheet, Text, useWindowDimensions, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { FLOORS, getCatalogue, surveyRequired, type HomeCatalogue, type PropertyType } from '../../../services/api/homeMove';
import { M } from '../theme';
import { Ambient, Field, Panel, PrimaryButton, TopBar } from '../ui';
import { routeReady, setDraft, useHomeDraft } from './homeDraft';
import { apiMessage, h, HC, Pills, ReadBackPanel, Section, SplitHeading, ToggleCard } from './homeUi';
import { WaitlistPanel } from './WaitlistPanel';

const TYPES: { value: PropertyType; label: string }[] = [
  { value: 'apartment', label: 'Apartment' },
  { value: 'villa', label: 'Villa' },
  { value: 'offices', label: 'Offices' },
];
const FLOOR_OPTIONS = FLOORS.map((label, value) => ({ value, label }));

const SURVEY_TAIL = 'the truck is booked. The survey fee is charged when you schedule it and comes straight off the quote total, so a booked move pays nothing for it.';
const NO_SURVEY_NOTE = 'A studio or one-bedroom apartment needs no survey. Your own inventory is the quote — declare anything that needs special packing and it prices from there.';

function surveyNote(type: PropertyType): string {
  if (type === 'villa') return `Every villa move is surveyed before ${SURVEY_TAIL}`;
  if (type === 'offices') return `Every office move is surveyed before ${SURVEY_TAIL}`;
  return `Two bedrooms and up, a surveyor attends before ${SURVEY_TAIL}`;
}

/** A street field with its city; stacks the city under the street on narrow
 *  screens or large type so neither is squashed. */
function AddressPair({ stacked, streetLabel, line1, city, onLine1, onCity }: {
  stacked: boolean; streetLabel: string; line1: string; city: string;
  onLine1: (v: string) => void; onCity: (v: string) => void;
}) {
  const fill = { flex: 0, alignSelf: 'stretch' as const };
  return (
    <View style={{ flexDirection: stacked ? 'column' : 'row', gap: 10 }}>
      <Field label={streetLabel} value={line1} onChangeText={onLine1} placeholder="Street and number" style={stacked ? fill : { flex: 2 }} />
      <Field label="City" value={city} onChangeText={onCity} placeholder="City" style={stacked ? fill : { flex: 1 }} />
    </View>
  );
}

export function MoveHomeSetScreen({ navigation }: { navigation: any }) {
  const insets = useSafeAreaInsets();
  const { width } = useWindowDimensions();
  const stacked = width < 380 || PixelRatio.getFontScale() > 1.15;
  const d = useHomeDraft();
  const p = d.property;
  const [catalogue, setCatalogue] = useState<HomeCatalogue | null | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setCatalogue(undefined);
    getCatalogue(p.type)
      .then((c) => {
        setCatalogue(c);
        // A size from another type's list cannot be priced; keep the choice
        // only while it still exists.
        if (c && !c.sizes.includes(p.size)) setDraft({ property: { ...p, size: c.sizes[Math.min(2, c.sizes.length - 1)] } });
      })
      .catch((e) => setError(apiMessage(e)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [p.type]);

  const setP = (patch: Partial<typeof p>) => setDraft({ property: { ...p, ...patch } });
  const sizes = catalogue?.sizes ?? [];
  const surveyed = surveyRequired(p, sizes);
  const ready =
    !!catalogue && sizes.includes(p.size) && routeReady(d);

  return (
    <KeyboardAvoidingView style={h.root} behavior={Platform.OS === 'ios' ? 'padding' : undefined}>
      <Ambient />
      <TopBar label="Whole-home move" onBack={() => navigation.goBack()} />
      <ScrollView contentContainerStyle={[h.content, { paddingBottom: 24 }]} keyboardShouldPersistTaps="handled">
        <ReadBackPanel read={d.read} />
        <SplitHeading light="The home," bold="then the inventory." size={34} />
        <Text style={[h.body, { lineHeight: 20, marginTop: 2 }]}>
          Every home move runs on the {catalogue?.truck_name ?? 'box truck'}. There is no vehicle to choose: the inventory decides how many trucks and how many loads.
        </Text>
        <WaitlistPanel onClaim={(id) => navigation.navigate('MoveHomeWaitlist', { id })} />

        {catalogue === null && (
          <Panel tone="amber"><Text style={h.body}>Whole-home moves aren't offered in your area yet.</Text></Panel>
        )}
        {error && <Panel tone="amber"><Text style={h.body}>{error}</Text></Panel>}

        <Section>Route</Section>
        <View style={x.route}>
          <View style={{ gap: 10 }}>
            <AddressPair
              stacked={stacked}
              streetLabel="Pick up"
              line1={d.origin.line1}
              city={d.origin.city}
              onLine1={(v) => setDraft({ origin: { ...d.origin, line1: v } })}
              onCity={(v) => setDraft({ origin: { ...d.origin, city: v } })}
            />
            <AddressPair
              stacked={stacked}
              streetLabel="Drop off"
              line1={d.destination.line1}
              city={d.destination.city}
              onLine1={(v) => setDraft({ destination: { ...d.destination, line1: v } })}
              onCity={(v) => setDraft({ destination: { ...d.destination, city: v } })}
            />
          </View>
          <Text style={x.routeNote}>Routed door to door when you price it. Every load is a round trip over this distance.</Text>
        </View>

        <Section>Property type</Section>
        <Pills label="Property type" options={TYPES} value={p.type} onChange={(type) => setP({ type })} />

        <Section>{p.type === 'offices' ? 'Office size' : 'Property size'}</Section>
        {catalogue === undefined ? (
          <ActivityIndicator color={M.accent} />
        ) : (
          <Pills label="Property size" options={sizes.map((s) => ({ value: s, label: s }))} value={p.size} onChange={(size) => setP({ size })} />
        )}

        <Section>Floor at pick-up</Section>
        <Pills label="Floor at pick-up" options={FLOOR_OPTIONS} value={p.pickup_floor} onChange={(pickup_floor) => setP({ pickup_floor })} />
        <ToggleCard title="Working lift at pick-up" note="No lift above the second floor adds a helper" value={p.pickup_has_lift} onChange={(pickup_has_lift) => setP({ pickup_has_lift })} />
        <ToggleCard title="Long carry to the truck" note="Over 40 m from door to loading point" value={p.long_carry} onChange={(long_carry) => setP({ long_carry })} />

        <Section>Floor at drop-off</Section>
        <Pills label="Floor at drop-off" options={FLOOR_OPTIONS} value={p.dropoff_floor} onChange={(dropoff_floor) => setP({ dropoff_floor })} />
        <ToggleCard title="Working lift at drop-off" note="A walk-up at either end adds a helper" value={p.dropoff_has_lift} onChange={(dropoff_has_lift) => setP({ dropoff_has_lift })} />

        {!!catalogue && (
          <View style={[x.survey, surveyed ? x.surveyOn : x.surveyOff]}>
            <View style={x.surveyHead}>
              <View style={[x.surveyDot, { backgroundColor: surveyed ? HC.amber : HC.cyan }]} />
              <Text style={[x.surveyLabel, { color: surveyed ? HC.amber : HC.cyan }]}>
                {surveyed ? 'Survey required · fee credited back' : 'No survey needed'}
              </Text>
            </View>
            <Text style={x.surveyNote}>{surveyed ? surveyNote(p.type) : NO_SURVEY_NOTE}</Text>
          </View>
        )}
      </ScrollView>
      <View style={[h.footer, { paddingBottom: insets.bottom + 12 }]}>
        <PrimaryButton label="CAPTURE THE INVENTORY →" disabled={!ready} onPress={() => navigation.navigate('MoveHomeRooms')} />
      </View>
    </KeyboardAvoidingView>
  );
}

const x = StyleSheet.create({
  route:       { borderRadius: 18, padding: 16, borderWidth: 1, borderColor: 'rgba(255,255,255,0.1)', backgroundColor: 'rgba(255,255,255,0.025)', gap: 12 },
  routeNote:   { fontSize: 11, lineHeight: 16, color: 'rgba(242,246,250,0.42)' },
  survey:      { borderRadius: 16, paddingVertical: 15, paddingHorizontal: 16, borderWidth: 1, marginTop: 4 },
  surveyOn:    { backgroundColor: HC.amberTint, borderColor: HC.amberBorder },
  surveyOff:   { backgroundColor: 'rgba(45,212,232,0.06)', borderColor: 'rgba(45,212,232,0.22)' },
  surveyHead:  { flexDirection: 'row', alignItems: 'center', gap: 8 },
  surveyDot:   { width: 6, height: 6, borderRadius: 3 },
  surveyLabel: { flexShrink: 1, fontSize: 10, letterSpacing: 1.8, textTransform: 'uppercase' },
  surveyNote:  { marginTop: 8, fontSize: 12, lineHeight: 18.6, color: 'rgba(242,246,250,0.55)' },
});
