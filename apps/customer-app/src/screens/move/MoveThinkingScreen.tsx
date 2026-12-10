/**
 * Move app — Thinking. The agent's steps, revealed in sequence, then the plan.
 *
 * The first step waits on the server's reading of the prompt (a booking, a
 * whole-home move, or a question about the running job), with the on-device
 * parse as the fallback. A question goes to Support instead of a plan.
 *
 * Step four is "priced it off the rate card". The handoff is explicit: do not
 * reintroduce the spot-market auction copy — there is no auction.
 */
import React, { useEffect, useMemo, useRef, useState } from 'react';
import { Animated, Easing, StyleSheet, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { classifyIntent, describeParse, parsePrompt } from './parsePrompt';
import { classifyPrompt, route as routePrompt, type Classification, type Routed } from '../../services/api/classify';
import { isHomeMove, readChips, readHome, sizeFromRead, SIZES_BY_TYPE, type HomeRead } from '../../services/api/homeMove';
import { resetDraft, emptyDraft } from './home/homeDraft';
import { describeParcel, parcelKind, parcelPrefill, stillNeeded, type ParcelKind } from './parcelIntent';
import { describeParty, describePhotoKind, routePhoto, takePhoto } from './photoIntent';
import { readShipmentPhoto, type PhotoReading } from '../../services/api/photoRead';

const SERVICE_LINE: Record<ParcelKind, string> = {
  parcel: 'Parcel courier, door to door — no vehicle to hire',
  document: 'Documents courier, door to door',
  balikbayan: 'Balikbayan box — sea or air freight to the Philippines',
};

/** The design's floor for trusting the server's reading of a home sentence. */
const HOME_CONFIDENCE = 0.6;

/** What a home sentence stated: the server's reading when it is confident,
 *  else the on-device one. Only stated fields — never a guess. */
function homeRead(ai: Classification | null, prompt: string): { read: HomeRead; confident: boolean } {
  const p = ai?.extracted.property;
  if (ai && ai.intent === 'home_move' && ai.confidence >= HOME_CONFIDENCE && p) {
    const read: HomeRead = {};
    if (p.property_type) read.property_type = p.property_type;
    if (p.bedrooms != null) read.bedrooms = p.bedrooms;
    if (p.desks != null) read.desks = p.desks;
    if (p.pickup_floor != null) read.pickup_floor = p.pickup_floor;
    if (p.pickup_has_lift != null) read.pickup_has_lift = p.pickup_has_lift;
    return { read, confident: true };
  }
  return { read: readHome(prompt), confident: false };
}
import { HEADING, M } from './theme';
import { Ambient } from './ui';

const STEP_MS = 640;
const LAND_MS = 700;

function StepRow({ title, meta, done, active, visible }: { title: string; meta: string; done: boolean; active: boolean; visible: boolean }) {
  const anim = useRef(new Animated.Value(0)).current;
  useEffect(() => {
    Animated.timing(anim, {
      toValue: visible ? 1 : 0,
      duration: 500,
      easing: Easing.bezier(0.16, 1, 0.3, 1),
      useNativeDriver: true,
    }).start();
  }, [anim, visible]);

  return (
    <Animated.View
      style={[
        s.row,
        {
          opacity: anim.interpolate({ inputRange: [0, 1], outputRange: [0.3, 1] }),
          transform: [{ translateY: anim.interpolate({ inputRange: [0, 1], outputRange: [8, 0] }) }],
        },
      ]}
    >
      <View style={[s.mark, done && s.markDone, active && s.markActive]}>
        {done && <Ionicons name="checkmark" size={12} color={M.accentInk} />}
      </View>
      <View style={{ flex: 1 }}>
        <Text style={s.title}>{title}</Text>
        <Text style={s.meta}>{meta}</Text>
      </View>
    </Animated.View>
  );
}

export function MoveThinkingScreen(props: { navigation: any; route: any }) {
  return props.route.params?.mode === 'photo' ? <PhotoThinking {...props} /> : <PromptThinking {...props} />;
}

/**
 * A photo from the prompt box: the AI layer reads the kind, the pieces and
 * both parties off it. When it cannot (down, no signal, a blurry shot) the
 * steps say so and the booking form opens empty — the photo is the shortcut,
 * never the only way in.
 */
function PhotoThinking({ navigation, route }: { navigation: any; route: any }) {
  const insets = useSafeAreaInsets();
  const note: string = route.params?.prompt ?? '';
  const photoUri: string = route.params?.photoUri ?? '';
  const photo = useRef(takePhoto()).current;
  // undefined while reading; null when it could not be read.
  const [reading, setReading] = useState<PhotoReading | null | undefined>(undefined);

  useEffect(() => {
    let live = true;
    if (!photo) { setReading(null); return; }
    readShipmentPhoto(photo.base64, photo.mediaType, note).then((o) => { if (live) setReading(o.reading); });
    return () => { live = false; };
  }, [photo, note]);

  const readable = reading && reading.kind !== 'unclear' ? reading : null;
  const steps = useMemo(() => reading === undefined ? [
    { title: 'Reading the photo', meta: 'The kind of shipment, the pieces, the label' },
    { title: 'Finding the sender', meta: 'From the label or note' },
    { title: 'Finding the receiver', meta: 'From the label or note' },
    { title: 'Ready for your check', meta: 'Nothing is booked until you confirm' },
  ] : readable ? [
    { title: 'Read the photo', meta: describePhotoKind(readable) },
    { title: 'Found the sender', meta: describeParty(readable.sender) },
    { title: 'Found the receiver', meta: describeParty(readable.receiver) },
    { title: 'Ready for your check', meta: 'Check the names and numbers. Nothing is booked until you confirm' },
  ] : [
    { title: "Couldn't read the photo", meta: reading ? 'No shipment could be made out in it' : 'The reader is not answering right now' },
    { title: 'Opening the form', meta: 'You fill in the details — nothing is guessed' },
  ], [reading, readable]);

  const [step, setStep] = useState(0);
  useEffect(() => {
    if (step === 0 && reading === undefined) return;
    if (step < steps.length) {
      const t = setTimeout(() => setStep((n) => n + 1), STEP_MS);
      return () => clearTimeout(t);
    }
    const t = setTimeout(() => {
      const next = routePhoto(reading ?? null, note);
      if (next.to === 'plan') {
        navigation.replace('MovePlan', { parsed: next.parsed });
      } else {
        navigation.replace('Booking', {
          prefill: next.prefill, fromMove: true,
          photo: { uri: photoUri, status: next.read ? 'read' : 'unread' },
        });
      }
    }, LAND_MS);
    return () => clearTimeout(t);
  }, [step, steps.length, reading, note, photoUri, navigation]);

  return (
    <View style={[s.root, { paddingTop: insets.top + 16, paddingBottom: insets.bottom + 40 }]}>
      <Ambient />
      <View style={s.working}>
        <View style={s.spinner} />
        <Text style={s.workingText}>Working</Text>
      </View>
      <View style={s.list}>
        {steps.map((st, i) => (
          <StepRow key={st.title} title={st.title} meta={st.meta} done={i < step} active={i === step} visible={i <= step} />
        ))}
      </View>
    </View>
  );
}

function PromptThinking({ navigation, route }: { navigation: any; route: any }) {
  const insets = useSafeAreaInsets();
  const prompt: string = route.params?.prompt ?? '';
  const mode: 'prompt' | 'voice' = route.params?.mode === 'voice' ? 'voice' : 'prompt';
  const hasActiveJob = !!route.params?.hasActiveJob;
  const regex = useMemo(() => parsePrompt(prompt), [prompt]);
  // Offline, the handoff's home rules come first: a whole home is never
  // priced as a single load.
  const offline = useMemo(
    () => (isHomeMove(prompt) ? 'home_move' : classifyIntent(prompt, hasActiveJob)),
    [prompt, hasActiveJob],
  );

  const [routed, setRouted] = useState<Routed | null>(null);
  const [ai, setAi] = useState<Classification | null>(null);
  useEffect(() => {
    let live = true;
    classifyPrompt(prompt, hasActiveJob).then((answer) => {
      if (!live) return;
      setAi(answer);
      setRouted(routePrompt(answer, regex, offline, mode));
    });
    return () => { live = false; };
  }, [prompt, hasActiveJob, regex, mode, offline]);

  const home = useMemo(() => {
    if (routed?.intent !== 'home_move') return null;
    const { read, confident } = homeRead(ai, prompt);
    const type = read.property_type ?? null;
    const size = type ? sizeFromRead(type, SIZES_BY_TYPE[type], read) : null;
    return { read, confident, type, size };
  }, [routed, ai, prompt]);

  // A question about the running job: the answer is in Support, not a plan.
  useEffect(() => {
    if (routed?.intent === 'support') navigation.replace('Support', { initialMessage: prompt });
  }, [routed, navigation, prompt]);

  // The server reads items and the route but not a weight; a stated weight
  // comes from the on-device reading either way.
  const parsed = useMemo(() => {
    const base = routed?.parsed ?? regex;
    return base.weightKg === undefined && regex.weightKg !== undefined ? { ...base, weightKg: regex.weightKg } : base;
  }, [routed, regex]);

  // A parcel, documents or a balikbayan box: the parcel booking, not a
  // vehicle. Decided on-device, so it holds with the AI layer down, and it
  // shows while the server is still answering instead of a vehicle plan.
  const parcel = useMemo(() => {
    if ((routed?.intent ?? offline) !== 'book') return null;
    const kind = parcelKind(prompt, parsed.items.map((i) => i.name), parsed.weightKg);
    return kind ? parcelPrefill(kind, parsed) : null;
  }, [routed, offline, prompt, parsed]);

  const steps = useMemo(() => parcel ? [
    { title: 'Read your message', meta: describeParcel(parcel) },
    { title: 'Picked the service', meta: SERVICE_LINE[parcel.kind] },
    { title: 'Checked what is missing', meta: `Still needed: ${stillNeeded(parcel).join(', ')}` },
    { title: 'Ready for your check', meta: 'You fill in the rest next. Nothing is booked until you confirm' },
  ] : home ? [
    { title: 'Read your message', meta: 'Whole-home relocation — not a single load' },
    { title: 'Matched the property', meta: readChips(home.read, home.size).join(' · ') || 'Property type still needed' },
    { title: 'Loaded the room list', meta: 'Rooms with a preset inventory each' },
    { title: 'Sized the fleet class', meta: 'Box trucks · trucks and trips, not a choice of vehicle' },
    {
      title: home.type === 'apartment' && home.size && SIZES_BY_TYPE.apartment.indexOf(home.size) < 2 ? 'Self-declared inventory' : 'Flagged an attended survey',
      meta: home.type === 'apartment' && home.size && SIZES_BY_TYPE.apartment.indexOf(home.size) < 2
        ? 'Below two bedrooms you list it yourself'
        : 'A surveyor checks the inventory before the move',
    },
  ] : [
    { title: 'Parsed your request', meta: describeParse(parsed) },
    {
      title: 'Matched item profiles',
      meta: parsed.items.map((i) => (i.qty > 1 ? `${i.qty} ${i.name}` : i.name)).join(', ') || 'Add the items on the next screen',
    },
    { title: 'Sized the vehicle', meta: 'From the weight and size of the load' },
    { title: 'Priced it off the rate card', meta: 'Base + per km + per kg, on billable weight' },
    { title: 'Ready for your check', meta: 'Nothing is booked until you lock it in' },
  ], [parsed, home, parcel]);

  const [step, setStep] = useState(0);
  useEffect(() => {
    // The first step is the reading itself: it holds until the server has
    // answered or the fallback has taken over.
    if (step === 0 && !routed) return;
    if (routed?.intent === 'support') return;
    if (step < steps.length) {
      const t = setTimeout(() => setStep((n) => n + 1), STEP_MS);
      return () => clearTimeout(t);
    }
    const t = setTimeout(() => {
      if (parcel) {
        navigation.replace('Booking', { prefill: parcel, fromMove: true });
      } else if (home) {
        // Type and size both read, confidently: straight to the rooms.
        // Anything less: the property step, with what was read filled in.
        const base = emptyDraft().property;
        resetDraft({
          property: {
            ...base,
            ...(home.type ? { type: home.type } : {}),
            ...(home.size ? { size: home.size } : {}),
            ...(home.read.pickup_floor != null ? { pickup_floor: home.read.pickup_floor } : {}),
            ...(home.read.pickup_has_lift != null ? { pickup_has_lift: home.read.pickup_has_lift } : {}),
          },
          origin: { line1: parsed.from, city: '' },
          destination: { line1: parsed.to, city: '' },
          read: { sentence: prompt, chips: readChips(home.read, home.size), confident: home.confident },
          intake: routed?.intake ? { ...routed.intake, extracted: { ...routed.intake.extracted, property: home.read } } : undefined,
        });
        navigation.replace(home.confident && home.type && home.size ? 'MoveHomeRooms' : 'MoveHomeSet');
      } else {
        navigation.replace('MovePlan', { parsed, intake: routed?.intake, intent: routed?.intent });
      }
    }, LAND_MS);
    return () => clearTimeout(t);
  }, [step, steps.length, navigation, parsed, routed, home, prompt, parcel]);

  return (
    <View style={[s.root, { paddingTop: insets.top + 16, paddingBottom: insets.bottom + 40 }]}>
      <Ambient />
      <View style={s.working}>
        <View style={s.spinner} />
        <Text style={s.workingText}>Working</Text>
      </View>
      <View style={s.list}>
        {steps.map((st, i) => (
          <StepRow key={st.title} title={st.title} meta={st.meta} done={i < step} active={i === step} visible={i <= step} />
        ))}
      </View>
    </View>
  );
}

const s = StyleSheet.create({
  root:        { flex: 1, backgroundColor: M.ground, paddingHorizontal: 20 },
  working:     { flexDirection: 'row', alignItems: 'center', gap: 10 },
  spinner:     { width: 16, height: 16, borderRadius: 8, borderWidth: 1.5, borderColor: 'rgba(0,229,255,0.3)', borderTopColor: M.accent },
  workingText: { fontSize: 11, letterSpacing: 2.2, textTransform: 'uppercase', color: M.label },
  list:        { flex: 1, justifyContent: 'center' },
  row:         { flexDirection: 'row', gap: 15, paddingBottom: 22 },
  mark:        { width: 20, height: 20, marginTop: 2, borderRadius: 10, borderWidth: 1, borderColor: M.hairlineStrong, alignItems: 'center', justifyContent: 'center' },
  markActive:  { borderColor: M.accent },
  markDone:    { backgroundColor: M.accent, borderColor: M.accent },
  title:       { fontFamily: HEADING, fontWeight: '700', fontSize: 19, lineHeight: 23, color: M.ink },
  meta:        { fontSize: 12, lineHeight: 18, color: M.faint, marginTop: 3 },
});
