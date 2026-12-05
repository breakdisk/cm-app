/**
 * Whole-home move, A4 — the quote, line by line as the server priced it.
 * The plan (one truck per load, or fewer trucks doing two loads) re-prices;
 * nothing here adds anything up for display except the gross figure shown
 * struck through — the total is the server's, and it is shown only when the
 * lines sum to it.
 */
import React, { useEffect, useState } from 'react';
import { ActivityIndicator, ScrollView, StyleSheet, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { COUNTRY_FOR_CURRENCY, distanceLine } from '../../../services/api/move';
import { crewLine, declared, quoteHome, type HomeQuote, type PropertyType } from '../../../services/api/homeMove';
import { getMyTenant } from '../../../services/api/tenant';
import { formatMoney } from '../format';
import { HEADING, M } from '../theme';
import { Ambient, Panel, PrimaryButton, TopBar } from '../ui';
import { setDraft, useHomeDraft } from './homeDraft';
import { apiMessage, h, HC, RadioRow, Section, SplitHeading } from './homeUi';

const TYPE_LABEL: Record<PropertyType, string> = { apartment: 'Apartment', villa: 'Villa', offices: 'Offices' };

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;

export function MoveHomeQuoteScreen({ navigation }: { navigation: any }) {
  const insets = useSafeAreaInsets();
  const d = useHomeDraft();
  const [country, setCountry] = useState<string | null>(null);
  const [quote, setQuote] = useState<HomeQuote | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [pricing, setPricing] = useState(false);

  useEffect(() => {
    getMyTenant()
      .then((t) => setCountry((t.currency && COUNTRY_FOR_CURRENCY[t.currency]) || 'PH'))
      .catch(() => setCountry('PH'));
  }, []);

  useEffect(() => {
    if (!country) return;
    let live = true;
    setPricing(true);
    setError(null);
    quoteHome({
      origin: { ...d.origin, country_code: country },
      destination: { ...d.destination, country_code: country },
      property: d.property,
      items: declared(d.inventory),
      plan: d.plan,
    })
      .then((q) => { if (live) setQuote(q); })
      .catch((e) => { if (live) { setQuote(null); setError(apiMessage(e)); } })
      .finally(() => { if (live) setPricing(false); });
    return () => { live = false; };
    // The inventory cannot change on this screen; the plan can.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [country, d.plan]);

  const reconciles = !!quote && quote.lines.reduce((n, l) => n + l.amount_cents, 0) === quote.total_cents;
  const money = (c: number) => formatMoney(c, quote?.currency);
  const credits = quote ? quote.lines.filter((l) => l.amount_cents < 0) : [];
  const charges = quote ? quote.lines.filter((l) => l.amount_cents >= 0) : [];
  const gross = charges.reduce((n, l) => n + l.amount_cents, 0);

  // The two plans move the same loads; only the truck count differs. The
  // second is offered when there is more than one load to split.
  const loads = quote?.loads ?? 1;
  const tripTrucks = quote ? Math.max(quote.large_estate ? 2 : 1, Math.ceil(loads / 2)) : 1;

  return (
    <View style={h.root}>
      <Ambient />
      <TopBar label="Home move quote" onBack={() => navigation.goBack()} />
      <ScrollView contentContainerStyle={[h.content, { paddingBottom: 24, gap: 0, paddingTop: 8 }]}>
        {pricing && !quote && <ActivityIndicator color={M.accent} style={{ marginTop: 32 }} />}
        {error && <Panel tone="amber"><Text style={h.body}>{error}</Text></Panel>}

        {quote && (
          <>
            <SplitHeading
              light={`${(quote.volume_l / 1000).toFixed(1)} m³ across`}
              bold={`${plural(quote.loads, 'load')}.`}
              size={32}
            />
            <Text style={s.scope}>
              {TYPE_LABEL[d.property.type] ?? d.property.type} · {d.property.size} · {distanceLine(quote.distance_km, quote.distance_basis, quote.drive_minutes)} · {plural(quote.item_count, 'item')} · {quote.weight_kg.toLocaleString()} kg
            </Text>

            <Section>How the trucks run</Section>
            <View style={{ gap: 9, marginTop: 11 }}>
              <RadioRow
                on={d.plan === 'trucks' || quote.loads === 1}
                onPress={() => setDraft({ plan: 'trucks' })}
                label={quote.loads === 1 ? '1 truck, one load' : `${plural(quote.loads, 'truck')}, one load each`}
                note="Everything lands the same day"
              />
              {quote.loads > 1 && (
                <RadioRow
                  on={d.plan === 'trips'}
                  onPress={() => setDraft({ plan: 'trips' })}
                  label={`${plural(tripTrucks, 'truck')}, ${plural(Math.ceil(quote.loads / tripTrucks), 'load')} each`}
                  note="Cheaper on helpers, runs into the evening"
                />
              )}
            </View>
            {quote.large_estate && (
              <Text style={[h.note, { marginTop: 10 }]}>
                A Large Estate: over 75 m³ always runs on at least two trucks, with a multi-truck team.
              </Text>
            )}

            <Section>Crew</Section>
            <View style={s.crewCard}>
              <Text style={s.crewHead}>{plural(quote.helpers, 'helper')} · {quote.helper_hours} hours</Text>
              <View style={{ gap: 8, marginTop: 14 }}>
                <CrewRow label="Trucks" value={`${quote.trucks} × ${quote.truck_name}`} />
                <CrewRow label="Loads" value={`${quote.loads}${quote.trips_per_truck > 1 ? ` · ${quote.trips_per_truck} per truck` : ''}`} />
                <CrewRow label="Team" value={crewLine(quote.trucks, quote.crew_total ?? quote.trucks + quote.helpers)} />
              </View>
            </View>

            <Section>What it costs</Section>
            <View style={{ gap: 13, marginTop: 11 }}>
              {charges.map((l) => (
                <View key={l.key} style={s.feeRow}>
                  <View style={{ flex: 1, minWidth: 0 }}>
                    <Text style={s.feeLabel}>{l.label}</Text>
                    {!!l.note && <Text style={s.feeNote}>{l.note}</Text>}
                  </View>
                  <Text style={s.feeAmount}>{money(l.amount_cents)}</Text>
                </View>
              ))}
            </View>
            {credits.map((l) => (
              <View key={l.key} style={s.credit}>
                <Text style={s.creditNote}>{l.label || 'Survey fee credited back on booking'}</Text>
                <Text style={s.creditAmount}>−{money(Math.abs(l.amount_cents))}</Text>
              </View>
            ))}
            {!reconciles && (
              <Text style={[h.note, { color: M.amberText, marginTop: 12 }]}>These lines don't add up to the total, so no price is shown. Go back and try again.</Text>
            )}
            {quote.survey_required && (
              <Text style={[h.note, { marginTop: 12 }]}>A surveyor checks the inventory before the move. If it differs, the quote is corrected before anything is dispatched.</Text>
            )}
          </>
        )}
      </ScrollView>

      <View style={[s.footer, { marginBottom: insets.bottom + 12 }]}>
        <View style={s.footTop}>
          <View style={s.footLeft}>
            <Text style={s.allIn}>ALL-IN</Text>
            {!!quote && reconciles && credits.length > 0 && (
              <Text style={s.gross} numberOfLines={1}>{formatMoney(gross, quote.currency, { whole: true })}</Text>
            )}
          </View>
          <Text style={s.total} numberOfLines={1} adjustsFontSizeToFit minimumFontScale={0.6}>
            {quote && reconciles ? formatMoney(quote.total_cents, quote.currency, { whole: true }) : '—'}
          </Text>
        </View>
        <PrimaryButton
          label="PICK THE DATES"
          style={{ marginTop: 14 }}
          disabled={!quote || !reconciles || pricing}
          onPress={() => quote && navigation.navigate('MoveHomeSchedule', { quote })}
        />
      </View>
    </View>
  );
}

function CrewRow({ label, value }: { label: string; value: string }) {
  return (
    <View style={s.crewRow}>
      <Text style={s.crewLabel}>{label}</Text>
      <Text style={s.crewValue}>{value}</Text>
    </View>
  );
}

const s = StyleSheet.create({
  scope:       { fontSize: 13, lineHeight: 19.5, color: M.muted, marginTop: 2 },
  crewCard:    { marginTop: 11, borderRadius: 16, padding: 16, borderWidth: 1, borderColor: 'rgba(255,255,255,0.09)', backgroundColor: 'rgba(255,255,255,0.025)' },
  crewHead:    { fontFamily: HEADING, fontWeight: '700', fontSize: 22, lineHeight: 27, color: M.ink },
  crewRow:     { flexDirection: 'row', flexWrap: 'wrap', alignItems: 'baseline', justifyContent: 'space-between', columnGap: 12 },
  crewLabel:   { fontSize: 12, color: 'rgba(242,246,250,0.55)' },
  crewValue:   { fontSize: 12, color: 'rgba(242,246,250,0.8)', fontVariant: ['tabular-nums'], flexShrink: 1, textAlign: 'right' },
  feeRow:      { flexDirection: 'row', alignItems: 'baseline', justifyContent: 'space-between', gap: 12 },
  feeLabel:    { fontSize: 14, color: M.ink },
  feeNote:     { fontSize: 11, lineHeight: 15, color: 'rgba(242,246,250,0.45)', marginTop: 3 },
  feeAmount:   { fontSize: 14, color: M.ink, fontVariant: ['tabular-nums'], flexShrink: 0 },
  credit:      { marginTop: 16, borderRadius: 16, paddingVertical: 14, paddingHorizontal: 15, backgroundColor: 'rgba(45,212,232,0.06)', borderWidth: 1, borderColor: 'rgba(45,212,232,0.24)', flexDirection: 'row', alignItems: 'baseline', justifyContent: 'space-between', gap: 12 },
  creditNote:  { flex: 1, minWidth: 0, fontSize: 12, lineHeight: 18, color: '#7de3f2' },
  creditAmount:{ fontSize: 14, color: HC.cyan, fontVariant: ['tabular-nums'], flexShrink: 0 },
  footer:      { marginHorizontal: 14, borderRadius: 24, padding: 16, backgroundColor: 'rgba(14,18,24,0.92)', borderWidth: 1, borderColor: 'rgba(255,255,255,0.12)' },
  footTop:     { flexDirection: 'row', alignItems: 'flex-end', justifyContent: 'space-between', gap: 12 },
  footLeft:    { flexDirection: 'row', alignItems: 'baseline', gap: 9, flexShrink: 0 },
  allIn:       { fontSize: 10, letterSpacing: 2, color: 'rgba(242,246,250,0.42)' },
  gross:       { fontSize: 13, color: 'rgba(242,246,250,0.36)', textDecorationLine: 'line-through', fontVariant: ['tabular-nums'] },
  total:       { flex: 1, minWidth: 0, textAlign: 'right', fontFamily: HEADING, fontWeight: '700', fontSize: 36, lineHeight: 42, color: M.ink },
});
