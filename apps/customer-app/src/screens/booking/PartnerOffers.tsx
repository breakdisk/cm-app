import React from 'react';
import { ActivityIndicator, Pressable, StyleSheet, Text, TextInput, View } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { money } from '../../services/api/price';
import type { BoxOffer, BoxOfferReason } from '../../services/api/boxOffers';
import { BOX_SIZES, type BoxSize } from '../../lib/quote-engine';
import { offerKey, type useBoxOffers } from './useBoxOffers';
import { B } from './bookingTheme';

const REASONS: Record<BoxOfferReason, string> = {
  needs_size: 'Add the length, width and height of every box, or tap a standard size.',
  too_big: 'A box is too big or too heavy for our partners. Use a smaller box, or pack it in two boxes.',
  route: "No partner ships from your pickup city or country yet. Check the sender's city and country, or try the other freight mode.",
  zone: "We could not match the receiver's area. Enter the province below, or check the receiver's city.",
  size: 'No partner has a price for this box size. Try another standard size.',
  currency: 'Partner prices are not set up in your currency yet. Please contact the company to book this box.',
};
const NO_REASON = 'No partner can take this box right now. Please contact the company.';

export const transitText = (days: string) => (/[a-z]/i.test(days) ? days : `${days} days`);

/** Standard boxes: a tap fills the three sides. */
export function SizeChips({ box, sides, onPick }: {
  box: number;
  sides: { l: string; w: string; h: string };
  onPick: (size: BoxSize) => void;
}) {
  return (
    <View style={s.chips}>
      {BOX_SIZES.map(size => {
        const selected = [sides.l, sides.w, sides.h].join() === size.dims_cm.join();
        return (
          <Pressable key={size.id} onPress={() => onPick(size)}
            accessibilityRole="button" accessibilityState={{ selected }}
            accessibilityLabel={`${size.name} box, ${size.dimensions}, for box ${box}`}
            style={[s.chip, selected && s.selected]}>
            <Text style={s.chipName}>{size.name}</Text>
            <Text style={s.muted}>{size.dimensions}</Text>
          </Pressable>
        );
      })}
    </View>
  );
}

/** The partners' offers for this box, or why there are none. */
export function PartnerOffers({ offers, tier, province, onProvince }: {
  offers: ReturnType<typeof useBoxOffers>;
  /** The customer's level and what it takes off, where partners give it. */
  tier?: { name: string; percent: number };
  province: string;
  onProvince: (value: string) => void;
}) {
  const { status } = offers;
  if (status === 'off' || status === 'none') return null;
  const severalOrigins = (o: BoxOffer) => offers.offers.filter(x => x.carrier_id === o.carrier_id).length > 1;

  return (
    <View style={s.wrap}>
      {!!offers.notice && <Text style={s.warning} accessibilityLiveRegion="polite">{offers.notice}</Text>}

      {status === 'checking' && (
        <View style={s.line}>
          <Text style={[s.muted, s.grow]}>Checking partner prices…</Text>
          <ActivityIndicator size="small" color={B.intl} />
        </View>
      )}

      {status === 'failed' && offers.refused && (
        <Text style={s.error}>
          This account cannot book boxes. Sign out, then sign in with a customer phone number.
        </Text>
      )}

      {status === 'failed' && !offers.refused && (
        <View style={s.line}>
          <Text style={[s.error, s.grow]}>We couldn't check partner prices.</Text>
          <Pressable onPress={offers.retry} accessibilityRole="button" style={s.retry}>
            <Text style={s.retryText}>Try again</Text>
          </Pressable>
        </View>
      )}

      {status === 'reason' && (
        <Text style={s.warning} accessibilityLiveRegion="polite">
          {(offers.reason && REASONS[offers.reason]) || NO_REASON}
        </Text>
      )}

      {status === 'offers' && (
        <View style={s.wrap} accessibilityRole="radiogroup">
          <Text style={s.title}>{offers.offers.length > 1 ? 'Choose a partner' : 'Your partner'}</Text>
          {offers.offers.map(o => {
            const checked = !!offers.chosen && offerKey(offers.chosen) === offerKey(o);
            const total = money(o.total_cents, o.currency);
            const origin = severalOrigins(o) ? o.origin_name : null;
            const discount = o.member_discounts && tier && tier.percent > 0
              ? `Your ${tier.name} discount: ${tier.percent} % off here` : null;
            return (
              <Pressable key={offerKey(o)} onPress={() => offers.choose(o)}
                accessibilityRole="radio" accessibilityState={{ checked }}
                accessibilityLabel={[o.carrier_name, origin, transitText(o.transit_days), total, discount].filter(Boolean).join(', ')}
                style={[s.offer, checked && s.selected]}>
                <Ionicons name={checked ? 'radio-button-on' : 'radio-button-off'} size={20} color={checked ? B.intl : B.ink} />
                <View style={s.grow}>
                  <Text style={s.name}>{o.carrier_name}</Text>
                  {!!origin && <Text style={s.muted}>From {origin}</Text>}
                  <Text style={s.muted}>{transitText(o.transit_days)}</Text>
                  <Text style={s.total}>{total}</Text>
                  {!!discount && <Text style={s.discount}>{discount}</Text>}
                </View>
              </Pressable>
            );
          })}
        </View>
      )}

      {offers.askProvince && (
        <TextInput value={province} onChangeText={onProvince}
          accessibilityLabel="Receiver's province"
          placeholder="Receiver's province (optional)" placeholderTextColor="rgba(255,255,255,0.35)"
          style={s.input} />
      )}
    </View>
  );
}

const s = StyleSheet.create({
  wrap:      { gap: 8 },
  chips:     { flexDirection: 'row', flexWrap: 'wrap', gap: 8 },
  chip:      { minHeight: 44, justifyContent: 'center', paddingHorizontal: 12, paddingVertical: 6, borderRadius: 10, borderWidth: 1, borderColor: B.border },
  chipName:  { fontSize: 12, fontWeight: '600', color: B.ink },
  selected:  { borderColor: B.intl, backgroundColor: B.intlA(0.1) },
  line:      { flexDirection: 'row', alignItems: 'center', gap: 12, minHeight: 44 },
  grow:      { flex: 1, minWidth: 0 },
  title:     { fontSize: 13, fontWeight: '600', color: B.ink },
  offer:     { flexDirection: 'row', alignItems: 'flex-start', gap: 10, minHeight: 44, padding: 12, borderRadius: 12, borderWidth: 1, borderColor: B.border },
  name:      { fontSize: 14, fontWeight: '600', color: B.ink },
  muted:     { fontSize: 12, color: 'rgba(255,255,255,0.55)' },
  total:     { fontSize: 16, fontWeight: '700', color: B.ink, marginTop: 4, ...B.mono },
  discount:  { fontSize: 12, lineHeight: 18, color: B.local, marginTop: 2 },
  warning:   { fontSize: 12, lineHeight: 18, color: B.amber },
  error:     { fontSize: 12, lineHeight: 18, color: B.danger },
  retry:     { minHeight: 44, minWidth: 44, justifyContent: 'center', alignItems: 'center', paddingHorizontal: 8 },
  retryText: { fontSize: 13, fontWeight: '600', color: B.intl },
  input:     { minHeight: 44, backgroundColor: 'rgba(255,255,255,0.04)', borderWidth: 1, borderColor: B.border, borderRadius: 10, paddingHorizontal: 14, paddingVertical: 10, color: B.ink, fontSize: 14 },
});
