/** What the box order screens share, in the booking's look. */
import React from 'react';
import {
  ActivityIndicator, KeyboardAvoidingView, Platform, Pressable, RefreshControl, ScrollView, StyleSheet, Text, View,
} from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { LinearGradient } from 'expo-linear-gradient';
import { useNavigation } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { keyboardOpen, useKeyboardHeight } from '../../hooks/useKeyboardHeight';
import { money } from '../../services/api/price';
import type { BoxOrder, BoxOrderState } from '../../services/api/boxOrders';
import { B, BOOKING_GRAD } from '../booking/bookingTheme';

export const STATE_LABEL: Record<BoxOrderState, string> = {
  packing_ordered: 'Packing on its way',
  with_customer: 'Packing with you',
  shipped: 'Shipped',
  packing_failed: 'Packing not delivered',
  cancelled: 'Cancelled',
  closed: 'Closed',
};

/** An order booked without packing has none "with you"; unpaid packing is not on its way. */
export const stateLabel = (order: Pick<BoxOrder, 'state' | 'has_packing' | 'packing'>) => {
  if (order.state === 'packing_ordered' && order.packing?.payment?.status === 'waiting') return 'Waiting for payment';
  return !order.has_packing && order.state === 'with_customer' ? 'Box with you' : STATE_LABEL[order.state] ?? order.state;
};

export function Screen({ title, sub, children, onRefresh, refreshing }: {
  title: string; sub?: string; children: React.ReactNode; onRefresh?: () => void; refreshing?: boolean;
}) {
  const navigation = useNavigation<any>();
  const insets = useSafeAreaInsets();
  const keyboard = useKeyboardHeight();
  return (
    <KeyboardAvoidingView style={s.root} behavior={Platform.OS === 'ios' ? 'padding' : undefined}>
      <ScrollView
        style={{ marginBottom: keyboard }}
        contentContainerStyle={[s.content, { paddingTop: insets.top + 16, paddingBottom: keyboardOpen(keyboard) ? 24 : 40 }]}
        keyboardShouldPersistTaps="handled"
        refreshControl={onRefresh
          ? <RefreshControl refreshing={!!refreshing} onRefresh={onRefresh} tintColor={B.intl} /> : undefined}
      >
        <Pressable onPress={() => navigation.goBack()} accessibilityRole="button" accessibilityLabel="Back" style={s.back}>
          <Ionicons name="chevron-back" size={20} color={B.ink} />
        </Pressable>
        <Text style={s.title} accessibilityRole="header">{title}</Text>
        {!!sub && <Text style={s.muted}>{sub}</Text>}
        {children}
      </ScrollView>
    </KeyboardAvoidingView>
  );
}

export const Card = ({ title, children }: { title?: string; children: React.ReactNode }) => (
  <View style={s.card}>
    {!!title && <Text style={s.cardTitle}>{title}</Text>}
    {children}
  </View>
);

export function Button({ label, onPress, disabled, secondary, busy }: {
  label: string; onPress: () => void; disabled?: boolean; secondary?: boolean; busy?: boolean;
}) {
  const off = !!disabled || !!busy;
  const text = <Text style={[s.buttonText, secondary && { color: B.ink }]}>{label}</Text>;
  return (
    <Pressable onPress={onPress} disabled={off} accessibilityRole="button" accessibilityLabel={label}
      accessibilityState={{ disabled: off, busy: !!busy }}
      style={({ pressed }) => [s.button, secondary && s.secondary, (pressed || off) && { opacity: 0.5 }]}>
      {secondary ? <View style={s.buttonFill}>{text}</View> : (
        <LinearGradient colors={BOOKING_GRAD.intl} start={{ x: 0, y: 0 }} end={{ x: 1, y: 0 }} style={s.buttonFill}>
          {busy ? <ActivityIndicator size="small" color={B.onAccent} /> : text}
        </LinearGradient>
      )}
    </Pressable>
  );
}

/** A tappable line of a list of choices. */
export function Choice({ label, selected, role = 'radio', onPress, children }: {
  label: string; selected: boolean; role?: 'radio' | 'checkbox'; onPress: () => void; children: React.ReactNode;
}) {
  const icon = role === 'radio'
    ? (selected ? 'radio-button-on' : 'radio-button-off')
    : (selected ? 'checkbox' : 'square-outline');
  return (
    <Pressable onPress={onPress} accessibilityRole={role} accessibilityState={{ checked: selected }}
      accessibilityLabel={label} style={[s.choice, selected && s.selected]}>
      <Ionicons name={icon} size={20} color={selected ? B.intl : B.ink} />
      <View style={s.grow}>{children}</View>
    </Pressable>
  );
}

export function Stepper({ name, note, value, onChange, max }: {
  name: string; note: string; value: number; onChange: (value: number) => void; max: number;
}) {
  const step = (label: string, icon: 'remove' | 'add', next: number, off: boolean) => (
    <Pressable onPress={() => onChange(next)} disabled={off} accessibilityRole="button"
      accessibilityLabel={label} accessibilityState={{ disabled: off }}
      style={[s.step, off && { opacity: 0.35 }]}>
      <Ionicons name={icon} size={18} color={B.ink} />
    </Pressable>
  );
  return (
    <View style={s.stepper}>
      <View style={s.grow}>
        <Text style={s.text}>{name}</Text>
        <Text style={s.muted}>{note}</Text>
      </View>
      {step(`Remove one ${name}`, 'remove', value - 1, value <= 0)}
      <Text style={s.count} accessibilityLabel={`${value} of ${name}`}>{value}</Text>
      {step(`Add one ${name}`, 'add', value + 1, value >= max)}
    </View>
  );
}

export function Line({ label, value, total }: { label: string; value: string; total?: boolean }) {
  return (
    <View style={s.line}>
      <Text style={[total ? s.cardTitle : s.muted, s.grow]}>{label}</Text>
      <Text style={total ? s.total : s.text}>{value}</Text>
    </View>
  );
}

/** The rows of a price and its total. */
export function Rows({ rows, totalCents, totalLabel, currency }: {
  rows: { label: string; amount_cents: number }[]; totalCents: number; totalLabel: string; currency: string;
}) {
  return (
    <View>
      {rows.filter((r) => r.amount_cents !== 0).map((r, i) => (
        <Line key={`${r.label}-${i}`} label={r.label} value={money(r.amount_cents, currency)} />
      ))}
      <Line total label={totalLabel} value={money(totalCents, currency)} />
    </View>
  );
}

export function Failed({ message, onRetry }: { message: string; onRetry: () => void }) {
  return (
    <View style={s.line}>
      <Text style={[s.error, s.grow]}>{message}</Text>
      <Button label="Try again" secondary onPress={onRetry} />
    </View>
  );
}

export const Notice = ({ text }: { text: string | null }) =>
  text ? <Text style={s.warning} accessibilityLiveRegion="polite">{text}</Text> : null;

export const Loading = () => <ActivityIndicator color={B.intl} accessibilityLabel="Loading" />;

export const s = StyleSheet.create({
  root:       { flex: 1, backgroundColor: B.canvas },
  content:    { paddingHorizontal: 16, gap: 12 },
  back:       { width: 44, height: 44, justifyContent: 'center', alignItems: 'center', ...B.back },
  title:      { fontSize: 26, fontWeight: '700', color: B.ink, ...B.heading },
  card:       { backgroundColor: B.glass, borderWidth: 1, borderColor: B.border, borderRadius: 16, padding: 16, gap: 10, ...B.card },
  cardTitle:  { fontSize: 14, fontWeight: '700', color: B.ink, ...B.headingSemi },
  text:       { fontSize: 14, color: B.ink },
  link:       { fontSize: 14, fontWeight: '700', color: B.intl },
  muted:      { fontSize: 12, lineHeight: 17, color: 'rgba(255,255,255,0.55)' },
  total:      { fontSize: 20, fontWeight: '700', color: B.ink, ...B.heading },
  warning:    { fontSize: 12, lineHeight: 18, color: B.amber },
  error:      { fontSize: 12, lineHeight: 18, color: B.danger },
  grow:       { flex: 1, minWidth: 0 },
  line:       { flexDirection: 'row', alignItems: 'center', gap: 12, paddingVertical: 4 },
  wrapRow:    { flexDirection: 'row', flexWrap: 'wrap', gap: 8 },
  button:     { borderRadius: B.button.borderRadius, overflow: 'hidden' },
  secondary:  { borderWidth: 1, borderColor: B.border, backgroundColor: B.glass },
  buttonFill: { minHeight: 44, alignItems: 'center', justifyContent: 'center', paddingHorizontal: 14, ...B.button },
  buttonText: { fontSize: 14, fontWeight: '700', color: B.onAccent, textAlign: 'center', ...B.buttonText },
  choice:     { flexDirection: 'row', alignItems: 'flex-start', gap: 10, minHeight: 44, padding: 12, borderRadius: 12, borderWidth: 1, borderColor: B.border },
  selected:   { borderColor: B.intl, backgroundColor: B.intlA(0.1) },
  stepper:    { flexDirection: 'row', alignItems: 'center', gap: 8 },
  step:       { width: 44, height: 44, borderRadius: 10, borderWidth: 1, borderColor: B.border, alignItems: 'center', justifyContent: 'center' },
  count:      { minWidth: 24, textAlign: 'center', fontSize: 16, color: B.ink },
});
