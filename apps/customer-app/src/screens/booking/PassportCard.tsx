/** The sender's passport for the customs papers: photograph it and send it. */
import React from "react";
import { ActivityIndicator, Image, Platform, Pressable, StyleSheet, Text, TextInput, View } from "react-native";
import { Ionicons } from "@expo/vector-icons";
import { pickDocument, scanDocument, SAVED_PHOTO_HINT } from "../../lib/documentPhoto";
import { FadeInView } from "../../components/FadeInView";
import type { usePassport } from "./usePassport";
import { B } from "./bookingTheme";

export function PassportCard({ passport, isConnected, queues = true }: {
  passport: ReturnType<typeof usePassport>;
  isConnected: boolean;
  /** False where a booking is not kept to be sent once the phone is online. */
  queues?: boolean;
}) {
  async function add(from: () => Promise<string | null>) {
    const uri = await from();
    if (uri) passport.pick(uri);
  }
  const scan = Platform.OS === "web" ? pickDocument : scanDocument;

  return (
    <>
      <View style={s.passportInfoBox}>
        <Ionicons name="information-circle-outline" size={15} color={B.intl} />
        <Text style={s.passportInfoText}>
          We need your passport, as the sender, for the customs papers of this shipment, and we keep it with your documents as the sender.
        </Text>
      </View>

      {passport.held || passport.accepted ? (
        <View style={s.passportPreviewRow}>
          <Ionicons name="checkmark-circle" size={16} color={B.local} />
          <Text style={s.passportPreviewText}>
            {passport.accepted
              ? "Passport uploaded"
              : `Passport on file · ${passport.onFile?.status === "approved" ? "approved" : "waiting for review"}`}
          </Text>
          <Pressable onPress={passport.replace} hitSlop={8}>
            <Text style={s.retakeText}>Use a different passport</Text>
          </Pressable>
        </View>
      ) : (
        <>
          {(passport.onFile?.status === "rejected" || passport.onFile?.status === "expired") && (
            <Text style={s.passportError}>
              {`Your last passport photo was not accepted${passport.onFile.reason ? `: ${passport.onFile.reason}` : ""}. Please photograph it again.`}
            </Text>
          )}

          <View style={s.reqBox}>
            {[
              "Your own passport, as the sender",
              "Bio-data page (photo + personal details)",
              "Must be valid (not expired)",
              "All text clearly readable, no glare",
            ].map((r, i) => (
              <View key={i} style={s.reqRow}>
                <Ionicons name="checkmark-circle-outline" size={13} color={B.intlA(0.6)} />
                <Text style={s.reqText}>{r}</Text>
              </View>
            ))}
          </View>

          <Text style={s.label}>Passport Number</Text>
          <View style={s.inputWrap}>
            <Ionicons name="card-outline" size={16} color="rgba(255,255,255,0.3)" />
            <TextInput
              value={passport.number}
              onChangeText={passport.setNumber}
              editable={passport.upload !== "sending"}
              placeholder="e.g. P1234567A"
              placeholderTextColor="rgba(255,255,255,0.2)"
              autoCapitalize="characters"
              autoCorrect={false}
              style={s.input}
            />
          </View>
          {passport.numberInvalid && (
            <Text style={s.passportError}>Enter the number as printed: 6 to 12 letters and digits.</Text>
          )}

          {passport.uri ? (
            <FadeInView duration={200}>
              <Image source={{ uri: passport.uri }} style={s.passportPreview} resizeMode="contain" />
              {passport.upload === "sending" ? (
                <View style={s.passportPreviewRow}>
                  <ActivityIndicator size="small" color={B.intl} />
                  <Text style={s.passportPreviewText}>Sending your passport…</Text>
                </View>
              ) : (
                <View style={s.passportPreviewRow}>
                  {isConnected ? (
                    <Pressable onPress={passport.send} style={[s.uploadBtn, { borderColor: B.intlA(0.3) }]}>
                      <Text style={[s.uploadBtnText, { color: B.intl }]}>
                        {passport.upload === "failed" ? "Try again" : "Send passport"}
                      </Text>
                    </Pressable>
                  ) : (
                    <Text style={[s.passportPreviewText, { color: B.amber }]}>
                      {queues ? "You're offline. It is sent with this booking when you reconnect."
                        : "You're offline. Connect to send your passport."}
                    </Text>
                  )}
                  <Pressable onPress={() => passport.pick(null)} hitSlop={8}>
                    <Text style={s.retakeText}>Retake</Text>
                  </Pressable>
                </View>
              )}
              {!!passport.error && <Text style={s.passportError}>{passport.error}</Text>}
            </FadeInView>
          ) : (
        <View style={s.uploadZone}>
          <Ionicons name="document-outline" size={30} color={B.intlA(0.3)} />
          <Text style={s.uploadTitle}>Passport photo</Text>
          <Text style={s.uploadSub}>One clear photo of the bio-data page. {SAVED_PHOTO_HINT}</Text>
          <View style={s.uploadBtns}>
            <Pressable onPress={() => add(scan)} style={[s.uploadBtn, { borderColor: B.intlA(0.3) }]}>
              <Ionicons name="scan-outline" size={15} color={B.intl} />
              <Text style={[s.uploadBtnText, { color: B.intl }]}>Scan</Text>
            </Pressable>
            <Pressable onPress={() => add(pickDocument)} style={[s.uploadBtn, { borderColor: B.intlA(0.3) }]}>
              <Ionicons name="images-outline" size={15} color={B.intl} />
              <Text style={[s.uploadBtnText, { color: B.intl }]}>Gallery</Text>
            </Pressable>
          </View>
        </View>
          )}
        </>
      )}
    </>
  );
}

const s = StyleSheet.create({
  label:             { fontSize: 11, fontWeight: "600", color: "rgba(255,255,255,0.4)", textTransform: "uppercase", letterSpacing: 0.8, marginTop: 4, ...B.kicker },
  inputWrap:         { flexDirection: "row", alignItems: "center", gap: 10, backgroundColor: "rgba(255,255,255,0.04)", borderWidth: 1, borderColor: B.border, borderRadius: 10, paddingHorizontal: 12, paddingVertical: 10, marginTop: 4 },
  input:             { flex: 1, color: B.ink, fontSize: 14 },
  passportInfoBox:   { flexDirection: "row", alignItems: "flex-start", gap: 10, backgroundColor: B.intlA(0.06), borderWidth: 1, borderColor: B.intlA(0.2), borderRadius: 10, padding: 12 },
  passportInfoText:  { flex: 1, fontSize: 12, color: "rgba(255,255,255,0.55)", lineHeight: 18 },
  reqBox:            { backgroundColor: "rgba(255,255,255,0.02)", borderWidth: 1, borderColor: B.border, borderRadius: 10, padding: 12, gap: 8 },
  reqRow:            { flexDirection: "row", alignItems: "flex-start", gap: 8 },
  reqText:           { flex: 1, fontSize: 12, color: "rgba(255,255,255,0.5)", lineHeight: 18 },
  passportPreview:   { width: "100%", height: 180, borderRadius: 12, backgroundColor: B.intlA(0.1) },
  passportPreviewRow:{ flexDirection: "row", alignItems: "center", gap: 8, paddingTop: 10 },
  passportError:     { fontSize: 12, color: B.amber, lineHeight: 17 },
  passportPreviewText:{ flex: 1, fontSize: 13, color: B.local },
  retakeText:        { fontSize: 12, color: B.intl, textDecorationLine: "underline" },
  uploadZone:        { alignItems: "center", gap: 8, backgroundColor: B.intlA(0.04), borderWidth: 1, borderColor: B.intlA(0.15), borderRadius: 14, borderStyle: "dashed", paddingVertical: 28 },
  uploadTitle:       { fontSize: 14, fontWeight: "600", color: "rgba(255,255,255,0.6)" },
  uploadSub:         { fontSize: 12, color: "rgba(255,255,255,0.55)", textAlign: "center", lineHeight: 18, paddingHorizontal: 16 },
  uploadBtns:        { flexDirection: "row", gap: 12, marginTop: 8 },
  uploadBtn:         { flexDirection: "row", alignItems: "center", gap: 6, paddingHorizontal: 16, paddingVertical: 8, borderWidth: 1, borderRadius: 8 },
  uploadBtnText:     { fontSize: 12, fontWeight: "600" },
});
