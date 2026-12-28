/** Order packing: where and when, which partner, how many boxes, what it costs. */
import React, { useEffect, useRef, useState } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useSelector } from 'react-redux';
import * as SecureStore from 'expo-secure-store';
import type { RootState } from '../../store';
import AddressInput from '../booking/AddressInput';
import { CountryPickerRN } from '../booking/BookingScreen';
import { DayPicker } from '../booking/DayPicker';
import {
  createBoxOrder, getPackingOffers, refusalCode, type PackingPartner, type PaymentMethod,
} from '../../services/api/boxOrders';
import { money } from '../../services/api/price';
import { getMyTenant } from '../../services/api/tenant';
import { COUNTRY_FOR_CURRENCY } from '../../services/api/move';
import { hasPostalCodes } from '../move/intakeDetails';
import { NoPlaceError, currentPlace, pinFits, type Place } from '../../lib/currentPlace';
import { makeIdempotencyKey } from '../../utils/idempotency';
import { startCheckout } from '../../services/checkoutSteps';
import { addDays, dayKey, dayLabel } from '../../utils/localDate';
import { PayChoice, bankPage } from './PayChoice';
import { Button, Card, Choice, Failed, Loading, Notice, Rows, Screen, Stepper, s } from './ui';

const MAX_BOXES = 20;
const MAX_PER_EXTRA = 50;
const PRICE_HOLD_DAYS = 30;
const partnerKey = (p: PackingPartner) => `${p.carrier_id}|${p.origin_name}`;

export function BoxOrderScreen({ route }: { route?: any }) {
  const navigation = useNavigation<any>();
  const prefill = route?.params?.prefill ?? {};
  /** "Order again": what the ended order held, by size id and extra name. */
  const again: {
    carrier_id: string; origin_name: string; sizes: Record<string, number>; extras: Record<string, number>;
  } | undefined = route?.params?.again;
  const auth = useSelector((state: RootState) => state.auth);

  const [name, setName] = useState<string>(prefill.from_name ?? auth.name ?? '');
  const [phone, setPhone] = useState<string>(prefill.from_phone ?? '');
  const [street, setStreet] = useState<string>(prefill.from_line ?? '');
  const [city, setCity] = useState<string>(prefill.from_city ?? '');
  const [zip, setZip] = useState<string>(prefill.from_zip ?? '');
  const [country, setCountry] = useState<string>(prefill.from_country ?? '');
  const [visitOn, setVisitOn] = useState<string | null>(null);

  // ── The pin: where the customer is now ─────────────────────────────────────
  const [place, setPlace] = useState<Place | null>(prefill.pin_lat != null && prefill.pin_lng != null ? {
    lat: prefill.pin_lat, lng: prefill.pin_lng, line1: prefill.from_line ?? '', city: prefill.from_city ?? '',
    zip: prefill.from_zip ?? '', country: prefill.from_country ?? '',
  } : null);
  const [locating, setLocating] = useState(false);
  const [placeError, setPlaceError] = useState<string | null>(null);
  const pin = place && pinFits(place, { line1: street, city, country }) ? place : null;
  /** The pin brought over by "Order again", not where the phone is now. */
  const lastPin = useRef(prefill.pin_lat != null ? place : null);
  // Typed while the phone was still looking: what was typed stays.
  const typed = useRef(false);
  typed.current = !!(street.trim() || city.trim());

  async function locate(quiet: boolean) {
    setLocating(true);
    setPlaceError(null);
    try {
      const found = await currentPlace(quiet);
      if (!found || (quiet && typed.current)) return;
      setPlace(found);
      if (found.line1) setStreet(found.line1);
      if (found.city) setCity(found.city);
      if (found.zip) setZip(found.zip);
      if (found.country) setCountry(found.country);
    } catch (error) {
      if (!quiet) {
        setPlaceError(error instanceof NoPlaceError ? error.message
          : "We couldn't get your location. Check that it is turned on, or type the address.");
      }
    } finally {
      setLocating(false);
    }
  }

  // Found by itself where the app may already see the location.
  useEffect(() => { if (!typed.current) void locate(true); }, []); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!prefill.from_phone) {
      SecureStore.getItemAsync('customer_phone').then((v) => { if (v) setPhone((now) => now || v); }).catch(() => {});
    }
    if (!prefill.from_country) {
      getMyTenant()
        .then((t) => (t.currency && COUNTRY_FOR_CURRENCY[t.currency]) || 'PH')
        .catch(() => 'PH')
        .then((c) => setCountry((now) => now || c));
    }
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  // ── Partners for this address ──────────────────────────────────────────────
  const [offers, setOffers] = useState<{ key: string; partners: PackingPartner[] | null; failed?: boolean } | null>(null);
  const [attempt, setAttempt] = useState(0);
  const offersKey = country ? `${country}|${city.trim()}|${attempt}` : '';
  useEffect(() => {
    if (!offersKey) return;
    let stale = false;
    const timer = setTimeout(() => {
      getPackingOffers({ country_code: country, city: city.trim() || undefined })
        .then((partners) => { if (!stale) setOffers({ key: offersKey, partners: partners ?? [] }); })
        .catch(() => { if (!stale) setOffers({ key: offersKey, partners: null, failed: true }); });
    }, 400);
    return () => { stale = true; clearTimeout(timer); };
  }, [offersKey]); // eslint-disable-line react-hooks/exhaustive-deps

  const current = offers?.key === offersKey ? offers : null;
  const partners = current?.partners ?? [];

  const [picked, setPicked] = useState<string | null>(null);
  const [counts, setCounts] = useState<Record<string, number>>({});
  const [extras, setExtras] = useState<Record<string, number>>({});
  const partner = partners.find((p) => partnerKey(p) === picked) ?? (partners.length === 1 ? partners[0] : null);

  // Filled in once, with what is still offered. Prices are today's.
  const refilled = useRef(false);
  useEffect(() => {
    if (!again || refilled.current) return;
    const same = current?.partners?.find((p) => p.carrier_id === again.carrier_id && p.origin_name === again.origin_name);
    if (!same) return;
    refilled.current = true;
    setPicked(partnerKey(same));
    setCounts(Object.fromEntries(same.sizes.filter((z) => again.sizes[z.id]).map((z) => [z.id, again.sizes[z.id]])));
    setExtras(Object.fromEntries(same.extras.filter((e) => again.extras[e.name]).map((e) => [e.id, again.extras[e.name]])));
  }, [current]); // eslint-disable-line react-hooks/exhaustive-deps

  const [method, setMethod] = useState<PaymentMethod>('cash');
  const byCard = !!partner?.card_available && method === 'card';

  const boxes = (partner?.sizes ?? []).filter((z) => counts[z.id] > 0);
  const chosenExtras = (partner?.extras ?? []).filter((e) => extras[e.id] > 0);
  const boxCount = boxes.reduce((sum, z) => sum + counts[z.id], 0);
  const rows = partner ? [
    ...boxes.map((z) => ({ label: `${counts[z.id]} × ${z.name} box`, amount_cents: z.box_cents * counts[z.id] })),
    ...chosenExtras.map((e) => ({ label: `${extras[e.id]} × ${e.name}`, amount_cents: e.unit_cents * extras[e.id] })),
    ...(partner.delivery_fee_cents ? [{ label: 'Packing delivery', amount_cents: partner.delivery_fee_cents }] : []),
  ] : [];
  const total = rows.reduce((sum, r) => sum + r.amount_cents, 0);
  const shippingFrom = boxes.reduce((sum, z) => sum + z.shipping_from_cents * counts[z.id], 0);

  const backAtPickup = partner?.taken_off_shipping ? 0
    : boxes.reduce((sum, z) => sum + (z.refund_cents ?? 0) * counts[z.id], 0);

  // ── Order ──────────────────────────────────────────────────────────────────
  const [sending, setSending] = useState(false);
  const here = useRef(true);
  useEffect(() => { here.current = true; return () => { here.current = false; }; }, []);
  const [notice, setNotice] = useState<string | null>(null);
  const key = useRef(makeIdempotencyKey());
  const sentBody = useRef<string | null>(null);
  const [checkout] = useState(() => startCheckout('packing_order'));
  useEffect(() => checkout.opened(), [checkout]);

  const missing = !name.trim() || phone.trim().length < 7 ? 'Add your name and phone number.'
    : street.trim().length < 5 || city.trim().length < 2 || (!zip.trim() && hasPostalCodes(country))
      ? 'Add your street, city and ZIP.'
    : !partner ? 'Choose a partner.'
    : boxCount === 0 ? 'Add at least one box.'
    : null;

  async function submit() {
    if (!partner || missing) return;
    setSending(true);
    setNotice(null);
    const body = {
      carrier_id: partner.carrier_id,
      origin_name: partner.origin_name,
      currency: partner.currency,
      rate_version: partner.rate_version,
      has_packing: true,
      boxes: boxes.map((z) => ({ size_id: z.id, count: counts[z.id] })),
      extras: chosenExtras.map((e) => ({ id: e.id, qty: extras[e.id] })),
      visit_on: visitOn,
      address: {
        line1: street.trim(), city: city.trim(), province: city.trim(),
        postal_code: zip.trim() || '0000', country_code: country,
        ...(pin ? { pin_lat: pin.lat, pin_lng: pin.lng } : {}),
      },
      customer_name: name.trim(),
      customer_phone: phone.trim(),
      customer_email: auth.email ?? undefined,
      expected_total_cents: total,
      ...(partner.card_available ? { payment_method: method } : {}),
    };
    // The same order again (answer lost) keeps its key.
    const text = JSON.stringify(body);
    if (sentBody.current !== null && sentBody.current !== text) key.current = makeIdempotencyKey();
    sentBody.current = text;
    try {
      const order = await createBoxOrder({ ...body, idempotency_key: key.current });
      checkout.ordered({ currency: partner.currency, totalCents: total });
      // Left while it was being sent: nothing is opened over where the customer is now.
      if (!here.current || navigation.isFocused?.() === false) return;
      if (!order?.id) {
        navigation.replace('BoxOrders');
        return;
      }
      // The order first, so that leaving the bank page lands on it.
      navigation.replace('BoxOrderDetail', { id: order.id });
      const url = byCard ? bankPage(order.packing?.payment) : null;
      const shipmentId = order.packing?.shipment_id;
      if (url && shipmentId) {
        navigation.navigate('PaymentWebView', { checkoutUrl: url, shipmentId, orderId: order.id });
      }
    } catch (error: any) {
      const code = refusalCode(error);
      if (code === 'PRICE_CHANGED' || code === 'PARTNER_UNAVAILABLE') {
        setNotice(code === 'PRICE_CHANGED'
          ? 'Prices have changed. Please check the new total, then order again. Nothing is ordered yet.'
          : "This partner can't take the order now. Please choose again.");
        setAttempt((a) => a + 1);
      } else if (code === 'CARD_NOT_AVAILABLE') {
        setMethod('cash');
        setAttempt((a) => a + 1);
        setNotice('Card is not available right now. Nothing is ordered yet. You can pay in cash.');
      } else {
        setNotice(error?.message ?? "We couldn't place the order. Please try again.");
      }
    } finally {
      setSending(false);
    }
  }

  return (
    <Screen title="Order packing"
      sub={byCard ? 'We bring the packing. You pay for it by card now.'
        : 'We bring the packing. You pay for it in cash when it arrives.'}>
      <Card title="Where to bring it">
        <AddressInput label="Your name" value={name} onChange={setName} />
        <AddressInput label="Your phone" value={phone} onChange={setPhone} keyboardType="phone-pad" />
        {pin ? (
          <View style={s.line}>
            <Text style={[s.text, s.grow]} accessibilityLiveRegion="polite">
              📍 {pin === lastPin.current ? 'Pinned at the address of your last order'
                : 'Pinned where you are now. The driver comes to this pin.'}
            </Text>
            <Pressable onPress={() => setPlace(null)} hitSlop={12} accessibilityRole="button" accessibilityLabel="Remove the pin">
              <Text style={s.link}>Remove</Text>
            </Pressable>
          </View>
        ) : (
          <Button label={locating ? 'Finding where you are…' : 'Use my current location'} secondary
            disabled={locating} onPress={() => locate(false)} />
        )}
        <Notice text={placeError} />
        <AddressInput label="Street address" value={street} onChange={setStreet} />
        <AddressInput label="City" value={city} onChange={setCity} />
        <AddressInput label="ZIP" value={zip} onChange={setZip} />
        <CountryPickerRN value={country} onChange={setCountry} />
        <DayPicker label="Delivery day" value={visitOn} onChange={setVisitOn} asap />
      </Card>

      <Card title="Partner">
        {!current ? <Loading />
          : current.failed ? <Failed message="We couldn't check the partners." onRetry={() => setAttempt((a) => a + 1)} />
          : !partners.length ? <Text style={s.warning}>No partner brings packing to this address yet. Check the city and country.</Text>
          : partners.map((p) => {
            const selected = !!partner && partnerKey(partner) === partnerKey(p);
            const several = partners.filter((x) => x.carrier_id === p.carrier_id).length > 1;
            const packing = p.sizes.length
              ? money(p.delivery_fee_cents + Math.min(...p.sizes.map((z) => z.box_cents)), p.currency) : null;
            const shipping = p.sizes.length
              ? money(Math.min(...p.sizes.map((z) => z.shipping_from_cents)), p.currency) : null;
            const taken = p.taken_off_shipping ? 'Packing is taken off the shipping price'
              : p.sizes.some((z) => (z.refund_cents ?? 0) > 0) ? 'Part of the packing is refunded at pickup'
              : 'Packing is separate from the shipping price';
            const title = several ? `${p.carrier_name} · ${p.origin_name}` : p.carrier_name;
            return (
              <Choice key={partnerKey(p)} selected={selected}
                label={`${title}. Packing from ${packing}. Shipping from ${shipping}. ${taken}`}
                onPress={() => {
                  if (!selected) { setCounts({}); setExtras({}); }
                  setPicked(partnerKey(p));
                }}>
                <Text style={s.cardTitle}>{title}</Text>
                <Text style={s.muted}>Packing from {packing} · Shipping from {shipping}</Text>
                <Text style={s.muted}>{taken}</Text>
              </Choice>
            );
          })}
      </Card>

      {partner && (
        <Card title="Boxes">
          {partner.sizes.map((z) => (
            <Stepper key={z.id} name={`${z.name} box`}
              note={[`${z.dimensions} · up to ${z.max_weight_kg} kg · ${money(z.box_cents, partner.currency)}`,
                !partner.taken_off_shipping && (z.refund_cents ?? 0) > 0
                  ? `${money(z.refund_cents!, partner.currency)} back at pickup` : null,
              ].filter(Boolean).join(' · ')}
              value={counts[z.id] ?? 0} max={(counts[z.id] ?? 0) + MAX_BOXES - boxCount}
              onChange={(v) => setCounts({ ...counts, [z.id]: v })} />
          ))}
          {partner.extras.length > 0 && <Text style={s.cardTitle}>Extras</Text>}
          {partner.extras.map((e) => (
            <Stepper key={e.id} name={e.name}
              note={[e.description, money(e.unit_cents, partner.currency)].filter(Boolean).join(' · ')}
              value={extras[e.id] ?? 0} max={MAX_PER_EXTRA}
              onChange={(v) => setExtras({ ...extras, [e.id]: v })} />
          ))}
        </Card>
      )}

      {partner && boxCount > 0 && (
        <Card title={byCard ? 'Pay now (card)' : 'Pay now (cash on delivery)'}>
          <Rows rows={rows} totalCents={total} totalLabel="Pay now" currency={partner.currency} />
          <View>
            <Text style={s.text}>
              Shipping, paid later: from {money(shippingFrom, partner.currency)}, price held until{' '}
              {dayLabel(addDays(dayKey(new Date()), PRICE_HOLD_DAYS))}
            </Text>
            {partner.taken_off_shipping && <Text style={s.muted}>What you pay for packing is taken off when you ship.</Text>}
            {backAtPickup > 0 && (
              <Text style={s.muted}>
                {money(backAtPickup, partner.currency)} of this comes off what you pay when we collect the boxes.
              </Text>
            )}
          </View>
        </Card>
      )}

      <Notice text={notice} />
      {!!missing && <Text style={s.muted}>{missing}</Text>}
      {boxCount > 0 && (
        <PayChoice cashLabel="Cash on delivery" available={partner?.card_available} value={method}
          onChange={setMethod} total={money(total, partner?.currency ?? '')} />
      )}
      <Button label="Order packing" onPress={submit} disabled={!!missing} busy={sending} />
    </Screen>
  );
}
