/**
 * Move app — Home. "Tell me what needs moving."
 *
 * The only entry point: the prompt either routes to support (the handoff's
 * SUPPORT_HINTS, and only with an active job) or into the planner.
 */
import React, { useCallback, useState } from 'react';
import { KeyboardAvoidingView, Platform, Pressable, ScrollView, StyleSheet, Text, TextInput, View, Alert } from 'react-native';
import { keyboardOpen, useKeyboardHeight } from '../../hooks/useKeyboardHeight';
import { useFocusEffect } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useSelector } from 'react-redux';
import { Ionicons } from '@expo/vector-icons';
import type { RootState } from '../../store';
import { useShipments } from '../../hooks/useShipments';
import { speechAvailable } from './voice';
import * as ImagePicker from 'expo-image-picker';
import { processKycImage } from '../../utils/imageProcessing';
import { AgentIntakePanel, type IntakeStart } from './AgentIntakePanel';
import { unreadCount } from '../../services/api/inbox';
import { resetDraft } from './home/homeDraft';
import { KIND_LABEL, parcelPrefill, type ParcelKind } from './parcelIntent';
import { HEADING, HEADING_LIGHT, M } from './theme';
import { Ambient, IconButton, Label, PrimaryButton } from './ui';
import { MoveMenuSheet } from './MoveMenuSheet';

/** The courier's everyday jobs, one tap from Home. Each opens the parcel
 *  booking (courier, rate card), never the vehicle planner. */
// One word per title: a third of a 360dp phone at large text has no room
// for two, and a long word shrinks to fit rather than breaking mid-word.
const SEND_TILES: { kind: ParcelKind; icon: React.ComponentProps<typeof Ionicons>['name']; title: string; meta: string }[] = [
  { kind: 'parcel',     icon: 'cube-outline',          title: 'Parcel',     meta: 'Boxes and packages' },
  { kind: 'document',   icon: 'document-text-outline', title: 'Documents',  meta: 'Envelopes and papers' },
  { kind: 'balikbayan', icon: 'archive-outline',       title: 'Balikbayan', meta: 'Box by sea or air to the Philippines' },
];

const SUGGESTIONS = [
  'Sofa and 2 boxes to my new place Saturday',
  'Fridge swap, haul the old one',
  'Two pallets to the warehouse Thursday',
];

export const ACTIVE_STATUSES = ['pending', 'confirmed', 'picked_up', 'in_transit', 'out_for_delivery', 'delivery_attempted'];

export const STATUS_WORDS: Record<string, string> = {
  pending: 'Booked',
  confirmed: 'Booked',
  picked_up: 'Picked up',
  in_transit: 'On the move',
  out_for_delivery: 'Almost there',
  delivery_attempted: 'Delivery attempted',
  delivered: 'Delivered',
  cancelled: 'Cancelled',
  returned: 'Returned',
};

export function MoveHomeScreen({ navigation }: { navigation: any }) {
  const insets = useSafeAreaInsets();
  const keyboard = useKeyboardHeight();
  const brand = useSelector((s: RootState) => s.branding.displayName);
  const { list, refetch } = useShipments();
  const [prompt, setPrompt] = useState('');
  // Offered only where this build and this phone can actually listen.
  const [canSpeak] = useState(speechAvailable);

  // The inbox dot: refreshed each time home comes back into view.
  const [unread, setUnread] = useState(0);
  const [menuOpen, setMenuOpen] = useState(false);
  // The camera and the mic open the prompt box up into the agent panel.
  const [intake, setIntake] = useState<IntakeStart | null>(null);
  useFocusEffect(useCallback(() => {
    refetch();
    unreadCount().then(setUnread);
  }, [refetch]));

  const active = list.find((s) => ACTIVE_STATUSES.includes(s.status));

  function send() {
    const text = prompt.trim();
    if (!text) return;
    // Thinking asks the server where this goes (a booking, a whole-home
    // move, or a question about the running job) and falls back to the
    // on-device reading. With no job running, a question is still a booking.
    navigation.navigate('MoveThinking', { prompt: text, mode: 'prompt', hasActiveJob: !!active });
    setPrompt('');
  }

  // A photo of the parcel, its label or a note with the addresses: read
  // into the booking form. Whatever is typed goes along with it.
  const [readingPhoto, setReadingPhoto] = useState(false);
  async function pickPhoto(source: 'camera' | 'library') {
    try {
      const perm = source === 'camera'
        ? await ImagePicker.requestCameraPermissionsAsync()
        : await ImagePicker.requestMediaLibraryPermissionsAsync();
      if (!perm.granted) {
        Alert.alert('Permission needed', `Allow ${source === 'camera' ? 'camera' : 'photo'} access in Settings, or type it instead.`);
        return;
      }
      const result = source === 'camera'
        ? await ImagePicker.launchCameraAsync({ quality: 1, base64: false })
        : await ImagePicker.launchImageLibraryAsync({ mediaTypes: ['images'] as any, quality: 1, base64: false });
      if (result.canceled || !result.assets?.length) return;
      setReadingPhoto(true);
      const uri = result.assets[0]!.uri;
      // Down to 1280px: a label stays legible and the upload stays small.
      const { base64, contentType } = await processKycImage(uri);
      setIntake({ mode: 'photo', photo: { uri, base64, mediaType: contentType } });
    } catch {
      Alert.alert('Photo', "Couldn't open that photo. Try again, or type it instead.");
    } finally {
      setReadingPhoto(false);
    }
  }
  function choosePhoto() {
    Alert.alert('Add a photo', 'The parcel, its label, or a note with both addresses.', [
      { text: 'Take a photo', onPress: () => pickPhoto('camera') },
      { text: 'Choose from photos', onPress: () => pickPhoto('library') },
      { text: 'Cancel', style: 'cancel' },
    ]);
  }

  return (
    <KeyboardAvoidingView style={s.root} behavior={Platform.OS === 'ios' ? 'padding' : undefined}>
      <Ambient />

      <View style={[s.header, { paddingTop: insets.top + 12 }]}>
        <View style={s.brandRow}>
          <View style={s.brandRing}><View style={s.brandDot} /></View>
          <Text style={s.brand} numberOfLines={1}>{(brand || 'LogisticOS').toUpperCase()}</Text>
        </View>
        <View style={s.headerIcons}>
          <IconButton
            name="mail-outline"
            label={unread > 0 ? `Inbox, ${unread} unread` : 'Inbox'}
            onPress={() => navigation.navigate('MoveInbox')}
            badge={unread > 0}
          />
          <IconButton name="person-circle-outline" label="Account, payments, offers and help" onPress={() => setMenuOpen(true)} />
        </View>
      </View>

      <ScrollView
        contentContainerStyle={{ paddingHorizontal: 20, paddingTop: 14, paddingBottom: 250 + insets.bottom }}
        keyboardShouldPersistTaps="handled"
      >
        <Text style={s.h1Light}>Tell me what</Text>
        <Text style={s.h1Strong}>needs moving.</Text>
        <Text style={s.sub}>Type it. I size the vehicle, price it all-in, and find the driver.</Text>

        <View style={s.chips}>
          {SUGGESTIONS.map((label) => (
            <Pressable
              key={label}
              onPress={() => setPrompt(label)}
              accessibilityRole="button"
              style={({ pressed }) => [s.chip, pressed && { transform: [{ scale: 0.95 }] }]}
            >
              <Text style={s.chipText}>{label}</Text>
            </Pressable>
          ))}
        </View>

        <Label>Send</Label>
        <View style={s.sendRow}>
          {SEND_TILES.map((t) => (
            <Pressable
              key={t.kind}
              onPress={() => navigation.navigate('Booking', { prefill: parcelPrefill(t.kind, { from: '', to: '' }), fromMove: true })}
              accessibilityRole="button"
              accessibilityLabel={`Send ${KIND_LABEL[t.kind].toLowerCase()}. ${t.meta}`}
              style={({ pressed }) => [s.sendTile, pressed && { transform: [{ scale: 0.97 }] }]}
            >
              <View style={s.sendIcon}><Ionicons name={t.icon} size={19} color={M.accent} /></View>
              <Text style={s.sendTitle} numberOfLines={1} adjustsFontSizeToFit minimumFontScale={0.7}>{t.title}</Text>
              <Text style={s.sendMeta}>{t.meta}</Text>
            </Pressable>
          ))}
        </View>

        <Pressable
          onPress={() => { resetDraft(); navigation.navigate('MoveHomeSet'); }}
          accessibilityRole="button"
          style={({ pressed }) => [s.homeCard, pressed && { transform: [{ scale: 0.98 }] }]}
        >
          <Ionicons name="home-outline" size={20} color={M.accent} />
          <View style={{ flex: 1 }}>
            <Text style={s.homeTitle}>Moving a whole home</Text>
            <Text style={s.homeMeta}>Room-by-room inventory · trucks · helpers</Text>
          </View>
          <Ionicons name="chevron-forward" size={18} color={M.faint} />
        </Pressable>

        {active && (
          <>
            <Label>Live now</Label>
            <Pressable
              onPress={() => navigation.navigate('Track', { awb: active.awb, id: active.id })}
              accessibilityRole="button"
              style={({ pressed }) => [s.live, pressed && { transform: [{ scale: 0.975 }] }]}
            >
              <View style={s.liveTop}>
                <Text style={s.liveRef}>{active.awb}</Text>
                <View style={s.liveStatus}>
                  <View style={s.liveDot} />
                  <Text style={s.liveStatusText}>{STATUS_WORDS[active.status] ?? active.status}</Text>
                </View>
              </View>
              <Text style={s.liveTitleLight} numberOfLines={1}>{active.description || 'Your move'}</Text>
              <Text style={s.liveTitleStrong} numberOfLines={1}>{active.destination}</Text>
              <Text style={s.liveMeta}>Tap to track</Text>
            </Pressable>
          </>
        )}
      </ScrollView>

      {/* Above the keyboard while typing: on Android the window no longer
          shrinks for it (edge-to-edge), so the composer is lifted by hand.
          Closed, `keyboard` is 0 or the hook's 1 px nudge — added on so the
          nudge moves something and the first keyboard gets reported. */}
      <View style={[s.composer, { bottom: (keyboardOpen(keyboard) ? keyboard : insets.bottom + keyboard) + 14 }]}>
        <TextInput
          value={prompt}
          onChangeText={setPrompt}
          placeholder="Move my sofa and 2 boxes to 240 N Michigan tomorrow at 2 PM"
          placeholderTextColor={M.faint}
          multiline
          style={s.composerInput}
          accessibilityLabel="What needs moving"
        />
        <View style={s.composerRow}>
          <Pressable
            onPress={choosePhoto}
            disabled={readingPhoto}
            accessibilityRole="button"
            accessibilityLabel="Add a photo of the parcel or its label"
            style={({ pressed }) => [s.mic, (pressed || readingPhoto) && { transform: [{ scale: 0.92 }], opacity: 0.7 }]}
          >
            <Ionicons name="camera-outline" size={22} color={M.accent} />
          </Pressable>
          {canSpeak && (
            <Pressable
              onPress={() => setIntake({ mode: 'voice' })}
              accessibilityRole="button"
              accessibilityLabel="Say what needs moving"
              style={({ pressed }) => [s.mic, pressed && { transform: [{ scale: 0.92 }] }]}
            >
              <Ionicons name="mic-outline" size={22} color={M.accent} />
            </Pressable>
          )}
          <PrimaryButton label="PLAN IT  →" onPress={send} disabled={!prompt.trim()} style={{ flex: 1 }} />
        </View>
      </View>
      {intake && (
        <AgentIntakePanel
          start={intake}
          note={prompt}
          hasActiveJob={!!active}
          navigation={navigation}
          onClose={(sent) => { setIntake(null); if (sent) setPrompt(''); }}
        />
      )}
      <MoveMenuSheet visible={menuOpen} onClose={() => setMenuOpen(false)} onOpen={(route) => navigation.navigate(route)} />
    </KeyboardAvoidingView>
  );
}

const s = StyleSheet.create({
  root:           { flex: 1, backgroundColor: M.ground },
  // The brand keeps its full width and the two actions wrap onto a second
  // line when both don't fit (a long tenant name, a narrow phone or large
  // text). Shrinking the brand instead cut it to "CA…" at 393dp and to a
  // lone "." at 360dp with 1.3x text. It truncates only past a full line.
  header:         { flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', justifyContent: 'space-between', paddingHorizontal: 20, paddingBottom: 8, columnGap: 10, rowGap: 12 },
  brandRow:       { flexDirection: 'row', alignItems: 'center', gap: 10, flexShrink: 0, maxWidth: '100%' },
  brandRing:      { width: 26, height: 26, borderRadius: 13, borderWidth: 1, borderColor: 'rgba(0,229,255,0.5)', alignItems: 'center', justifyContent: 'center' },
  brandDot:       { width: 9, height: 9, borderRadius: 5, backgroundColor: M.accent },
  brand:          { flexShrink: 1, fontFamily: HEADING, fontWeight: '700', fontSize: 15, letterSpacing: 3.3, color: M.ink },
  // Two 40px buttons (inbox, and the menu holding payments, offers, help and
  // account): 86px, so the brand keeps the rest of the line on any phone.
  headerIcons:    { flexDirection: 'row', gap: 6, flexShrink: 0, marginLeft: 'auto' },
  h1Light:        { fontFamily: HEADING_LIGHT, fontWeight: '300', fontSize: 44, lineHeight: 46, letterSpacing: -0.6, color: M.ink },
  h1Strong:       { fontFamily: HEADING, fontWeight: '700', fontSize: 44, lineHeight: 46, letterSpacing: -0.6, color: M.ink },
  sub:            { marginTop: 14, fontSize: 14, lineHeight: 21, color: M.muted, maxWidth: 300 },
  chips:          { flexDirection: 'row', flexWrap: 'wrap', gap: 8, marginTop: 22 },
  chip:           { paddingHorizontal: 14, paddingVertical: 11, borderRadius: 999, backgroundColor: 'rgba(255,255,255,0.04)', borderWidth: 1, borderColor: M.hairline },
  chipText:       { fontSize: 13, color: 'rgba(242,246,250,0.75)' },
  sendRow:        { flexDirection: 'row', gap: 8 },
  sendTile:       { flex: 1, minHeight: 112, padding: 10, borderRadius: 18, backgroundColor: 'rgba(255,255,255,0.04)', borderWidth: 1, borderColor: M.hairlineStrong },
  sendIcon:       { width: 34, height: 34, borderRadius: 11, alignItems: 'center', justifyContent: 'center', backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder, marginBottom: 10 },
  sendTitle:      { fontSize: 14, lineHeight: 18, color: M.ink },
  sendMeta:       { fontSize: 11, lineHeight: 15, color: M.faint, marginTop: 3 },
  homeCard:       { flexDirection: 'row', alignItems: 'center', gap: 13, marginTop: 10, padding: 16, borderRadius: 18, backgroundColor: 'rgba(255,255,255,0.04)', borderWidth: 1, borderColor: M.hairlineStrong },
  homeTitle:      { fontSize: 14, color: M.ink },
  homeMeta:       { fontSize: 11, color: M.faint, marginTop: 3 },
  soon:           { fontSize: 10, letterSpacing: 1.6, color: M.label, paddingHorizontal: 8, paddingVertical: 4, borderRadius: 7, borderWidth: 1, borderColor: M.hairlineStrong },
  live:           { borderRadius: 24, padding: 20, backgroundColor: 'rgba(255,255,255,0.06)', borderWidth: 1, borderColor: 'rgba(255,255,255,0.11)' },
  liveTop:        { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' },
  liveRef:        { fontSize: 11, letterSpacing: 2.2, color: M.label },
  liveStatus:     { flexDirection: 'row', alignItems: 'center', gap: 7 },
  liveDot:        { width: 6, height: 6, borderRadius: 3, backgroundColor: M.accent },
  liveStatusText: { fontSize: 11, letterSpacing: 1.5, textTransform: 'uppercase', color: M.accent },
  liveTitleLight: { fontFamily: HEADING_LIGHT, fontWeight: '300', fontSize: 26, lineHeight: 30, color: M.ink, marginTop: 12 },
  liveTitleStrong:{ fontFamily: HEADING, fontWeight: '700', fontSize: 26, lineHeight: 30, color: M.ink },
  liveMeta:       { fontSize: 11, color: M.faint, marginTop: 12 },
  composer:       { position: 'absolute', left: 14, right: 14, borderRadius: 26, padding: 14, backgroundColor: M.sheet, borderWidth: 1, borderColor: 'rgba(255,255,255,0.12)' },
  composerInput:  { minHeight: 48, maxHeight: 110, fontSize: 16, lineHeight: 23, color: M.ink, padding: 0, textAlignVertical: 'top' },
  composerRow:    { flexDirection: 'row', alignItems: 'center', gap: 10, marginTop: 12 },
  mic:            { width: 52, height: 52, borderRadius: 16, alignItems: 'center', justifyContent: 'center', backgroundColor: M.accentTint, borderWidth: 1, borderColor: M.accentBorder },
});
