/**
 * The prompt box, opened up: tapping the camera or the mic grows the composer
 * into a full-height conversation with the agent.
 *
 *   Voice — the words appear as they are spoken; "Done" sends them to the AI
 *           layer to read.
 *   Photo — the photo shows as the customer's message while it is read.
 *
 * Either way the agent answers with the details a shipment needs to arrive —
 * sender and receiver (name, address, city, country, zip), pieces, weight and
 * size — on an editable card. Nothing is booked here: "Fill the form" opens
 * the booking with exactly what the customer confirmed.
 *
 * Without the AI (down, refused, no signal) nothing is lost: a spoken request
 * goes the old way through the planner, and a photo opens an empty card.
 */
import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  Animated, BackHandler, Easing, Image, Pressable, ScrollView, StyleSheet, Text, TextInput, View,
  type TextInputProps,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { keyboardOpen, useKeyboardHeight } from '../../hooks/useKeyboardHeight';
import { readShipmentMessage, readShipmentPhoto, type PhotoReading } from '../../services/api/photoRead';
import { transcriptText } from './voice';
import { useVoiceCapture } from './useVoiceCapture';
import { routePhoto, type PhotoHandoff } from './photoIntent';
import {
  detailsFromReading, isMissing, missingLine, spokenGoesToCard, toPrefill,
  type DetailField, type PartyDetails, type ShipmentDetails,
} from './intakeDetails';
import { KIND_LABEL } from './parcelIntent';
import { HEADING, HEADING_LIGHT, M } from './theme';
import { PrimaryButton, Stepper } from './ui';

export type IntakeStart = { mode: 'voice' } | { mode: 'photo'; photo: PhotoHandoff };

type Phase = 'listening' | 'reading' | 'review';

const EASE = Easing.bezier(0.16, 1, 0.3, 1);

export function AgentIntakePanel({ start, note, hasActiveJob, navigation, onClose }: {
  start: IntakeStart;
  /** Whatever was already typed in the prompt box. */
  note: string;
  hasActiveJob: boolean;
  navigation: any;
  /** `sent`: the request went on to the form or the planner, so the prompt box is cleared. */
  onClose: (sent: boolean) => void;
}) {
  const insets = useSafeAreaInsets();
  const keyboard = useKeyboardHeight();
  const isVoice = start.mode === 'voice';
  const photo = start.mode === 'photo' ? start.photo : null;

  const [phase, setPhase] = useState<Phase>(isVoice ? 'listening' : 'reading');
  const voice = useVoiceCapture(isVoice && phase === 'listening');
  const heard = transcriptText(voice.said);
  const [spoken, setSpoken] = useState('');
  const [reading, setReading] = useState<PhotoReading | null>(null);
  // Why the read failed, said in the agent's line so a tester can report it.
  const [failure, setFailure] = useState<string | null>(null);
  const [details, setDetails] = useState<ShipmentDetails | null>(null);

  // Grows out of the composer: up from the bottom, settling with the
  // platform's spring-out curve.
  const grow = useRef(new Animated.Value(0)).current;
  useEffect(() => {
    Animated.timing(grow, { toValue: 1, duration: 420, easing: EASE, useNativeDriver: true }).start();
  }, [grow]);
  function close() {
    voice.stop();
    Animated.timing(grow, { toValue: 0, duration: 260, easing: EASE, useNativeDriver: true }).start(() => onClose(false));
  }
  useEffect(() => {
    const sub = BackHandler.addEventListener('hardwareBackPress', () => { close(); return true; });
    return () => sub.remove();
  }); // re-bound each render so it closes over the latest state

  // A photo is read the moment the panel opens.
  useEffect(() => {
    if (!photo) return;
    let live = true;
    readShipmentPhoto(photo.base64, photo.mediaType, note).then(({ reading: r, failure: why }) => {
      if (!live) return;
      setFailure(why);
      if (r && r.kind === 'load') {
        // Furniture or a pallet: a vehicle, not a courier. The planner sizes it.
        const next = routePhoto(r, note);
        if (next.to === 'plan') { onClose(true); navigation.navigate('MovePlan', { parsed: next.parsed }); return; }
      }
      setReading(r);
      setDetails(detailsFromReading(r, note));
      setPhase('review');
    });
    return () => { live = false; };
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  async function readSpoken() {
    const text = [note.trim(), heard.trim()].filter(Boolean).join(' ');
    if (!text) return;
    voice.stop();
    setSpoken(text);
    setPhase('reading');
    const { reading: r } = await readShipmentMessage(text);
    if (!spokenGoesToCard(r)) {
      // Not a parcel — furniture, a whole home, a question about a delivery —
      // or the AI is not answering: the planner reads it, as before.
      onClose(true);
      navigation.navigate('MoveThinking', { prompt: text, mode: 'voice', hasActiveJob });
      return;
    }
    setReading(r);
    setDetails(detailsFromReading(r, text));
    setPhase('review');
  }

  function confirm() {
    if (!details) return;
    onClose(true);
    navigation.navigate('Booking', {
      prefill: toPrefill(details),
      fromMove: true,
      confirmed: true,
      ...(photo ? { photo: { uri: photo.uri, status: reading && reading.kind !== 'unclear' ? 'read' : 'unread' } } : {}),
    });
  }

  // While listening, the newest words stay in view. Once the card arrives,
  // it opens with the agent's reply (and the photo's foot) still on screen,
  // not scrolled past them to the last field.
  const scroll = useRef<ScrollView>(null);
  const agentY = useRef(0);
  useEffect(() => {
    if (phase === 'review') {
      const t = setTimeout(() => scroll.current?.scrollTo({ y: Math.max(0, agentY.current - 120), animated: true }), 60);
      return () => clearTimeout(t);
    }
    scroll.current?.scrollToEnd({ animated: true });
  }, [phase, heard]);

  const agentLine = phase === 'listening'
    ? (voice.error ?? (voice.listening ? 'Listening. Say who it is from, who it goes to, and what you are sending.' : 'Tap the mic to talk.'))
    : phase === 'reading'
      ? (photo ? 'Reading the photo: the label, the addresses, the pieces.' : 'Reading what you said.')
      : reading && reading.kind !== 'unclear'
        ? 'Here is what I got. Check it and fix anything — then I fill in the booking form.'
        : photo
          ? (reading
            ? "I couldn't make out a shipment in that photo. Fill in the details and I'll take it from there."
            : `I couldn't read the photo: ${failure ?? 'no answer'}. Fill in the details and I'll take it from there.`)
          : 'Fill in the details below.';

  const kb = keyboardOpen(keyboard);

  return (
    <Animated.View
      style={[
        StyleSheet.absoluteFill,
        s.root,
        { opacity: grow, transform: [{ translateY: grow.interpolate({ inputRange: [0, 1], outputRange: [260, 0] }) }] },
      ]}
    >
      <View style={[s.sheet, { marginTop: insets.top + 8, paddingBottom: kb ? keyboard : insets.bottom + keyboard }]}>
        <View style={s.head}>
          <View style={s.agentMark}><View style={s.agentDot} /></View>
          <Text style={s.kicker}>{isVoice ? 'Talk it through' : 'From your photo'}</Text>
          <Pressable onPress={close} hitSlop={8} accessibilityRole="button" accessibilityLabel="Close" style={({ pressed }) => [s.close, pressed && s.pressed]}>
            <Ionicons name="close" size={20} color="rgba(242,246,250,0.8)" />
          </Pressable>
        </View>

        <ScrollView
          ref={scroll}
          style={{ flex: 1 }}
          contentContainerStyle={{ paddingHorizontal: 16, paddingBottom: 20 }}
          keyboardShouldPersistTaps="handled"
        >
          {/* The customer's side: the photo, or the words as they come. */}
          {photo ? (
            <View style={s.userPhotoWrap}>
              <Image source={{ uri: photo.uri }} style={s.userPhoto} resizeMode="cover" accessibilityLabel="Your photo" />
              {!!note.trim() && <Text style={s.userNote}>{note.trim()}</Text>}
            </View>
          ) : (
            <View style={s.userBubble}>
              <Text style={s.userText}>
                {phase === 'listening'
                  ? (heard ? <>{voice.said.committed}{voice.said.committed && voice.said.interim ? ' ' : ''}<Text style={s.interim}>{voice.said.interim}</Text></> : <Text style={s.placeholder}>Say what you are sending…</Text>)
                  : spoken}
              </Text>
            </View>
          )}

          <View style={s.agentRow} onLayout={(e) => { agentY.current = e.nativeEvent.layout.y; }}>
            <View style={s.agentAvatar}><Ionicons name="sparkles" size={13} color={M.accent} /></View>
            <View style={{ flex: 1 }}>
              <Text style={[s.agentText, phase === 'listening' && voice.error ? { color: M.amberText } : null]}>{agentLine}</Text>
              {phase === 'reading' && <ReadingDots />}
            </View>
          </View>

          {phase === 'review' && details && (
            <DetailsCard details={details} onChange={setDetails} />
          )}
        </ScrollView>

        {!kb && (
          <View style={s.footer}>
            {phase === 'listening' && (
              <View style={s.footerRow}>
                <Pressable
                  onPress={voice.listening ? voice.stop : voice.begin}
                  accessibilityRole="button"
                  accessibilityLabel={voice.listening ? 'Stop listening' : 'Start listening'}
                  style={({ pressed }) => [s.micBig, voice.listening && s.micLive, pressed && s.pressed]}
                >
                  <Ionicons name={voice.listening ? 'stop' : 'mic'} size={24} color={voice.listening ? M.accentInk : M.accent} />
                </Pressable>
                <View style={{ flex: 1 }}>
                  <Text style={s.timer}>{voice.listening ? `${voice.secondsLeft}s left` : heard ? 'Paused' : ''}</Text>
                  <PrimaryButton label="DONE — READ IT" onPress={readSpoken} disabled={!heard.trim()} />
                </View>
              </View>
            )}
            {phase === 'review' && details && (
              <>
                <Text style={s.missing}>{missingLine(details)}</Text>
                <PrimaryButton label="LOOKS RIGHT — FILL THE FORM" onPress={confirm} />
              </>
            )}
          </View>
        )}
      </View>
    </Animated.View>
  );
}

function ReadingDots() {
  const a = useRef(new Animated.Value(0)).current;
  useEffect(() => {
    const loop = Animated.loop(Animated.timing(a, { toValue: 1, duration: 1100, easing: Easing.linear, useNativeDriver: true }));
    loop.start();
    return () => loop.stop();
  }, [a]);
  return (
    <View style={s.dots}>
      {[0, 1, 2].map((i) => (
        <Animated.View
          key={i}
          style={[s.dot, { opacity: a.interpolate({ inputRange: [0, (i + 0.5) / 3, 1], outputRange: [0.25, 1, 0.25] }) }]}
        />
      ))}
    </View>
  );
}

/** The details, editable in place. A blank needed field is marked, not blocked. */
function DetailsCard({ details, onChange }: { details: ShipmentDetails; onChange: (d: ShipmentDetails) => void }) {
  const setParty = (side: 'sender' | 'receiver', key: keyof PartyDetails, value: string) =>
    onChange({ ...details, [side]: { ...details[side], [key]: value } });
  const set = (key: 'weightKg' | 'length' | 'width' | 'height', value: string) => onChange({ ...details, [key]: value });
  const miss = (f: DetailField) => isMissing(details, f);

  const party = (side: 'sender' | 'receiver', title: string) => {
    const p = details[side];
    return (
      <View style={s.section}>
        <Text style={s.sectionTitle}>{title}</Text>
        <CardField label="Name" value={p.name} onChangeText={(v) => setParty(side, 'name', v)} missing={miss(`${side}.name`)} autoCapitalize="words" />
        <CardField label="Address" value={p.address} onChangeText={(v) => setParty(side, 'address', v)} missing={miss(`${side}.address`)} />
        <View style={s.pair}>
          <CardField label="City" value={p.city} onChangeText={(v) => setParty(side, 'city', v)} missing={miss(`${side}.city`)} style={{ flex: 1.4 }} autoCapitalize="words" />
          <CardField label="Zip code" value={p.zip} onChangeText={(v) => setParty(side, 'zip', v)} missing={miss(`${side}.zip`)} style={{ flex: 1 }} autoCapitalize="characters" />
        </View>
        <View style={s.pair}>
          <CardField
            label="Country"
            value={p.country}
            onChangeText={(v) => setParty(side, 'country', v.replace(/[^A-Za-z]/g, '').slice(0, 2).toUpperCase())}
            missing={miss(`${side}.country`)}
            placeholder="PH"
            autoCapitalize="characters"
            maxLength={2}
            style={{ flex: 1 }}
            accessibilityHint="Two-letter country code, like PH or AE"
          />
          <CardField label="Phone" value={p.phone} onChangeText={(v) => setParty(side, 'phone', v)} keyboardType="phone-pad" style={{ flex: 1.4 }} />
        </View>
      </View>
    );
  };

  return (
    <View style={s.card}>
      <View style={s.cardTop}>
        <Text style={s.cardKind}>{KIND_LABEL[details.kind]}</Text>
        {!!details.description && <Text style={s.cardDesc} numberOfLines={2}>{details.description}</Text>}
      </View>
      {party('sender', 'Sender')}
      {party('receiver', 'Receiver')}
      <View style={s.section}>
        <Text style={s.sectionTitle}>Shipment</Text>
        <View style={s.piecesRow}>
          <Text style={s.piecesLabel}>Number of pieces</Text>
          <Stepper value={details.pieces} min={1} max={20} label="pieces" onChange={(n) => onChange({ ...details, pieces: n })} />
        </View>
        <CardField label="Weight (kg)" value={details.weightKg} onChangeText={(v) => set('weightKg', v)} missing={miss('weightKg')} keyboardType="decimal-pad" />
        <Text style={[s.fieldLabel, miss('dimensions') && s.fieldLabelMissing]}>
          Dimensions (cm){miss('dimensions') ? ' · needed' : ''}
        </Text>
        <View style={s.pair}>
          <CardField bare placeholder="L" value={details.length} onChangeText={(v) => set('length', v)} keyboardType="decimal-pad" missing={!details.length} accessibilityLabel="Length in centimetres" style={{ flex: 1 }} />
          <CardField bare placeholder="W" value={details.width} onChangeText={(v) => set('width', v)} keyboardType="decimal-pad" missing={!details.width} accessibilityLabel="Width in centimetres" style={{ flex: 1 }} />
          <CardField bare placeholder="H" value={details.height} onChangeText={(v) => set('height', v)} keyboardType="decimal-pad" missing={!details.height} accessibilityLabel="Height in centimetres" style={{ flex: 1 }} />
        </View>
      </View>
    </View>
  );
}

function CardField({ label, missing, bare, style, ...input }: TextInputProps & { label?: string; missing?: boolean; bare?: boolean; style?: any }) {
  return (
    <View style={[{ marginTop: bare ? 0 : 10 }, style]}>
      {!bare && (
        <Text style={[s.fieldLabel, missing && s.fieldLabelMissing]}>
          {label}{missing ? ' · needed' : ''}
        </Text>
      )}
      <TextInput
        placeholderTextColor={M.faint}
        accessibilityLabel={input.accessibilityLabel ?? label}
        style={[s.field, missing && s.fieldMissing]}
        {...input}
      />
    </View>
  );
}

const s = StyleSheet.create({
  root:          { backgroundColor: 'rgba(5,8,16,0.72)', zIndex: 20, elevation: 20 },
  sheet:         { flex: 1, marginHorizontal: 10, borderTopLeftRadius: 28, borderTopRightRadius: 28, backgroundColor: '#0B0F16', borderWidth: 1, borderBottomWidth: 0, borderColor: 'rgba(255,255,255,0.12)', overflow: 'hidden' },
  head:          { flexDirection: 'row', alignItems: 'center', gap: 10, paddingHorizontal: 16, paddingTop: 14, paddingBottom: 10 },
  agentMark:     { width: 22, height: 22, borderRadius: 11, borderWidth: 1, borderColor: 'rgba(0,229,255,0.5)', alignItems: 'center', justifyContent: 'center' },
  agentDot:      { width: 8, height: 8, borderRadius: 4, backgroundColor: M.accent },
  kicker:        { flex: 1, fontFamily: HEADING, fontSize: 12, letterSpacing: 1.8, textTransform: 'uppercase', color: M.label },
  close:         { width: 40, height: 40, borderRadius: 12, alignItems: 'center', justifyContent: 'center', borderWidth: 1, borderColor: M.hairlineStrong },
  pressed:       { transform: [{ scale: 0.94 }] },
  userBubble:    { alignSelf: 'flex-end', maxWidth: '92%', marginTop: 8, paddingHorizontal: 16, paddingVertical: 14, borderRadius: 22, borderBottomRightRadius: 6, backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder },
  userText:      { fontFamily: HEADING_LIGHT, fontSize: 24, lineHeight: 30, color: M.ink },
  interim:       { color: 'rgba(242,246,250,0.55)' },
  placeholder:   { color: M.faint },
  userPhotoWrap: { alignSelf: 'flex-end', width: '82%', marginTop: 8, borderRadius: 22, borderBottomRightRadius: 6, overflow: 'hidden', backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder },
  userPhoto:     { width: '100%', aspectRatio: 4 / 3 },
  userNote:      { paddingHorizontal: 14, paddingVertical: 10, fontSize: 14, lineHeight: 20, color: M.ink },
  agentRow:      { flexDirection: 'row', gap: 10, marginTop: 18 },
  agentAvatar:   { width: 26, height: 26, borderRadius: 13, alignItems: 'center', justifyContent: 'center', backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder, marginTop: 1 },
  agentText:     { fontSize: 15, lineHeight: 22, color: M.ink },
  dots:          { flexDirection: 'row', gap: 6, marginTop: 10 },
  dot:           { width: 7, height: 7, borderRadius: 4, backgroundColor: M.accent },
  card:          { marginTop: 16, borderRadius: 22, padding: 14, backgroundColor: M.panel, borderWidth: 1, borderColor: M.hairlineStrong },
  cardTop:       { paddingBottom: 4 },
  cardKind:      { fontFamily: HEADING, fontWeight: '700', fontSize: 20, color: M.ink },
  cardDesc:      { fontSize: 13, lineHeight: 19, color: M.muted, marginTop: 2 },
  section:       { marginTop: 14, paddingTop: 12, borderTopWidth: 1, borderTopColor: M.hairline },
  sectionTitle:  { fontFamily: HEADING, fontSize: 11, letterSpacing: 1.6, textTransform: 'uppercase', color: M.label },
  pair:          { flexDirection: 'row', gap: 8 },
  fieldLabel:    { fontSize: 11, color: M.faint, marginBottom: 5, marginTop: 10 },
  fieldLabelMissing: { color: M.amberText },
  field:         { minHeight: 46, borderRadius: 12, paddingHorizontal: 12, paddingVertical: 9, fontSize: 15, color: M.ink, backgroundColor: 'rgba(255,255,255,0.05)', borderWidth: 1, borderColor: M.hairlineStrong },
  fieldMissing:  { borderColor: M.amberBorder, backgroundColor: M.amberTint },
  piecesRow:     { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', marginTop: 10 },
  piecesLabel:   { fontSize: 14, color: M.ink },
  footer:        { paddingHorizontal: 16, paddingTop: 10, paddingBottom: 14, borderTopWidth: 1, borderTopColor: M.hairline },
  footerRow:     { flexDirection: 'row', alignItems: 'flex-end', gap: 12 },
  micBig:        { width: 60, height: 60, borderRadius: 18, alignItems: 'center', justifyContent: 'center', backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder },
  micLive:       { backgroundColor: M.accent, borderColor: M.accent, shadowColor: M.accent, shadowOpacity: 0.6, shadowRadius: 14, elevation: 8 },
  timer:         { fontSize: 11, letterSpacing: 1.6, textTransform: 'uppercase', color: M.label, marginBottom: 8, minHeight: 14 },
  missing:       { fontSize: 12, lineHeight: 17, color: M.muted, marginBottom: 10 },
});
