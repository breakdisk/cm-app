/**
 * Pieces the whole-home screens share: the read-back panel from the design
 * (what the prompt box read), the split-weight heading, pill, radio, toggle
 * and checkbox rows, a header for one room, and common styles.
 */
import React, { useState } from 'react';
import { Pressable, StyleProp, StyleSheet, Text, View, ViewStyle } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { HEADING, HEADING_LIGHT, M } from '../theme';
import type { ReadBack } from './homeDraft';

export function apiMessage(err: any): string {
  return err?.data?.error?.message ?? err?.data?.message ?? err?.message ?? 'Something went wrong.';
}

export function makeKey(): string {
  return `hm_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
}

/** The design's cyan and amber for the home screens, from the handoff. */
export const HC = {
  cyan:        '#2dd4e8',
  amber:       '#ffb020',
  amberTint:   'rgba(255,176,32,0.07)',
  amberBorder: 'rgba(255,176,32,0.24)',
} as const;

/** "From your message": the sentence and what was read from it. Dismissing
 *  hides it for this screen; it never un-fills the intake. */
export function ReadBackPanel({ read, onChangeProperty }: { read: ReadBack | null; onChangeProperty?: () => void }) {
  const [hidden, setHidden] = useState(false);
  if (!read || hidden) return null;
  return (
    <View style={h.read}>
      <View style={h.readHead}>
        <Ionicons name="sparkles-outline" size={14} color={HC.cyan} />
        <Text style={h.readLabel}>FROM YOUR MESSAGE</Text>
        <Pressable onPress={() => setHidden(true)} accessibilityRole="button" accessibilityLabel="Dismiss what was read from your message" hitSlop={10}>
          <Text style={h.dismiss}>DISMISS</Text>
        </Pressable>
      </View>
      <Text style={h.sentence}>“{read.sentence}”</Text>
      {read.chips.length > 0 && (
        <View style={h.chips}>
          {read.chips.map((c) => <View key={c} style={h.chip}><Text style={h.chipText}>{c}</Text></View>)}
        </View>
      )}
      <Text style={h.readNote}>
        {read.confident
          ? 'Read from your message. Correct anything that is wrong before you price it.'
          : 'Read from your message. Fill in what is missing below.'}
      </Text>
      {onChangeProperty && (
        <Pressable onPress={onChangeProperty} accessibilityRole="button" style={({ pressed }) => [h.outline, pressed && { opacity: 0.7 }]}>
          <Text style={h.outlineText}>CHANGE THE PROPERTY</Text>
        </Pressable>
      )}
    </View>
  );
}

/** The design's split-weight heading: a light line over a bold one. */
export function SplitHeading({ light, bold, size = 34 }: { light: string; bold: string; size?: number }) {
  return (
    <Text style={[h.split, { fontSize: size, lineHeight: Math.round(size * 1.06) }]} accessibilityRole="header">
      <Text style={h.splitLight}>{light}</Text>
      {'\n'}
      <Text style={h.splitBold}>{bold}</Text>
    </Text>
  );
}

/** A section label, 11px uppercase, spaced as the design spaces them. */
export function Section({ children, first }: { children: React.ReactNode; first?: boolean }) {
  return <Text style={[h.section, first && { marginTop: 8 }]}>{children}</Text>;
}

export function Pills<T extends string | number>({ options, value, onChange, label }: {
  options: { value: T; label: string }[];
  value: T;
  onChange: (v: T) => void;
  label: string;
}) {
  return (
    <View style={h.pills} accessibilityRole="radiogroup" accessibilityLabel={label}>
      {options.map((o) => {
        const on = o.value === value;
        return (
          <Pressable
            key={String(o.value)}
            onPress={() => onChange(o.value)}
            accessibilityRole="radio"
            accessibilityState={{ selected: on }}
            style={({ pressed }) => [h.pill, on && h.pillOn, pressed && { transform: [{ scale: 0.94 }] }]}
          >
            <Text style={[h.pillText, on && { color: M.accent }]}>{o.label}</Text>
          </Pressable>
        );
      })}
    </View>
  );
}

/** One choice in a vertical list: a radio dot, a label (and note), and a
 *  value on the right. Disabled rows stay readable and say why. */
export function RadioRow({ label, note, right, on, disabled, onPress, style }: {
  label: string;
  note?: string;
  right?: string;
  on: boolean;
  disabled?: boolean;
  onPress: () => void;
  style?: StyleProp<ViewStyle>;
}) {
  return (
    <Pressable
      onPress={onPress}
      disabled={disabled}
      accessibilityRole="radio"
      accessibilityState={{ selected: on, disabled: !!disabled }}
      accessibilityLabel={[label, note, right].filter(Boolean).join(', ')}
      style={({ pressed }) => [h.radio, on && h.radioOn, pressed && { transform: [{ scale: 0.98 }] }, style]}
    >
      <View style={[h.dot, on && { borderColor: HC.cyan }]}>{on && <View style={h.dotFill} />}</View>
      <View style={{ flex: 1, minWidth: 0 }}>
        <Text style={[h.radioLabel, disabled && { color: 'rgba(242,246,250,0.36)' }]}>{label}</Text>
        {!!note && <Text style={h.radioNote}>{note}</Text>}
      </View>
      {!!right && <Text style={[h.radioRight, on && { color: M.ink }]} numberOfLines={2}>{right}</Text>}
    </Pressable>
  );
}

/** A full-width row that flips a yes/no: title, a note, and a switch drawn
 *  as the design's pill track. The whole row is the control. */
export function ToggleCard({ title, note, value, onChange, style }: {
  title: string;
  note?: string;
  value: boolean;
  onChange: (v: boolean) => void;
  style?: StyleProp<ViewStyle>;
}) {
  return (
    <Pressable
      onPress={() => onChange(!value)}
      accessibilityRole="switch"
      accessibilityState={{ checked: value }}
      accessibilityLabel={title}
      style={({ pressed }) => [h.toggleCard, pressed && { opacity: 0.85 }, style]}
    >
      <View style={{ flex: 1, minWidth: 0 }}>
        <Text style={h.toggleTitle}>{title}</Text>
        {!!note && <Text style={h.toggleNote}>{note}</Text>}
      </View>
      <View style={[h.track, value && h.trackOn]}>
        <View style={[h.knob, value && h.knobOn]} />
      </View>
    </Pressable>
  );
}

/** A declaration: a checkbox card, amber until it is ticked. */
export function CheckCard({ label, note, value, onChange }: { label: string; note?: string; value: boolean; onChange: (v: boolean) => void }) {
  return (
    <Pressable
      onPress={() => onChange(!value)}
      accessibilityRole="checkbox"
      accessibilityState={{ checked: value }}
      accessibilityLabel={label}
      style={({ pressed }) => [h.check, value ? h.checkOn : h.checkOff, pressed && { opacity: 0.85 }]}
    >
      <View style={[h.box, value && h.boxOn]}>
        {value && <Ionicons name="checkmark" size={14} color={M.accentInk} />}
      </View>
      <View style={{ flex: 1, minWidth: 0 }}>
        <Text style={h.checkLabel}>{label}</Text>
        {!!note && <Text style={h.checkNote}>{note}</Text>}
      </View>
    </Pressable>
  );
}

/** The top bar for one room: back, then the room's name over its totals. */
export function RoomBar({ title, meta, onBack }: { title: string; meta: string; onBack: () => void }) {
  const insets = useSafeAreaInsets();
  return (
    <View style={[h.roomBar, { paddingTop: insets.top + 10 }]}>
      <Pressable onPress={onBack} hitSlop={6} accessibilityRole="button" accessibilityLabel="Back" style={({ pressed }) => [h.roomBack, pressed && { transform: [{ scale: 0.9 }] }]}>
        <Ionicons name="chevron-back" size={20} color="rgba(242,246,250,0.8)" />
      </Pressable>
      <View style={{ flex: 1, minWidth: 0 }}>
        <Text style={h.roomTitle} numberOfLines={1} accessibilityRole="header">{title}</Text>
        <Text style={h.roomMeta} numberOfLines={1}>{meta}</Text>
      </View>
    </View>
  );
}

export const h = StyleSheet.create({
  root:      { flex: 1, backgroundColor: M.ground },
  content:   { paddingHorizontal: 18, gap: 12 },
  heading:   { fontFamily: HEADING, fontWeight: '700', fontSize: 26, lineHeight: 30, color: M.ink, marginTop: 4, marginBottom: 6 },
  split:     { color: M.ink, letterSpacing: -0.3 },
  splitLight:{ fontFamily: HEADING_LIGHT, fontWeight: '300' },
  splitBold: { fontFamily: HEADING, fontWeight: '700' },
  section:   { fontSize: 11, letterSpacing: 2.2, textTransform: 'uppercase', color: M.label, marginTop: 16 },
  body:      { fontSize: 13, lineHeight: 19, color: M.muted },
  note:      { fontSize: 11, lineHeight: 16, color: M.faint },
  row:       { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: 12 },
  rowLabel:  { fontSize: 14, color: M.ink, flexShrink: 1 },
  big:       { fontFamily: HEADING, fontWeight: '700', fontSize: 30, color: M.ink },
  footer:    { paddingHorizontal: 14, paddingTop: 10, gap: 10, borderTopWidth: 1, borderTopColor: M.hairline, backgroundColor: 'rgba(5,8,16,0.92)' },
  read:      { borderRadius: 18, paddingVertical: 15, paddingHorizontal: 16, backgroundColor: 'rgba(45,212,232,0.07)', borderWidth: 1, borderColor: 'rgba(45,212,232,0.26)', marginBottom: 6 },
  readHead:  { flexDirection: 'row', alignItems: 'center', gap: 8 },
  readLabel: { flex: 1, minWidth: 0, fontSize: 10, letterSpacing: 1.8, color: '#2dd4e8' },
  dismiss:   { fontSize: 10, letterSpacing: 1.4, color: 'rgba(242,246,250,0.45)' },
  sentence:  { marginTop: 10, fontSize: 13, lineHeight: 19.5, color: 'rgba(242,246,250,0.72)' },
  chips:     { flexDirection: 'row', flexWrap: 'wrap', gap: 7, marginTop: 12 },
  chip:      { paddingVertical: 6, paddingHorizontal: 11, borderRadius: 999, backgroundColor: 'rgba(45,212,232,0.14)', borderWidth: 1, borderColor: 'rgba(45,212,232,0.3)' },
  chipText:  { fontSize: 12, color: '#bdf3fb' },
  readNote:  { marginTop: 11, fontSize: 11, lineHeight: 16.5, color: 'rgba(242,246,250,0.45)' },
  outline:   { marginTop: 13, minHeight: 44, borderRadius: 13, borderWidth: 1, borderColor: 'rgba(255,255,255,0.14)', alignItems: 'center', justifyContent: 'center', paddingHorizontal: 12 },
  outlineText: { color: 'rgba(242,246,250,0.8)', letterSpacing: 1.7, fontSize: 12 },
  pills:     { flexDirection: 'row', flexWrap: 'wrap', gap: 8 },
  pill:      { minHeight: 40, paddingHorizontal: 14, borderRadius: 999, borderWidth: 1, borderColor: M.hairlineStrong, alignItems: 'center', justifyContent: 'center' },
  pillOn:    { borderColor: M.accentBorder, backgroundColor: M.accentTintStrong },
  pillText:  { fontSize: 13, color: M.muted },
  radio:     { flexDirection: 'row', alignItems: 'center', gap: 12, minHeight: 48, paddingVertical: 13, paddingHorizontal: 15, borderRadius: 14, borderWidth: 1, borderColor: 'rgba(255,255,255,0.08)' },
  radioOn:   { borderColor: 'rgba(45,212,232,0.34)', backgroundColor: 'rgba(45,212,232,0.08)' },
  dot:       { width: 16, height: 16, borderRadius: 8, borderWidth: 1, borderColor: 'rgba(255,255,255,0.2)', alignItems: 'center', justifyContent: 'center' },
  dotFill:   { width: 7, height: 7, borderRadius: 4, backgroundColor: '#2dd4e8' },
  radioLabel:{ fontSize: 14, color: M.ink },
  radioNote: { fontSize: 11, lineHeight: 15, color: M.faint, marginTop: 3 },
  radioRight:{ flexShrink: 1, maxWidth: '48%', textAlign: 'right', fontSize: 12, color: 'rgba(242,246,250,0.55)', fontVariant: ['tabular-nums'] },
  toggleCard:{ flexDirection: 'row', alignItems: 'center', gap: 14, minHeight: 56, paddingVertical: 15, paddingHorizontal: 16, borderRadius: 16, borderWidth: 1, borderColor: M.hairline, backgroundColor: 'rgba(255,255,255,0.03)' },
  toggleTitle: { fontSize: 14, color: M.ink },
  toggleNote:  { fontSize: 11, lineHeight: 15, color: M.faint, marginTop: 3 },
  track:     { width: 44, height: 26, borderRadius: 13, padding: 3, borderWidth: 1, borderColor: 'rgba(255,255,255,0.14)', backgroundColor: 'rgba(255,255,255,0.06)', justifyContent: 'center' },
  trackOn:   { borderColor: 'rgba(45,212,232,0.5)', backgroundColor: 'rgba(45,212,232,0.3)' },
  knob:      { width: 18, height: 18, borderRadius: 9, backgroundColor: 'rgba(242,246,250,0.6)' },
  knobOn:    { alignSelf: 'flex-end', backgroundColor: '#2dd4e8' },
  check:     { flexDirection: 'row', alignItems: 'flex-start', gap: 12, padding: 16, borderRadius: 16, borderWidth: 1 },
  checkOn:   { backgroundColor: 'rgba(45,212,232,0.06)', borderColor: 'rgba(45,212,232,0.26)' },
  checkOff:  { backgroundColor: 'rgba(255,176,32,0.06)', borderColor: 'rgba(255,176,32,0.24)' },
  box:       { width: 22, height: 22, borderRadius: 7, borderWidth: 1, borderColor: 'rgba(255,255,255,0.2)', alignItems: 'center', justifyContent: 'center' },
  boxOn:     { backgroundColor: '#2dd4e8', borderColor: '#2dd4e8' },
  checkLabel:{ fontSize: 13, lineHeight: 19, color: 'rgba(242,246,250,0.85)' },
  checkNote: { fontSize: 11, lineHeight: 16.5, color: 'rgba(242,246,250,0.45)', marginTop: 6 },
  roomBar:   { flexDirection: 'row', alignItems: 'center', gap: 12, paddingHorizontal: 18, paddingBottom: 10 },
  roomBack:  { width: 44, height: 44, borderRadius: 12, borderWidth: 1, borderColor: 'rgba(255,255,255,0.1)', alignItems: 'center', justifyContent: 'center' },
  roomTitle: { fontFamily: HEADING, fontWeight: '700', fontSize: 19, lineHeight: 22, color: M.ink },
  roomMeta:  { fontSize: 11, color: 'rgba(242,246,250,0.45)', marginTop: 2 },
  bar:       { height: 2, borderRadius: 2, backgroundColor: 'rgba(255,255,255,0.06)', overflow: 'hidden', marginTop: 13 },
  barFill:   { height: 2, borderRadius: 2, backgroundColor: 'rgba(45,212,232,0.6)' },
});
