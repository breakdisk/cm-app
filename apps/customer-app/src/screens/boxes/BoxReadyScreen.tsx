/** "My box is ready": which boxes, where to, the price now, card or cash at pickup. */
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Pressable, ScrollView, Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useNetInfo } from '@react-native-community/netinfo';
import AddressInput from '../booking/AddressInput';
import { DayPicker } from '../booking/DayPicker';
import { PassportCard } from '../booking/PassportCard';
import { PointsToggle } from '../booking/PointsToggle';
import { usePassport } from '../booking/usePassport';
import { usePoints } from '../../hooks/usePoints';
import { AwbQRCode } from '../../components/AwbQRCode';
import { DeliveryPinCard } from '../../components/DeliveryPinCard';
import {
  getBoxOrder, priceReady, refusalCode, sendReady,
  type BoxOrder, type BoxOrderBox, type PaymentMethod, type ReadyPrice, type ReadyPriceRequest,
} from '../../services/api/boxOrders';
import { changedPrice, money } from '../../services/api/price';
import { lookupByCity, type AddressCode } from '../../services/api/addresses';
import { hasPostalCodes } from '../move/intakeDetails';
import { makeIdempotencyKey } from '../../utils/idempotency';
import { declaredValueCents } from '../../utils/validation';
import { dayKey, formatDay } from '../../utils/localDate';
import { PayChoice, bankPage, isWaiting } from './PayChoice';
import { Button, Card, Choice, Failed, Line, Loading, Notice, Rows, Screen, s } from './ui';

const REFUSALS: Record<string, string> = {
  PARTNER_UNAVAILABLE: "This partner can't take the shipment now. Please contact the company.",
  BOX_ALREADY_SENT: 'That box has already been sent. The list below is up to date.',
  NOT_READY: 'Your packing has not been delivered yet. Try again once you have it.',
};

interface Fields { line1: string; city: string; postal_code: string; province: string }

const complete = (a: Fields, country: string) =>
  a.line1.trim().length >= 5 && a.city.trim().length >= 2 && (!!a.postal_code.trim() || !hasPostalCodes(country));

const address = (a: Fields, country_code: string) => ({
  line1: a.line1.trim(), city: a.city.trim(), province: a.province.trim() || a.city.trim(),
  postal_code: a.postal_code.trim() || '0000', country_code,
});

export function BoxReadyScreen({ route }: { route?: any }) {
  const navigation = useNavigation<any>();
  const id: string = route?.params?.id;

  const [order, setOrder] = useState<BoxOrder | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  /** Boxes the customer has unticked; every other open box goes. */
  const [kept, setKept] = useState<Record<string, boolean>>({});
  const [weights, setWeights] = useState<Record<string, string>>({});
  const [freight, setFreight] = useState<'sea' | 'air'>('sea');
  const [day, setDay] = useState(() => dayKey(new Date()));
  const [pickup, setPickup] = useState<Fields | null>(null);
  const [name, setName] = useState('');
  const [phone, setPhone] = useState('');
  const [to, setTo] = useState<Fields>({ line1: '', city: '', postal_code: '', province: '' });
  const [cities, setCities] = useState<AddressCode[]>([]);
  const [contents, setContents] = useState('');
  const [declared, setDeclared] = useState('');
  const { isConnected } = useNetInfo();
  // The sender's passport, as for any box going abroad. Nothing is queued here.
  const passport = usePassport(true, !!isConnected);
  const passportOnRecord = passport.held || passport.accepted;
  const [redeemPoints, setRedeemPoints] = useState(false);
  const { points, reload: reloadPoints } = usePoints(navigation);

  const load = useCallback(() => {
    setLoadFailed(false);
    getBoxOrder(id).then(setOrder).catch(() => setLoadFailed(true));
  }, [id]);
  useEffect(load, [load]);

  const cityTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => { if (cityTimer.current) clearTimeout(cityTimer.current); }, []);
  function onCity(city: string) {
    setTo((now) => ({ ...now, city, province: '' }));
    if (cityTimer.current) clearTimeout(cityTimer.current);
    if (city.length < 2) { setCities([]); return; }
    cityTimer.current = setTimeout(async () => setCities((await lookupByCity('PH', city)) ?? []), 400);
  }

  const open: BoxOrderBox[] = order?.boxes.filter((b) => !b.shipment_id) ?? [];
  const chosen = open.filter((b) => !kept[b.id]);
  const grams = chosen.map((b) => Math.round(parseFloat((weights[b.id] ?? '').replace(',', '.')) * 1000));
  const country = order?.address.country_code ?? '';
  const from: Fields | null = order ? pickup ?? {
    line1: order.address.line1, city: order.address.city,
    postal_code: order.address.postal_code, province: order.address.province,
  } : null;
  const value = declaredValueCents(declared);

  // As in the booking: points pay towards a peso price only.
  const canRedeem = !!isConnected && !!points?.enabled && points.balance >= 100 && order?.currency === 'PHP';

  // ── The price now ──────────────────────────────────────────────────────────
  const request: Omit<ReadyPriceRequest, 'idempotency_key'> | null =
    order && from && chosen.length && grams.every((g) => g > 0) && complete(to, 'PH') && complete(from, country)
      ? {
          box_ids: chosen.map((b) => b.id),
          freight_mode: freight,
          visit_on: day,
          ...(pickup ? { pickup_address: address(pickup, country) } : {}),
          destination: address(to, 'PH'),
          weights_grams: grams,
          redeem_points: redeemPoints && canRedeem,
          ...(value !== null ? { declared_value_cents: value } : {}),
        }
      : null;
  const priceKey = request ? JSON.stringify(request) : '';
  const [quote, setQuote] = useState<{ key: string; price?: ReadyPrice; error?: string } | null>(null);
  const [attempt, setAttempt] = useState(0);
  const idempotency = useRef(makeIdempotencyKey());
  useEffect(() => {
    if (!priceKey) return;
    let stale = false;
    const timer = setTimeout(() => {
      priceReady(id, { ...JSON.parse(priceKey), idempotency_key: idempotency.current })
        .then((price) => { if (!stale) setQuote({ key: priceKey, price }); })
        .catch((error: any) => {
          if (stale) return;
          const code = refusalCode(error);
          setQuote({ key: priceKey, error: (code && REFUSALS[code]) || error?.message || "We couldn't check the price." });
          if (code === 'BOX_ALREADY_SENT' || code === 'NOT_READY') load();
        });
    }, 400);
    return () => { stale = true; clearTimeout(timer); };
  }, [priceKey, attempt, id, load]);
  const current = priceKey && quote?.key === priceKey ? quote : null;
  const price = current?.price ?? null;
  const [method, setMethod] = useState<PaymentMethod>('cash');
  const byCard = !!price?.card_available && method === 'card';

  // ── Confirm ────────────────────────────────────────────────────────────────
  const [sending, setSending] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const sentBody = useRef<string | null>(null);
  const [done, setDone] = useState<{ boxes: BoxOrderBox[]; total: string; byCard: boolean } | null>(null);

  const missing = !order?.can_ready ? 'This order has no box to send now.'
    : !chosen.length ? 'Choose at least one box.'
    : !grams.every((g) => g > 0) ? 'Enter the weight of every box.'
    : !from || !complete(from, country) ? 'Complete the pickup address.'
    : !name.trim() || phone.trim().length < 7 ? "Enter the receiver's name and phone number."
    : !complete(to, 'PH') ? "Complete the receiver's address."
    : value === null ? 'Enter the declared value in pesos, for example 15000.'
    : !passportOnRecord ? (isConnected ? 'Add your passport to confirm.' : 'Connect to the internet to send your passport.')
    : null;

  async function confirm() {
    if (!request || !price || missing) return;
    setSending(true);
    setNotice(null);
    const body = {
      ...request,
      recipient_name: name.trim(),
      recipient_phone: phone.trim(),
      description: contents.trim() || 'Balikbayan Box',
      expected_fee_cents: price.amount_cents,
      ...(price.card_available ? { payment_method: method } : {}),
    };
    // The same booking again (answer lost) keeps its key.
    const text = JSON.stringify(body);
    if (sentBody.current !== null && sentBody.current !== text) idempotency.current = makeIdempotencyKey();
    sentBody.current = text;
    try {
      await sendReady(id, { ...body, idempotency_key: idempotency.current });
      reloadPoints();
      const sent = await getBoxOrder(id).catch(() => null);
      const booked = sent?.boxes.filter((b) => body.box_ids.includes(b.id)) ?? [];
      if (byCard) {
        const due = booked.find((b) => b.shipment_id && isWaiting(b.payment) && bankPage(b.payment));
        if (due) {
          navigation.replace('PaymentWebView', {
            checkoutUrl: bankPage(due.payment), shipmentId: due.shipment_id, orderId: id,
          });
          return;
        }
        // Not known to be paid: the order says where it stands.
        if (!booked.some((b) => b.payment?.status === 'paid')) {
          navigation.goBack();
          return;
        }
      }
      setDone({ boxes: booked, total: money(price.amount_cents, price.currency), byCard });
    } catch (error: any) {
      const code = refusalCode(error);
      if (code === 'CARD_NOT_AVAILABLE') {
        setMethod('cash');
        setQuote(null);
        setAttempt((a) => a + 1);
        setNotice('Card is not available right now. Nothing is booked yet. You can pay in cash.');
      } else if (code === 'PRICE_CHANGED') {
        const now = changedPrice(error);
        if (now) {
          setQuote({ key: priceKey, price: { ...price, ...now } });
          setNotice(`The price changed from ${money(price.amount_cents, price.currency)} to ${money(now.amount_cents, now.currency)}. Nothing is booked yet. Confirm again to accept it.`);
        } else {
          setQuote(null);
          setAttempt((a) => a + 1);
          setNotice('The price changed. Please check it below. Nothing is booked yet.');
        }
      } else {
        setNotice((code && REFUSALS[code]) || error?.message || "We couldn't book the pickup. Please try again.");
        if (code === 'BOX_ALREADY_SENT' || code === 'NOT_READY') load();
      }
    } finally {
      setSending(false);
    }
  }

  if (done) {
    return (
      <Screen title="Booking Confirmed!" sub="Your Balikbayan Box has been registered.">
        {done.boxes.map((b) => b.tracking_number && (
          <Card key={b.id} title="Tracking Number">
            <Text style={s.total}>{b.tracking_number}</Text>
            <AwbQRCode awb={b.tracking_number} size={200} accent="#A855F7" />
            {!!b.shipment_id && <DeliveryPinCard shipmentId={b.shipment_id} recipientPhone={phone} autoIssue />}
            <Button label="Track Pickup" secondary onPress={() => navigation.navigate('Collection', {
              awb: b.tracking_number, shipmentId: b.shipment_id ?? undefined, type: 'international',
            })} />
          </Card>
        ))}
        <Card>
          <Line label="Pickup day" value={formatDay(day)} />
          <Line total label={done.byCard ? 'Paid by card' : 'Pay cash at pickup'} value={done.total} />
        </Card>
        <Button label="Back to my box order" onPress={() => navigation.goBack()} />
      </Screen>
    );
  }

  if (!order || !from) {
    return (
      <Screen title="My box is ready">
        {loadFailed ? <Failed message="We couldn't load this order." onRetry={load} /> : <Loading />}
      </Screen>
    );
  }

  return (
    <Screen title="My box is ready" sub={order.carrier_name}>
      <Card title="Which boxes">
        {open.map((b) => {
          const n = order.boxes.indexOf(b) + 1;
          const selected = !kept[b.id];
          return (
            <View key={b.id}>
              <Choice role="checkbox" selected={selected} label={`Box ${n}, ${b.size_name}`}
                onPress={() => setKept({ ...kept, [b.id]: selected })}>
                <Text style={s.text}>Box {n} · {b.size_name}</Text>
              </Choice>
              {selected && (
                <AddressInput label={`Box ${n} weight (kg)`} placeholder="e.g. 20.5" keyboardType="decimal-pad"
                  value={weights[b.id] ?? ''} onChange={(v) => setWeights({ ...weights, [b.id]: v })} />
              )}
            </View>
          );
        })}
        <View style={s.wrapRow} accessibilityRole="radiogroup">
          {(['sea', 'air'] as const).map((mode) => (
            <Choice key={mode} selected={freight === mode} label={mode === 'sea' ? 'Sea freight' : 'Air freight'}
              onPress={() => setFreight(mode)}>
              <Text style={s.text}>{mode === 'sea' ? 'Sea freight' : 'Air freight'}</Text>
            </Choice>
          ))}
        </View>
      </Card>

      <Card title="Pickup">
        <DayPicker label="Pickup day" value={day} onChange={(v) => v && setDay(v)} />
        {pickup ? (
          <>
            <AddressInput label="Pickup street" value={pickup.line1} onChange={(line1) => setPickup({ ...pickup, line1 })} />
            <AddressInput label="Pickup city" value={pickup.city} onChange={(city) => setPickup({ ...pickup, city, province: '' })} />
            <AddressInput label="Pickup ZIP" value={pickup.postal_code} onChange={(postal_code) => setPickup({ ...pickup, postal_code })} />
          </>
        ) : (
          <>
            <Text style={s.muted}>{[from.line1, from.city, from.postal_code].filter(Boolean).join(', ')}</Text>
            <Button label="Change pickup address" secondary onPress={() => setPickup(from)} />
          </>
        )}
      </Card>

      <Card title="Receiver in the Philippines">
        <AddressInput label="Receiver's full name" value={name} onChange={setName} />
        <AddressInput label="Receiver's phone number" value={phone} onChange={setPhone} keyboardType="phone-pad" />
        <AddressInput label="Receiver's street address" value={to.line1} onChange={(line1) => setTo({ ...to, line1 })} />
        <AddressInput label="Receiver's city" value={to.city} onChange={onCity} />
        {cities.length > 0 && (
          <ScrollView horizontal showsHorizontalScrollIndicator={false} keyboardShouldPersistTaps="handled">
            {cities.map((c) => (
              <Pressable key={`${c.postal_code}-${c.city}`} accessibilityRole="button" style={[s.choice, { marginRight: 8 }]}
                onPress={() => {
                  setTo({ ...to, city: c.city, postal_code: c.postal_code, province: c.state_province ?? '' });
                  setCities([]);
                }}>
                <Text style={s.text}>{c.city} {c.postal_code}</Text>
              </Pressable>
            ))}
          </ScrollView>
        )}
        <AddressInput label="Receiver's ZIP" value={to.postal_code} onChange={(postal_code) => setTo({ ...to, postal_code })} keyboardType="numeric" />
        <AddressInput label="Receiver's province (optional)" value={to.province} onChange={(province) => setTo({ ...to, province })} />
        <AddressInput label="Contents" placeholder="e.g. Clothes, canned goods" value={contents} onChange={setContents} />
        <AddressInput label="Declared Value (PHP) — for Customs" placeholder="e.g. 15000" keyboardType="decimal-pad"
          value={declared} onChange={setDeclared} />
      </Card>

      <Card title="Your Passport">
        {passportOnRecord
          ? <Text style={s.text}>Passport on file</Text>
          : <PassportCard passport={passport} isConnected={!!isConnected} queues={false} />}
      </Card>

      <Card title="Price">
        {canRedeem && <PointsToggle balance={points!.balance} value={redeemPoints} onChange={setRedeemPoints} />}
        {!priceKey ? <Text style={s.muted}>Add the box weights and the receiver's address to see the price.</Text>
          : !current ? <Loading />
          : !price ? <Failed message={current.error!} onRetry={() => { setQuote(null); setAttempt((a) => a + 1); }} />
          : (
            <>
              <Rows currency={price.currency} totalCents={price.amount_cents} totalLabel="Total" rows={[
                ...price.rows,
                { label: 'Tier discount', amount_cents: -price.tier_discount_cents },
                { label: 'Points discount', amount_cents: -price.points_discount_cents },
              ]} />
              {!price.price_held && <Text style={s.warning}>The earlier price hold has ended. This is the current price.</Text>}
              <Text style={s.muted}>{byCard ? 'Pay by card now.' : 'Pay cash at pickup.'}</Text>
            </>
          )}
      </Card>

      <Notice text={notice} />
      {!!missing && <Text style={s.muted}>{missing}</Text>}
      {!!price && (
        <PayChoice cashLabel="Cash at pickup" available={price.card_available} value={method}
          onChange={setMethod} total={money(price.amount_cents, price.currency)} />
      )}
      <Button label={price ? `Confirm · ${money(price.amount_cents, price.currency)}` : 'Confirm'}
        onPress={confirm} disabled={!!missing || !price} busy={sending} />
    </Screen>
  );
}
