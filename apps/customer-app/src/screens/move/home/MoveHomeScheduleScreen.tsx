/**
 * Whole-home move, A5 — the survey and the move day. The survey must land at
 * least two days before the move so the inventory can be corrected before
 * dispatch; moving the survey later re-resolves the move to the first legal
 * day rather than trusting the earlier pick. The server holds the same rule.
 *
 * Windows fill as verified teams are booked: a full one is greyed out, and
 * when every window shown is full the next open one is named. The lead is
 * named once one takes the job, and runs both the survey and the move.
 *
 * A window whose teams are nearly all booked is in high demand: it shows its
 * multiplier and the total with it, and the server holds the booking to what
 * was shown. A fully booked date can be queued for on the priority waitlist;
 * a window held off it arrives here as `waitlist`, chosen and counting down.
 */
import React, { useEffect, useState } from 'react';
import { ActivityIndicator, Alert, ScrollView, StyleSheet, Text, View } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useSelector } from 'react-redux';
import type { RootState } from '../../../store';
import {
  bookHome, crewLine, firstOpenSurvey, fullDates, getSlots, holdLeft, joinWaitlist, moveOk, slotDay, slotHours, surgedTotal,
  surgeFromError, surgeLabel, validMovePick, NO_SURGE_BPS, type HomeQuote, type HomeSlots,
} from '../../../services/api/homeMove';
import { formatMoney } from '../format';
import { HEADING, M } from '../theme';
import { Ambient, Field, Panel, PrimaryButton, TopBar } from '../ui';
import { resetDraft, useHomeDraft } from './homeDraft';
import { apiMessage, h, HC, makeKey, RadioRow, Section } from './homeUi';

export function MoveHomeScheduleScreen({ navigation, route }: { navigation: any; route: any }) {
  const insets = useSafeAreaInsets();
  const d = useHomeDraft();
  const quote: HomeQuote = route.params?.quote;
  const waitlist: { id: string; move_at: string; hold_expires_at: string } | undefined = route.params?.waitlist;
  const auth = useSelector((s: RootState) => s.auth);
  const [joining, setJoining] = useState(false);
  const [, tick] = useState(0);
  // A held window counts down.
  useEffect(() => {
    if (!waitlist) return;
    const t = setInterval(() => tick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [waitlist]);
  const [slots, setSlots] = useState<HomeSlots | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [surveyPick, setSurveyPick] = useState(0);
  const [movePick, setMovePick] = useState(0);
  const [phone, setPhone] = useState(auth.phone ?? '');
  const [booking, setBooking] = useState(false);
  // One key per booking attempt on this screen, so a retry is not a second move.
  const [key] = useState(makeKey);

  const loadSlots = React.useCallback(() => {
    getSlots({ large_estate: quote?.large_estate, international: quote?.international, waitlist_id: waitlist?.id })
      .then((s) => {
        setSlots(s);
        setSurveyPick(firstOpenSurvey(s));
        // The held window is the move day.
        if (waitlist) {
          const i = s.move.findIndex((m) => m.starts_at === waitlist.move_at);
          if (i >= 0) setMovePick(i);
        }
      })
      .catch((e) => setError(apiMessage(e)));
  }, [quote?.large_estate, quote?.international, waitlist]);
  useEffect(() => { loadSlots(); }, [loadSlots]);

  const required = quote?.survey_required ?? false;
  const move = slots ? validMovePick(slots, surveyPick, movePick, required) : 0;
  const survey = slots && required ? slots.survey[surveyPick] ?? null : null;
  const moveSlot = slots?.move[move];
  const surge = moveSlot?.surge_bps ?? NO_SURGE_BPS;
  const total = quote ? surgedTotal(quote, surge) : 0;
  const held = waitlist ? holdLeft(waitlist.hold_expires_at) : null;
  const queueable = slots ? fullDates(slots) : [];

  async function queueFor(date: string) {
    if (!quote) return;
    setJoining(true);
    try {
      await joinWaitlist(quote.quote_token, date);
      Alert.alert(
        "You're on the waitlist",
        `We'll push you the moment a team opens on ${slotDay(`${date}T12:00:00Z`, 0)}. You'll have 5 minutes to book it.`,
        [{ text: 'OK', onPress: () => navigation.popToTop() }],
      );
    } catch (e) {
      const msg = apiMessage(e);
      Alert.alert(/OPEN_WINDOW/.test(msg) ? 'A window just opened' : "Couldn't join", /OPEN_WINDOW/.test(msg) ? 'That date has an open window now — pick it above.' : msg);
      if (/OPEN_WINDOW/.test(msg)) loadSlots();
    } finally {
      setJoining(false);
    }
  }

  async function book() {
    if (!slots || !quote) return;
    setBooking(true);
    try {
      const res = await bookHome({
        quote_token: quote.quote_token,
        survey_at: survey?.starts_at ?? null,
        move_at: slots.move[move].starts_at,
        accepted_surge_bps: surge,
        waitlist_id: waitlist?.id,
        contact_name: auth.name ?? undefined,
        contact_phone: phone.trim() || undefined,
        intake: d.intake,
        idempotency_key: key,
      });
      const awb = res.shipment.awb ?? res.shipment.tracking_number ?? '';
      resetDraft();
      if (res.checkout_url) {
        navigation.navigate('PaymentWebView', { checkoutUrl: res.checkout_url, shipmentId: res.shipment.id });
      } else {
        navigation.replace('MoveHomeBooked', {
          awb, id: res.shipment.id, surveyAt: res.home.survey_at ?? null, moveAt: res.home.move_at,
          offset: slots.utc_offset_minutes,
        });
      }
    } catch (e) {
      const msg = apiMessage(e);
      if (/SLOT_FULL/.test(msg)) {
        Alert.alert('That window just filled', 'Every verified moving team is booked for it now. Pick another — the next open one is highlighted.');
        loadSlots();
      } else if (surgeFromError(msg) != null) {
        Alert.alert('Demand went up', `That window is now ${surgeLabel(surgeFromError(msg)) ?? 'in high demand'}. Here is the new price — book again if it suits you.`);
        loadSlots();
      } else if (/HOLD_LAPSED/.test(msg)) {
        Alert.alert('The hold ended', 'That window went to the next in line. Pick an open one, or rejoin the waitlist.');
        navigation.setParams({ waitlist: undefined });
        loadSlots();
      } else if (/expired|price the move again/i.test(msg)) {
        Alert.alert('The quote expired', 'Prices hold for 30 minutes. Here it is again.', [{ text: 'OK', onPress: () => navigation.goBack() }]);
      } else {
        Alert.alert("Couldn't book", msg);
      }
    } finally {
      setBooking(false);
    }
  }

  return (
    <View style={h.root}>
      <Ambient />
      <TopBar label="Dates and crew" onBack={() => navigation.goBack()} />
      <ScrollView contentContainerStyle={[h.content, { paddingBottom: 24 }]} keyboardShouldPersistTaps="handled">
        {error && <Panel tone="amber"><Text style={h.body}>{error}</Text></Panel>}
        {!slots && !error && <ActivityIndicator color={M.accent} style={{ marginTop: 32 }} />}

        {slots && (
          <>
            {waitlist && (
              <Panel tone={held ? 'accent' : 'amber'}>
                <Text style={[h.note, { letterSpacing: 1.4 }]}>{held ? `HELD FOR YOU · ${held}` : 'THE HOLD HAS ENDED'}</Text>
                <Text style={[h.body, { marginTop: 4 }]}>
                  {held
                    ? `A team opened up on ${slotDay(waitlist.move_at, slots.utc_offset_minutes)}. Book before the hold ends and it's yours.`
                    : 'The window has gone to the next in line.'}
                </Text>
              </Panel>
            )}
            <View style={s.crew}>
              <View style={s.crewRow}>
                <View style={s.crewBadge}><Ionicons name="people-outline" size={20} color={HC.cyan} /></View>
                <View style={{ flex: 1, minWidth: 0 }}>
                  <Text style={s.crewTitle}>Your crew lead</Text>
                  <Text style={s.crewMeta}>{crewLine(quote.trucks, quote.crew_total ?? quote.trucks + quote.helpers)}</Text>
                </View>
              </View>
              <Text style={s.crewNote}>
                {required
                  ? 'Your crew lead surveys the property and leads the crew on move day. One name, one company, both visits — named before the survey.'
                  : 'Your crew lead runs the move. No survey at this property size, so the first visit is the move itself.'}
              </Text>
            </View>

            {required && (
              <>
                <Section>Survey visit</Section>
                <View style={s.list}>
                  {slots.survey.slice(0, 12).map((sl, i) => (
                    <RadioRow
                      key={sl.starts_at}
                      on={i === surveyPick}
                      disabled={sl.open === false}
                      label={slotDay(sl.starts_at, slots.utc_offset_minutes)}
                      right={sl.open === false ? 'Fully booked' : slotHours(sl, slots.utc_offset_minutes)}
                      onPress={() => { setSurveyPick(i); setMovePick(validMovePick(slots, i, movePick, required)); }}
                    />
                  ))}
                </View>
                {typeof quote.survey_cents === 'number' && quote.survey_cents > 0 && (
                  <Text style={s.fine}>
                    {formatMoney(quote.survey_cents, quote.currency, { whole: true })} is taken when you confirm this appointment and credited back on the move invoice.
                  </Text>
                )}
              </>
            )}

            <Section>Move day</Section>
            <View style={s.list}>
              {slots.move.slice(0, 16).map((sl, i) => {
                const ok = moveOk(sl, survey, required, slots);
                const full = sl.open === false;
                const surgeText = surgeLabel(sl.surge_bps);
                const arrives = `Crew arrives ${slotHours(sl, slots.utc_offset_minutes).split(' – ')[0]}`;
                const right = full
                  ? 'Fully booked'
                  : required && survey && !ok
                    ? 'Too soon after the survey'
                    : surgeText ?? arrives;
                return (
                  <RadioRow
                    key={sl.starts_at}
                    on={i === move}
                    disabled={!ok || (!!waitlist && !!held && sl.starts_at !== waitlist.move_at)}
                    label={slotDay(sl.starts_at, slots.utc_offset_minutes)}
                    right={right}
                    note={!full && ok && surgeText ? arrives : undefined}
                    onPress={() => setMovePick(i)}
                  />
                );
              })}
            </View>
            {required && (
              <Text style={s.fine}>
                The survey has to sit at least two clear days before move day, so the inventory and the crew size can be corrected before dispatch.
              </Text>
            )}
            {slots.move.slice(0, 16).every((m) => m.open === false) ? (
              <Panel tone="amber">
                <Text style={h.body}>
                  All our verified moving teams are fully booked for these dates.
                  {slots.next_open_move ? ` The next available slot is ${slotDay(slots.next_open_move, slots.utc_offset_minutes)}.` : ' Check back soon — teams open new days every week.'}
                </Text>
              </Panel>
            ) : null}

            {queueable.length > 0 && !waitlist && (
              <>
                <Section>Priority waitlist</Section>
                <Panel>
                  <Text style={h.body}>Want a fully booked day? Queue for it — first come, first served. When a team opens we push you, and it's held for you for 5 minutes.</Text>
                  <View style={[s.list, { marginTop: 10 }]}>
                    {queueable.slice(0, 8).map((day) => (
                      <RadioRow key={day} on={false} disabled={joining} label={slotDay(`${day}T12:00:00Z`, 0)} right="Join the waitlist" onPress={() => queueFor(day)} />
                    ))}
                  </View>
                </Panel>
              </>
            )}

            <Section>Contact</Section>
            <Panel>
              <Field label="Phone for the crew" value={phone} onChangeText={setPhone} keyboardType="phone-pad" placeholder="+63 917 555 0123" />
            </Panel>

            <Panel tone="accent">
              <View style={h.row}>
                <Text style={h.rowLabel}>Total</Text>
                <Text style={[h.rowLabel, { fontWeight: '700' }]}>{formatMoney(total, quote.currency, { whole: true })}</Text>
              </View>
              {surge > NO_SURGE_BPS && (
                <Text style={[h.note, { marginTop: 6, color: M.amberText }]}>
                  {surgeLabel(surge)}: {formatMoney(total - quote.total_cents, quote.currency, { whole: true })} added for this window. It all goes to your crew.
                </Text>
              )}
              <Text style={[h.note, { marginTop: 6 }]}>Paid now, online. Cancelling follows the policy shown before you pay.</Text>
            </Panel>
          </>
        )}
      </ScrollView>
      <View style={[h.footer, { paddingBottom: insets.bottom + 12 }]}>
        <PrimaryButton label="CONFIRM THE BOOKING →" loading={booking} disabled={!slots || phone.trim().length < 7 || (!!waitlist && !held && slots.move[move]?.starts_at === waitlist.move_at)} onPress={book} />
      </View>
    </View>
  );
}

const s = StyleSheet.create({
  list:      { gap: 8 },
  fine:      { fontSize: 11, lineHeight: 17, color: 'rgba(242,246,250,0.42)', marginTop: 11 },
  crew:      { borderRadius: 20, padding: 18, borderWidth: 1, borderColor: 'rgba(255,255,255,0.1)', backgroundColor: 'rgba(255,255,255,0.03)' },
  crewRow:   { flexDirection: 'row', alignItems: 'center', gap: 13 },
  crewBadge: { width: 44, height: 44, borderRadius: 14, alignItems: 'center', justifyContent: 'center', backgroundColor: 'rgba(45,212,232,0.14)', borderWidth: 1, borderColor: 'rgba(45,212,232,0.3)' },
  crewTitle: { fontFamily: HEADING, fontWeight: '700', fontSize: 19, lineHeight: 22, color: M.ink },
  crewMeta:  { fontSize: 12, color: 'rgba(242,246,250,0.5)', marginTop: 3 },
  crewNote:  { fontSize: 12, lineHeight: 18.6, color: 'rgba(242,246,250,0.55)', marginTop: 13 },
});
