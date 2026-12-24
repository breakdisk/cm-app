import React from 'react';
import { ActivityIndicator, Pressable, StyleSheet, Text, View } from 'react-native';
import { money, type Price } from '../../services/api/price';
import { B } from './bookingTheme';

/** The server's price on the review step, or why there is none. */
export function PriceSummary({ price, loading, failed, onRetry, offlineCents, currency, accent }: {
  price: Price | null;
  loading: boolean;
  failed: boolean;
  onRetry: () => void;
  /** Set while offline: the full price without discount, 0 if unknown. */
  offlineCents: number | null;
  currency: string;
  accent: string;
}) {
  const row = (label: string, value: string, color?: string) => (
    <View key={label} style={s.row}>
      <Text style={s.label}>{label}</Text>
      <Text style={[s.value, color ? { color } : null]}>{value}</Text>
    </View>
  );
  const total = (cents: number, code: string) => (
    <View style={s.row}>
      <Text style={s.totalLabel}>Total</Text>
      <Text style={[s.totalValue, { color: accent }]}>{money(cents, code)}</Text>
    </View>
  );

  if (offlineCents !== null) {
    return (
      <View>
        <Text style={s.note}>The price could not be checked while you are offline.</Text>
        {offlineCents > 0 ? (
          <>
            <Text style={s.note}>Full price without discount. If the price is higher when sent, we ask you first.</Text>
            {total(offlineCents, currency)}
          </>
        ) : (
          <Text style={s.note}>You will be asked to confirm the price before it is booked.</Text>
        )}
      </View>
    );
  }
  if (loading) {
    return (
      <View style={s.row}>
        <Text style={s.label}>Checking the price…</Text>
        <ActivityIndicator size="small" color={accent} />
      </View>
    );
  }
  if (failed || !price) {
    return (
      <View style={s.row}>
        <Text style={[s.note, { flex: 1, color: B.danger }]}>We couldn't check the price.</Text>
        <Pressable onPress={onRetry} accessibilityRole="button" hitSlop={8}>
          <Text style={[s.value, { color: accent }]}>Try again</Text>
        </Pressable>
      </View>
    );
  }
  const amount = (cents: number) => money(cents, price.currency);
  return (
    <View>
      {price.rows.filter(r => r.amount_cents !== 0).map(r => row(r.label, amount(r.amount_cents)))}
      {price.tier_discount_cents > 0 && row('Tier discount', `−${amount(price.tier_discount_cents)}`, B.local)}
      {price.points_discount_cents > 0 && row('Points discount', `−${amount(price.points_discount_cents)}`, B.local)}
      {total(price.amount_cents, price.currency)}
      {price.discounts_unavailable && <Text style={s.note}>Discounts are not available right now.</Text>}
    </View>
  );
}

const s = StyleSheet.create({
  row:        { flexDirection: 'row', justifyContent: 'space-between', alignItems: 'center', gap: 12, paddingVertical: 6 },
  label:      { fontSize: 12, color: 'rgba(255,255,255,0.4)' },
  value:      { fontSize: 12, color: B.ink, ...B.mono },
  totalLabel: { fontSize: 14, fontWeight: '600', color: B.ink },
  totalValue: { fontSize: 20, fontWeight: '700', ...B.heading },
  note:       { fontSize: 12, lineHeight: 17, color: B.amber, paddingVertical: 3 },
});
