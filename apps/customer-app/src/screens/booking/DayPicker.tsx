/** One day, today to 60 days out, as a row to swipe through. */
import React, { useMemo } from 'react';
import { Pressable, ScrollView, StyleSheet, Text, View } from 'react-native';
import { addDays, dayKey, dayLabel, longDayLabel } from '../../utils/localDate';
import { B } from './bookingTheme';

export const DAYS_AHEAD = 60;

export function DayPicker({ label, value, onChange, asap }: {
  label: string;
  /** "YYYY-MM-DD", or null for "As soon as possible". */
  value: string | null;
  onChange: (value: string | null) => void;
  /** Offers "As soon as possible" first. */
  asap?: boolean;
}) {
  const today = dayKey(new Date());
  const days = useMemo(() => Array.from({ length: DAYS_AHEAD + 1 }, (_, i) => addDays(today, i)), [today]);
  const chip = (key: string | null, text: string, spoken: string) => {
    const selected = value === key;
    return (
      <Pressable key={key ?? 'asap'} onPress={() => onChange(key)}
        accessibilityRole="radio" accessibilityState={{ checked: selected }}
        accessibilityLabel={`${label}: ${spoken}`}
        style={[s.chip, selected && s.selected]}>
        <Text style={[s.text, selected && { color: B.accent }]}>{text}</Text>
      </Pressable>
    );
  };
  return (
    <View style={s.wrap}>
      <Text style={s.label}>{label}</Text>
      <ScrollView horizontal showsHorizontalScrollIndicator={false} keyboardShouldPersistTaps="handled"
        contentContainerStyle={s.row} accessibilityRole="radiogroup">
        {asap && chip(null, 'As soon as possible', 'as soon as possible')}
        {days.map((key, i) => chip(key, i === 0 ? 'Today' : dayLabel(key), longDayLabel(key)))}
      </ScrollView>
    </View>
  );
}

const s = StyleSheet.create({
  wrap:     { gap: 6 },
  label:    { fontSize: 13, fontWeight: '600', color: B.ink },
  row:      { gap: 8 },
  chip:     { minHeight: 44, minWidth: 44, justifyContent: 'center', alignItems: 'center', paddingHorizontal: 14, borderRadius: 10, borderWidth: 1, borderColor: B.border },
  selected: { borderColor: B.accent, backgroundColor: B.accentA(0.1) },
  text:     { fontSize: 13, color: B.ink },
});
