/**
 * Whole-home move, A6 — booked. The reference, the survey and the move day,
 * and what happens next. No crew lead is named at booking — the server names
 * one when a team takes the job — so the copy says "your crew lead", never a name.
 */
import React from 'react';
import { Pressable, ScrollView, StyleSheet, Text, useWindowDimensions, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { slotDay, slotHours } from '../../../services/api/homeMove';
import { HEADING, M } from '../theme';
import { Ambient, PrimaryButton } from '../ui';
import { h, HC, Section, SplitHeading } from './homeUi';

export function MoveHomeBookedScreen({ navigation, route }: { navigation: any; route: any }) {
  const insets = useSafeAreaInsets();
  const { width, fontScale } = useWindowDimensions();
  const stacked = fontScale > 1.15 || width < 380;
  const { awb, id, surveyAt, moveAt, offset = 480 } = route.params ?? {};
  const at = (iso: string, hours: number) => ({ starts_at: iso, ends_at: new Date(new Date(iso).getTime() + hours * 3_600_000).toISOString() });

  const surveyLine = surveyAt ? `${slotDay(surveyAt, offset)} · ${slotHours(at(surveyAt, 2), offset)}` : '';
  const moveStart = moveAt ? slotHours(at(moveAt, 4), offset).split(' – ')[0] : '';
  const moveLine = moveAt ? `${slotDay(moveAt, offset)} · Crew arrives ${moveStart}` : '';

  const steps: { title: string; meta: string }[] = [
    ...(surveyAt
      ? [
          { title: 'Your crew lead surveys the property', meta: surveyLine },
          { title: 'Inventory and crew confirmed', meta: 'Within 24 hours of the survey. Any correction reprices before you are charged.' },
        ]
      : [{ title: 'Inventory locked as declared', meta: 'No survey at this property size — what you captured is what the crew plans for.' }]),
    ...(moveAt ? [{ title: 'Crew and trucks arrive', meta: moveLine }] : []),
    { title: 'Move invoice', meta: 'Any survey fee is credited back on the invoice.' },
  ];

  const openJob = () => navigation.replace('MoveHomeJob', { id });

  const yourMove = !!id && (
    <Pressable
      onPress={openJob}
      accessibilityRole="button"
      accessibilityLabel="Your move"
      style={({ pressed }) => [s.ghost, stacked ? s.ghostStacked : s.ghostRow, pressed && { opacity: 0.75 }]}
    >
      <Ionicons name="home-outline" size={16} color="rgba(242,246,250,0.7)" />
      <Text style={s.ghostText} numberOfLines={1} adjustsFontSizeToFit>Your move</Text>
    </Pressable>
  );
  const done = (
    <PrimaryButton label="DONE" onPress={() => navigation.popToTop()} style={stacked ? undefined : s.done} />
  );

  return (
    <View style={h.root}>
      <Ambient />
      <ScrollView contentContainerStyle={[h.content, { paddingTop: insets.top + 40, paddingBottom: 24 }]}>
        <View style={s.chip}>
          <Text style={s.chipText} numberOfLines={2}>{awb ? `${awb} · BOOKED` : 'BOOKED'}</Text>
        </View>
        <View style={{ marginTop: 18 }}>
          <SplitHeading light="Your move" bold="is booked." size={34} />
        </View>
        <Text style={s.lede}>
          {surveyAt
            ? 'Your crew lead surveys the property and leads the crew on move day. One name, one company, both visits.'
            : 'Your crew lead runs the move. No survey at this property size, so the first visit is the move itself.'}
        </Text>

        <View style={s.cards}>
          {!!surveyAt && (
            <View style={[s.card, { backgroundColor: HC.amberTint, borderColor: HC.amberBorder }]}>
              <Text style={[s.kicker, { color: HC.amber }]}>SURVEY VISIT</Text>
              <Text style={s.cardLine}>{surveyLine}</Text>
              <Text style={s.cardSub}>Your crew lead checks the inventory</Text>
            </View>
          )}
          {!!moveAt && (
            <Pressable
              disabled={!id}
              onPress={openJob}
              accessibilityRole={id ? 'button' : undefined}
              accessibilityLabel={`Move day, ${moveLine}`}
              style={({ pressed }) => [s.card, { backgroundColor: 'rgba(45,212,232,0.06)', borderColor: 'rgba(45,212,232,0.24)' }, pressed && { opacity: 0.85 }]}
            >
              <Text style={[s.kicker, { color: HC.cyan }]}>MOVE DAY</Text>
              <Text style={s.cardLine}>{moveLine}</Text>
              <Text style={s.cardSub}>Your crew and trucks, as quoted</Text>
            </Pressable>
          )}
        </View>

        <View style={{ marginTop: 12 }}>
          <Section>What happens next</Section>
        </View>
        <View style={s.steps}>
          {steps.map((st) => (
            <View key={st.title} style={s.step}>
              <View style={s.stepDot} />
              <View style={{ flex: 1, minWidth: 0 }}>
                <Text style={s.stepTitle}>{st.title}</Text>
                <Text style={s.stepMeta}>{st.meta}</Text>
              </View>
            </View>
          ))}
        </View>

        {!!id && (
          <>
            <Pressable
              onPress={() => navigation.navigate('MoveCancel', { id, awb })}
              accessibilityRole="button"
              style={s.cancelHit}
            >
              <Text style={s.cancel}>Cancel this move</Text>
            </Pressable>
            <Text style={s.cancelNote}>Free until 48 hours before move day. Cancelling closer to the day follows the policy shown before you confirm.</Text>
          </>
        )}
      </ScrollView>
      {/* No top bar here, so scrolled copy would run under the status bar. */}
      <View pointerEvents="none" style={{ position: 'absolute', top: 0, left: 0, right: 0, height: insets.top, backgroundColor: M.ground }} />
      <View style={[h.footer, stacked ? null : s.footerRow, { paddingBottom: insets.bottom + 12 }]}>
        {stacked ? <>{done}{yourMove}</> : <>{yourMove}{done}</>}
      </View>
    </View>
  );
}

const s = StyleSheet.create({
  chip:       { alignSelf: 'flex-start', maxWidth: '100%', paddingVertical: 6, paddingHorizontal: 11, borderRadius: 8, borderWidth: 1, borderColor: 'rgba(45,212,232,0.3)' },
  chipText:   { fontSize: 10, letterSpacing: 2, textTransform: 'uppercase', color: HC.cyan },
  lede:       { fontSize: 13, lineHeight: 20, color: 'rgba(242,246,250,0.5)', marginTop: 2 },
  cards:      { marginTop: 12, gap: 9 },
  card:       { borderRadius: 16, paddingVertical: 15, paddingHorizontal: 16, borderWidth: 1 },
  kicker:     { fontSize: 10, letterSpacing: 1.8 },
  cardLine:   { fontFamily: HEADING, fontWeight: '700', fontSize: 21, lineHeight: 25, color: M.ink, marginTop: 6 },
  cardSub:    { fontSize: 11, lineHeight: 16, color: 'rgba(242,246,250,0.5)', marginTop: 6 },
  steps:      { gap: 16, marginTop: 2 },
  step:       { flexDirection: 'row', gap: 13 },
  stepDot:    { width: 7, height: 7, borderRadius: 4, marginTop: 6, backgroundColor: 'rgba(45,212,232,0.7)' },
  stepTitle:  { fontSize: 14, lineHeight: 19, color: M.ink },
  stepMeta:   { fontSize: 11, lineHeight: 16.5, color: 'rgba(242,246,250,0.45)', marginTop: 4 },
  cancelHit:  { alignSelf: 'center', minHeight: 44, justifyContent: 'center', marginTop: 30 },
  cancel:     { fontSize: 12, letterSpacing: 0.5, color: 'rgba(255,120,120,0.75)', borderBottomWidth: 1, borderBottomColor: 'rgba(255,120,120,0.3)', paddingBottom: 2 },
  cancelNote: { fontSize: 11, lineHeight: 16.5, textAlign: 'center', color: 'rgba(242,246,250,0.35)', marginTop: 2 },
  footerRow:  { flexDirection: 'row', alignItems: 'center' },
  ghost:      { height: 54, borderRadius: 16, borderWidth: 1, borderColor: 'rgba(255,255,255,0.12)', flexDirection: 'row', alignItems: 'center', justifyContent: 'center', gap: 9, paddingHorizontal: 12 },
  ghostRow:   { flex: 1, minWidth: 0 },
  ghostStacked: { alignSelf: 'stretch' },
  ghostText:  { fontSize: 13, color: 'rgba(242,246,250,0.7)', flexShrink: 1 },
  done:       { width: 110 },
});
