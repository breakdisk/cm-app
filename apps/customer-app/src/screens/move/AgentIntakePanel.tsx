/**
 * The prompt box, opened up: tapping the camera or the mic starts a live chat
 * with the agent.
 *
 *   The customer answers by voice, by typing or with a photo, as often as
 *   needed. Each answer is read by the AI layer and merged into one summary
 *   card; the agent says what it understood and asks for what is missing.
 *
 * Nothing is booked here: "Yes, this is correct" opens the booking with
 * exactly what the customer confirmed.
 *
 * Without the AI (down, refused, no signal) nothing is lost: what was said or
 * typed stays in the chat, can be sent again, and the card can be filled by
 * hand. Furniture, whole homes and questions still go to the planner.
 */
import React, { useEffect, useRef, useState } from 'react';
import {
  Animated, BackHandler, Easing, Image, Pressable, ScrollView, StyleSheet, Text, TextInput, View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useSelector } from 'react-redux';
import { Ionicons } from '@expo/vector-icons';
import type { RootState } from '../../store';
import { keyboardOpen, useKeyboardHeight } from '../../hooks/useKeyboardHeight';
import { readShipmentMessage, readShipmentPhoto, type PhotoReading } from '../../services/api/photoRead';
import { speechAvailable, transcriptText } from './voice';
import { useVoiceCapture } from './useVoiceCapture';
import { VOICE_LANGUAGES, type VoiceLanguage } from './voiceLanguage';
import { routePhoto, type PhotoHandoff } from './photoIntent';
import { choosePhoto } from './photoPick';
import {
  detailsFromReading, mergeReading, missingDetails, spokenGoesToCard, toPrefill, withProfile,
  type DetailField, type SenderProfile, type ShipmentDetails,
} from './intakeDetails';
import { missingQuestion, readContext, replyText } from './intakeChat';
import { IntakeCard } from './IntakeCard';
import { HEADING, M } from './theme';

export type IntakeStart = { mode: 'voice' } | { mode: 'photo'; photo: PhotoHandoff };

type Action = 'retry' | 'byhand' | 'planner' | 'anyway';

interface PhotoJob {
  photo: PhotoHandoff;
  note: string;
}

interface Msg {
  id: number;
  who: 'agent' | 'you' | 'card';
  text?: string;
  photo?: string;
  warn?: boolean;
  actions?: Action[];
  /** The photo a "Try again" reads again. */
  job?: PhotoJob;
}

const ACTION_LABEL: Record<Action, string> = {
  retry: 'Try again',
  byhand: 'Fill in by hand',
  planner: 'Use the planner',
  anyway: 'Finish in the form',
};

const EASE = Easing.bezier(0.16, 1, 0.3, 1);
/** The longest message the reader accepts. */
const MAX_TEXT = 2000;

const join = (...parts: string[]) => parts.map((p) => p.trim()).filter(Boolean).join(' ');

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
  const [canSpeak] = useState(speechAvailable);

  const name = useSelector((s: RootState) => s.auth?.name);
  const phone = useSelector((s: RootState) => s.auth?.phone);
  const saved = useSelector((s: RootState) => s.addresses?.list?.find((a) => a.isPrimary));
  const profile: SenderProfile = {
    name, phone, address: saved?.street, city: saved?.city, zip: saved?.postalCode, country: saved?.country,
  };

  const nextId = useRef(1);
  const msg = (m: Omit<Msg, 'id'>): Msg => ({ id: nextId.current++, ...m });
  const [msgs, setMsgs] = useState<Msg[]>(() => [
    start.mode === 'photo'
      ? msg({ who: 'you', photo: start.photo.uri, text: note.trim() || undefined })
      : msg({ who: 'agent', text: 'Tell me who it is from, who it goes to, and what you are sending.' }),
  ]);
  const push = (...m: Msg[]) => setMsgs((all) => [...all, ...m]);
  /** Buttons that no longer apply once the chat has moved on. */
  const retire = (gone: Action[], keepPhotoRetry = true) =>
    setMsgs((all) => all.map((m) => (m.actions && !(keepPhotoRetry && m.job)
      ? { ...m, actions: m.actions.filter((a) => !gone.includes(a)) }
      : m)));

  // The card is read and merged from async work, so the ref is the truth.
  const [details, setDetails] = useState<ShipmentDetails | null>(null);
  const detailsRef = useRef<ShipmentDetails | null>(null);
  const keep = (d: ShipmentDetails) => { detailsRef.current = d; setDetails(d); };
  const [editing, setEditing] = useState(false);

  const [reading, setReading] = useState<'photo' | 'text' | null>(null);
  const busy = useRef(false);
  const begin = (what: 'photo' | 'text') => { busy.current = true; setReading(what); };
  const end = () => { busy.current = false; setReading(null); };

  const asked = useRef<DetailField[]>([]);
  /** Said or typed, not yet read: it goes out again with the next message. */
  const unread = useRef('');
  const photoShown = useRef<{ uri: string; status: 'read' | 'unread' } | null>(null);

  const [typed, setTyped] = useState(isVoice ? note.trim() : '');
  const [micOn, setMicOn] = useState(isVoice);
  const voice = useVoiceCapture(micOn);
  const heard = micOn ? transcriptText(voice.said) : '';

  const alive = useRef(true);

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

  function toPlanner(text: string) {
    onClose(true);
    navigation.navigate('MoveThinking', { prompt: text, mode: isVoice ? 'voice' : 'prompt', hasActiveJob });
  }

  /** Put a reading into the card, then say what it gave and ask for the rest. */
  function apply(r: PhotoReading, said: string, sent: ShipmentDetails | null, unclearPhoto = false) {
    const prev = detailsRef.current;
    const next = prev ? mergeReading(prev, r, said, sent) : withProfile(detailsFromReading(r, said), profile);
    keep(next);
    let reply = replyText(prev, next);
    if (unclearPhoto) {
      reply = missingQuestion(next);
      reply = { ...reply, text: `I couldn't make out a shipment in that photo. ${reply.text}` };
    }
    asked.current = reply.asked;
    retire(['byhand', 'planner', 'anyway']);
    setMsgs((all) => [...all.filter((m) => m.who !== 'card'), msg({ who: 'card' }), msg({ who: 'agent', text: reply.text })]);
  }

  async function runText(text: string) {
    begin('text');
    const sent = detailsRef.current;
    const { reading: r, failure } = await readShipmentMessage(text, sent ? readContext(sent, asked.current) : undefined);
    if (!alive.current) return;
    end();
    if (!r) {
      unread.current = text;
      push(msg({
        who: 'agent',
        warn: true,
        text: `I couldn't read that: ${failure ?? 'no answer'}. Your words are kept — try again, or type more.`,
        actions: detailsRef.current ? ['retry'] : ['retry', 'byhand', 'planner'],
      }));
      return;
    }
    unread.current = '';
    // Furniture, a whole home, a question about a delivery: the planner's job.
    if (!detailsRef.current && !spokenGoesToCard(r)) { toPlanner(text); return; }
    apply(r, text, sent);
  }

  async function runPhoto(job: PhotoJob) {
    begin('photo');
    const { reading: r, failure } = await readShipmentPhoto(job.photo.base64, job.photo.mediaType, job.note);
    if (!alive.current) return;
    end();
    if (!r) {
      photoShown.current ??= { uri: job.photo.uri, status: 'unread' };
      unread.current = job.note;
      push(msg({
        who: 'agent',
        warn: true,
        text: `I couldn't read the photo: ${failure ?? 'no answer'}. Try again, or type the details.`,
        actions: detailsRef.current ? ['retry'] : ['retry', 'byhand'],
        job,
      }));
      return;
    }
    // Furniture or a pallet: a vehicle, not a courier. The planner sizes it.
    if (r.kind === 'load' && !detailsRef.current) {
      const route = routePhoto(r, job.note);
      if (route.to === 'plan') { onClose(true); navigation.navigate('MovePlan', { parsed: route.parsed }); return; }
    }
    unread.current = '';
    const unclear = r.kind === 'unclear';
    if (!unclear || photoShown.current?.status !== 'read') {
      photoShown.current = { uri: job.photo.uri, status: unclear ? 'unread' : 'read' };
    }
    apply(r, job.note, null, unclear);
  }

  // A photo is read the moment the panel opens.
  useEffect(() => {
    alive.current = true;
    if (start.mode === 'photo') runPhoto({ photo: start.photo, note: note.trim() });
    return () => { alive.current = false; };
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  /** Stop the mic and hand back what it heard. */
  function closeMic() {
    if (!micOn) return;
    voice.stop();
    voice.reset();
    setMicOn(false);
  }

  function send() {
    const fresh = join(typed, heard);
    if (!fresh || busy.current) return;
    closeMic();
    setTyped('');
    retire(['retry', 'byhand', 'planner', 'anyway']);
    push(msg({ who: 'you', text: fresh }));
    runText(join(unread.current, fresh).slice(-MAX_TEXT));
  }

  function toggleMic() {
    if (!micOn) setMicOn(true);
    else if (voice.listening) voice.stop();
    else voice.begin();
  }

  function addPhoto() {
    voice.stop();
    choosePhoto((photo) => {
      if (!alive.current || busy.current) return;
      const words = typed.trim();
      setTyped('');
      push(msg({ who: 'you', photo: photo.uri, text: words || undefined }));
      runPhoto({ photo, note: join(unread.current, words) });
    });
  }

  function act(action: Action, from: Msg) {
    if (busy.current) return;
    if (action === 'retry') {
      setMsgs((all) => all.map((m) => (m.id === from.id ? { ...m, actions: [] } : m)));
      if (from.job) runPhoto(from.job);
      else if (unread.current) runText(unread.current);
    } else if (action === 'byhand') {
      if (detailsRef.current) return;
      keep(withProfile(detailsFromReading(null, unread.current), profile));
      setEditing(true);
      retire(['byhand', 'planner'], false);
      push(msg({ who: 'card' }));
    } else if (action === 'planner') {
      toPlanner(unread.current || note.trim());
    } else {
      fillForm();
    }
  }

  function fillForm() {
    const d = detailsRef.current;
    if (!d) return;
    const shown = photoShown.current;
    onClose(true);
    navigation.navigate('Booking', {
      prefill: toPrefill(d),
      fromMove: true,
      confirmed: true,
      ...(shown ? { photo: shown } : {}),
    });
  }

  function confirm() {
    const d = detailsRef.current;
    if (!d || busy.current) return;
    if (!missingDetails(d).length) { fillForm(); return; }
    const q = missingQuestion(d);
    asked.current = q.asked;
    setEditing(false);
    retire(['anyway']);
    push(msg({ who: 'agent', text: `Before I fill the form: ${q.text}`, actions: ['anyway'] }));
  }

  const input = useRef<TextInput>(null);
  function revise() {
    asked.current = [];
    setEditing(false);
    push(msg({ who: 'agent', text: 'What should I change? Tell me, or tap Edit and type it in the card.' }));
    input.current?.focus();
  }

  // The thread follows the newest message.
  const scroll = useRef<ScrollView>(null);
  useEffect(() => {
    const t = setTimeout(() => scroll.current?.scrollToEnd({ animated: true }), 60);
    return () => clearTimeout(t);
  }, [msgs.length, reading, heard]);

  // With the keyboard up, the card field being typed in stays in view.
  const content = useRef<View>(null);
  const field = useRef<TextInput | null>(null);
  function reveal() {
    if (!field.current || !content.current) {
      scroll.current?.scrollToEnd({ animated: true });
      return;
    }
    field.current.measureLayout(
      content.current as any,
      (_x, y) => scroll.current?.scrollTo({ y: Math.max(0, y - 60), animated: true }),
      () => {},
    );
  }
  const kb = keyboardOpen(keyboard);
  useEffect(() => {
    if (!kb) return;
    const t = setTimeout(reveal, 120);
    return () => clearTimeout(t);
  }, [kb]); // eslint-disable-line react-hooks/exhaustive-deps

  const canSend = !!join(typed, heard) && !reading;
  const micStatus = !micOn ? null
    : voice.error ?? (voice.listening ? `Listening · ${voice.secondsLeft}s left` : heard ? 'Paused · send it, or tap the mic for more' : 'Tap the mic to talk');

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
          <Text style={s.kicker} numberOfLines={1}>{isVoice ? 'Talk it through' : 'From your photo'}</Text>
          <Pressable onPress={close} hitSlop={8} accessibilityRole="button" accessibilityLabel="Close" style={({ pressed }) => [s.close, pressed && s.pressed]}>
            <Ionicons name="close" size={20} color="rgba(242,246,250,0.8)" />
          </Pressable>
        </View>

        <ScrollView ref={scroll} style={{ flex: 1 }} keyboardShouldPersistTaps="handled">
          <View ref={content} collapsable={false} style={s.thread}>
            {msgs.map((m) => {
              if (m.who === 'card') {
                return details ? (
                  <IntakeCard
                    key="card"
                    details={details}
                    editing={editing}
                    busy={!!reading}
                    onChange={keep}
                    onEdit={(on) => { field.current = null; setEditing(on); }}
                    onConfirm={confirm}
                    onRevise={revise}
                    onFieldFocus={(f) => { field.current = f; setTimeout(reveal, 120); }}
                  />
                ) : null;
              }
              if (m.who === 'you') {
                return m.photo ? (
                  <View key={m.id} style={s.userPhotoWrap}>
                    <Image source={{ uri: m.photo }} style={s.userPhoto} resizeMode="cover" accessibilityLabel="Your photo" />
                    {!!m.text && <Text style={s.userNote}>{m.text}</Text>}
                  </View>
                ) : (
                  <View key={m.id} style={s.userBubble}><Text style={s.userText}>{m.text}</Text></View>
                );
              }
              return (
                <View key={m.id} style={s.agentRow}>
                  <View style={s.agentAvatar}><Ionicons name="sparkles" size={13} color={M.accent} /></View>
                  <View style={{ flex: 1 }}>
                    <Text style={[s.agentText, m.warn && { color: M.amberText }]} accessibilityLiveRegion="polite">{m.text}</Text>
                    {!!m.actions?.length && (
                      <View style={s.actions}>
                        {m.actions.map((a) => (
                          <Pressable
                            key={a}
                            onPress={() => act(a, m)}
                            disabled={!!reading}
                            accessibilityRole="button"
                            style={({ pressed }) => [s.action, pressed && s.pressed, !!reading && s.dim]}
                          >
                            <Text style={s.actionText}>{ACTION_LABEL[a]}</Text>
                          </Pressable>
                        ))}
                      </View>
                    )}
                  </View>
                </View>
              );
            })}

            {!!heard && (
              <View style={s.userBubble}>
                <Text style={s.userText}>
                  {voice.said.committed}{voice.said.committed && voice.said.interim ? ' ' : ''}
                  <Text style={s.interim}>{voice.said.interim}</Text>
                </Text>
              </View>
            )}

            {!!reading && (
              <View style={s.agentRow}>
                <View style={s.agentAvatar}><Ionicons name="sparkles" size={13} color={M.accent} /></View>
                <View style={{ flex: 1 }}>
                  <Text style={s.agentText}>{reading === 'photo' ? 'Reading the photo.' : 'Reading that.'}</Text>
                  <ReadingDots />
                </View>
              </View>
            )}
          </View>
        </ScrollView>

        <View style={s.footer}>
          {!!micStatus && <Text style={[s.status, !!voice.error && { color: M.amberText }]}>{micStatus}</Text>}
          {micOn && canSpeak && (
            <View style={s.languages} accessibilityRole="radiogroup" accessibilityLabel="Language you speak">
              {(Object.keys(VOICE_LANGUAGES) as VoiceLanguage[]).map((code) => {
                const on = voice.language === code;
                return (
                  <Pressable
                    key={code}
                    onPress={() => { if (!on) voice.switchLanguage(code); }}
                    accessibilityRole="radio"
                    accessibilityState={{ checked: on }}
                    hitSlop={{ top: 8, bottom: 8 }}
                    style={[s.language, on && s.languageOn]}
                  >
                    <Text style={[s.languageText, on && { color: M.accent }]}>{VOICE_LANGUAGES[code]}</Text>
                  </Pressable>
                );
              })}
            </View>
          )}
          <View style={s.inputRow}>
            {canSpeak && (
              <Pressable
                onPress={toggleMic}
                accessibilityRole="button"
                accessibilityLabel={voice.listening ? 'Stop listening' : 'Start listening'}
                style={({ pressed }) => [s.round, voice.listening && s.micLive, pressed && s.pressed]}
              >
                <Ionicons name={voice.listening ? 'stop' : 'mic-outline'} size={21} color={voice.listening ? M.accentInk : M.accent} />
              </Pressable>
            )}
            <Pressable
              onPress={addPhoto}
              disabled={!!reading}
              accessibilityRole="button"
              accessibilityLabel="Add a photo"
              style={({ pressed }) => [s.round, pressed && s.pressed, !!reading && s.dim]}
            >
              <Ionicons name="camera-outline" size={21} color={M.accent} />
            </Pressable>
            <TextInput
              ref={input}
              value={typed}
              onChangeText={setTyped}
              onFocus={() => { field.current = null; }}
              placeholder="Type here"
              placeholderTextColor={M.faint}
              multiline
              maxLength={MAX_TEXT}
              accessibilityLabel="Your message"
              style={s.input}
            />
            <Pressable
              onPress={send}
              disabled={!canSend}
              accessibilityRole="button"
              accessibilityLabel="Send"
              accessibilityState={{ disabled: !canSend }}
              style={({ pressed }) => [s.round, s.send, pressed && s.pressed, !canSend && s.dim]}
            >
              <Ionicons name="arrow-up" size={21} color={M.accentInk} />
            </Pressable>
          </View>
        </View>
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

const s = StyleSheet.create({
  root:          { backgroundColor: 'rgba(5,8,16,0.72)', zIndex: 20, elevation: 20 },
  sheet:         { flex: 1, marginHorizontal: 10, borderTopLeftRadius: 28, borderTopRightRadius: 28, backgroundColor: '#0B0F16', borderWidth: 1, borderBottomWidth: 0, borderColor: 'rgba(255,255,255,0.12)', overflow: 'hidden' },
  head:          { flexDirection: 'row', alignItems: 'center', gap: 10, paddingHorizontal: 16, paddingTop: 12, paddingBottom: 8 },
  agentMark:     { width: 22, height: 22, borderRadius: 11, borderWidth: 1, borderColor: 'rgba(0,229,255,0.5)', alignItems: 'center', justifyContent: 'center' },
  agentDot:      { width: 8, height: 8, borderRadius: 4, backgroundColor: M.accent },
  kicker:        { flex: 1, fontFamily: HEADING, fontSize: 12, letterSpacing: 1.8, textTransform: 'uppercase', color: M.label },
  close:         { width: 44, height: 44, borderRadius: 12, alignItems: 'center', justifyContent: 'center', borderWidth: 1, borderColor: M.hairlineStrong },
  pressed:       { transform: [{ scale: 0.94 }] },
  dim:           { opacity: 0.45 },
  thread:        { paddingHorizontal: 14, paddingBottom: 18 },
  userBubble:    { alignSelf: 'flex-end', maxWidth: '88%', marginTop: 12, paddingHorizontal: 14, paddingVertical: 10, borderRadius: 18, borderBottomRightRadius: 5, backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder },
  userText:      { fontSize: 16, lineHeight: 23, color: M.ink },
  interim:       { color: 'rgba(242,246,250,0.55)' },
  userPhotoWrap: { alignSelf: 'flex-end', width: '72%', marginTop: 12, borderRadius: 18, borderBottomRightRadius: 5, overflow: 'hidden', backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder },
  userPhoto:     { width: '100%', aspectRatio: 4 / 3 },
  userNote:      { paddingHorizontal: 14, paddingVertical: 10, fontSize: 14, lineHeight: 20, color: M.ink },
  agentRow:      { flexDirection: 'row', gap: 10, marginTop: 14 },
  agentAvatar:   { width: 26, height: 26, borderRadius: 13, alignItems: 'center', justifyContent: 'center', backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder, marginTop: 1 },
  agentText:     { fontSize: 15, lineHeight: 22, color: M.ink },
  actions:       { flexDirection: 'row', flexWrap: 'wrap', gap: 8, marginTop: 10 },
  action:        { minHeight: 44, paddingHorizontal: 16, borderRadius: 14, alignItems: 'center', justifyContent: 'center', borderWidth: 1, borderColor: M.accentBorder, backgroundColor: M.accentTint },
  actionText:    { fontSize: 14, color: M.accent },
  dots:          { flexDirection: 'row', gap: 6, marginTop: 10 },
  dot:           { width: 7, height: 7, borderRadius: 4, backgroundColor: M.accent },
  footer:        { paddingHorizontal: 10, paddingTop: 8, paddingBottom: 10, borderTopWidth: 1, borderTopColor: M.hairline },
  status:        { fontSize: 12, lineHeight: 17, color: M.muted, marginBottom: 6, paddingHorizontal: 4 },
  languages:     { flexDirection: 'row', gap: 8, marginBottom: 8, paddingHorizontal: 4 },
  language:      { minHeight: 32, paddingHorizontal: 14, borderRadius: 16, justifyContent: 'center', borderWidth: 1, borderColor: M.hairlineStrong },
  languageOn:    { backgroundColor: M.accentTint, borderColor: M.accentBorder },
  languageText:  { fontSize: 13, color: M.muted },
  inputRow:      { flexDirection: 'row', alignItems: 'flex-end', gap: 6 },
  round:         { width: 44, height: 44, borderRadius: 14, alignItems: 'center', justifyContent: 'center', backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder },
  micLive:       { backgroundColor: M.accent, borderColor: M.accent, shadowColor: M.accent, shadowOpacity: 0.6, shadowRadius: 14, elevation: 8 },
  send:          { backgroundColor: M.accent, borderColor: M.accent },
  input:         { flex: 1, minWidth: 0, minHeight: 44, maxHeight: 108, borderRadius: 14, paddingHorizontal: 12, paddingVertical: 10, fontSize: 16, color: M.ink, textAlignVertical: 'top', backgroundColor: 'rgba(255,255,255,0.05)', borderWidth: 1, borderColor: M.hairlineStrong },
});
