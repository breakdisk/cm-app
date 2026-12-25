/**
 * Customer App — Shipment History Screen
 * Lists all booked shipments from Redux, grouped by active / delivered / other.
 */
import React, { useRef, useState } from "react";
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { FadeInView } from '../../components/FadeInView';
import {
  View, Text, StyleSheet, ScrollView, Pressable, Alert, ActivityIndicator, Modal,
} from "react-native";
import { LinearGradient } from "expo-linear-gradient";
import { Ionicons } from "@expo/vector-icons";
import { useSelector } from "react-redux";
import type { RootState } from "../../store";
import type { ShipmentRecord, ShipmentStatus } from "../../store";
import { AwbQRCode } from "../../components/AwbQRCode";
import SkeletonLoader from "../../components/SkeletonLoader";
import { useShipments } from "../../hooks/useShipments";
import { cancelShipment, getCancellationPreview, type CancellationPreview } from "../../services/api/shipments";
import { describeCancellation } from "../../utils/cancellation";
import { DeliveryPinCard } from "../../components/DeliveryPinCard";
import { RebookNotice } from "../../components/RebookNotice";
import { useBoxOrdersSupported } from "../boxes/useBoxOrdersSupported";

const CANVAS = "#050810";
const CYAN   = "#00E5FF";
const GREEN  = "#00FF88";
const AMBER  = "#FFAB00";
const PURPLE = "#A855F7";
const RED    = "#FF3B5C";
const GLASS  = "rgba(255,255,255,0.04)";
const BORDER = "rgba(255,255,255,0.08)";

const STATUS_CONFIG: Partial<Record<ShipmentStatus, { label: string; color: string; icon: string }>> = {
  pending:            { label: "Processing",         color: AMBER,  icon: "time-outline"             },
  processing:         { label: "Processing",         color: AMBER,  icon: "time-outline"             },
  confirmed:          { label: "Confirmed",          color: CYAN,   icon: "checkmark-circle-outline" },
  picked:             { label: "Picked Up",          color: CYAN,   icon: "archive-outline"          },
  picked_up:          { label: "Picked Up",          color: CYAN,   icon: "archive-outline"          },
  in_transit:         { label: "In Transit",         color: PURPLE, icon: "car-outline"              },
  out_for_delivery:   { label: "Out for Delivery",   color: GREEN,  icon: "bicycle-outline"          },
  delivery_attempted: { label: "Attempt Failed",     color: AMBER,  icon: "alert-circle-outline"     },
  delivered:          { label: "Delivered",          color: GREEN,  icon: "checkmark-done-outline"   },
  failed:             { label: "Failed",             color: RED,    icon: "close-circle-outline"     },
  returned:           { label: "Returned",           color: RED,    icon: "return-down-back-outline" },
  cancelled:          { label: "Cancelled",          color: RED,    icon: "close-circle-outline"     },
};

const ACTIVE_STATUSES: ShipmentStatus[]   = ["pending", "confirmed", "picked_up", "in_transit", "out_for_delivery", "delivery_attempted"];
const DONE_STATUSES:   ShipmentStatus[]   = ["delivered", "returned", "cancelled"];

type FilterTab = "all" | "active" | "done";

// Demo shipments shown when the Redux list is empty
const DEMO_SHIPMENTS: ShipmentRecord[] = [
  {
    awb: "CM-PH1-S0000001A", type: "local", status: "out_for_delivery",
    origin: "123 Kalayaan Ave, Pasig City", destination: "45 Timog Ave, Quezon City",
    description: "Electronics", weight: "1.2", isCOD: false,
    bookedAt: "Mar 17, 2026, 08:00 AM", estimatedDelivery: "Mar 17, 2026", totalFee: 95,
  },
  {
    awb: "CM-PH1-N0000002B", type: "international", status: "in_transit",
    origin: "88 Ayala Ave, Makati City", destination: "221B Baker St, London",
    destCountry: "GB", description: "Balikbayan Box — Clothes & food", weight: "22",
    isCOD: false, freightMode: "sea",
    bookedAt: "Mar 17, 2026, 07:00 AM", estimatedDelivery: "30–45 days", totalFee: 720,
  },
  {
    awb: "CM-PH1-S0000003C", type: "local", status: "delivered",
    origin: "9 Dela Rosa St, BGC", destination: "12 Dapitan St, Sampaloc, Manila",
    description: "Personal item", weight: "0.8", isCOD: true, codAmount: "1500",
    bookedAt: "Mar 15, 2026, 09:30 AM", estimatedDelivery: "Mar 15, 2026", totalFee: 85,
  },
];

// Statuses where driver pickup QR is relevant
const PICKUP_STATUSES: ShipmentStatus[] = ["pending", "confirmed"];
// Statuses where the customer can still cancel
const CANCELLABLE_STATUSES: ShipmentStatus[] = ["pending", "confirmed"];

function ShipmentCard({ item, onShowQR, onViewReceipt, onTrackPickup, onCancel }: { item: ShipmentRecord; onShowQR: (awb: string) => void; onViewReceipt: (item: ShipmentRecord) => void; onTrackPickup: (item: ShipmentRecord) => void; onCancel: (item: ShipmentRecord) => void }) {
  const cfg       = STATUS_CONFIG[item.status] ?? { label: item.status, color: AMBER, icon: "time-outline" };
  const isIntl    = item.type === "international";
  const showQRBtn = PICKUP_STATUSES.includes(item.status);
  const accent    = isIntl ? PURPLE : CYAN;

  return (
    <FadeInView fromY={16} style={s.card}>
      {/* Header */}
      <View style={s.cardHeader}>
        <View style={{ flex: 1 }}>
          <Text style={s.awb}>{item.awb}</Text>
          <View style={s.typeBadgeRow}>
            <View style={[s.typeBadge, isIntl ? s.typeBadgeIntl : s.typeBadgeLocal]}>
              <Ionicons name={isIntl ? "globe-outline" : "home-outline"} size={10} color={isIntl ? PURPLE : GREEN} />
              <Text style={[s.typeBadgeText, { color: isIntl ? PURPLE : GREEN }]}>
                {isIntl ? `Balikbayan · ${item.freightMode === "sea" ? "Sea" : "Air"}` : "Local"}
              </Text>
            </View>
          </View>
        </View>
        <View style={[s.statusChip, { backgroundColor: cfg.color + "18", borderColor: cfg.color + "40" }]}>
          <Ionicons name={cfg.icon as any} size={12} color={cfg.color} />
          <Text style={[s.statusText, { color: cfg.color }]}>{cfg.label}</Text>
        </View>
      </View>

      {/* Route */}
      <View style={s.routeRow}>
        <View style={s.routeCity}>
          <Ionicons name="navigate-circle-outline" size={12} color="rgba(255,255,255,0.25)" />
          <Text style={s.routeText} numberOfLines={1}>{item.origin}</Text>
        </View>
        <Ionicons name="chevron-forward" size={12} color="rgba(255,255,255,0.2)" />
        <View style={s.routeCity}>
          <Ionicons name="location-outline" size={12} color="rgba(255,255,255,0.25)" />
          <Text style={s.routeText} numberOfLines={1}>
            {item.destination}{isIntl ? ` · ${item.destCountry}` : ""}
          </Text>
        </View>
      </View>

      {/* Meta */}
      <View style={s.metaRow}>
        <Text style={s.metaText}>Booked {item.bookedAt}</Text>
        {item.isCOD && (
          <View style={s.codTag}>
            <Text style={s.codTagText}>COD ₱{item.codAmount}</Text>
          </View>
        )}
        <Text style={[s.metaFee, { color: isIntl ? PURPLE : CYAN }]}>₱{item.totalFee.toFixed(2)}</Text>
      </View>

      {item.estimatedDelivery && item.status !== "delivered" && item.status !== "cancelled" && (
        <View style={s.etaRow}>
          <Ionicons name="time-outline" size={11} color={AMBER} />
          <Text style={s.etaText}>ETA: {item.estimatedDelivery}</Text>
        </View>
      )}

      {/* Track Pickup button — pending/confirmed = driver coming to collect */}
      {showQRBtn && (
        <Pressable
          onPress={() => onTrackPickup(item)}
          style={[s.qrBtn, { borderColor: accent + "40", backgroundColor: accent + "0C" }]}
        >
          <Ionicons name="locate-outline" size={14} color={accent} />
          <Text style={[s.qrBtnText, { color: accent }]}>Track Pickup</Text>
          <Ionicons name="chevron-forward" size={12} color={accent + "80"} />
        </Pressable>
      )}

      {/* Show QR button — secondary action for pending/confirmed */}
      {showQRBtn && (
        <Pressable
          onPress={() => onShowQR(item.awb)}
          style={[s.qrBtn, { borderColor: "rgba(255,255,255,0.1)", backgroundColor: "rgba(255,255,255,0.03)" }]}
        >
          <Ionicons name="qr-code-outline" size={14} color="rgba(255,255,255,0.4)" />
          <Text style={[s.qrBtnText, { color: "rgba(255,255,255,0.4)" }]}>Show QR Code</Text>
          <Ionicons name="chevron-forward" size={12} color="rgba(255,255,255,0.2)" />
        </Pressable>
      )}

      {/* View Receipt button — only for delivered shipments */}
      {item.status === "delivered" && (
        <Pressable
          onPress={() => onViewReceipt(item)}
          style={[s.qrBtn, { borderColor: GREEN + "40", backgroundColor: GREEN + "0C" }]}
        >
          <Ionicons name="receipt-outline" size={14} color={GREEN} />
          <Text style={[s.qrBtnText, { color: GREEN }]}>View Receipt</Text>
          <Ionicons name="chevron-forward" size={12} color={GREEN + "80"} />
        </Pressable>
      )}

      {/* Delivery PIN — from booking until delivery, for a shipment with a known UUID */}
      {ACTIVE_STATUSES.includes(item.status) && !!item.id && (
        <DeliveryPinCard shipmentId={item.id} recipientPhone={item.recipientPhone} compact />
      )}

      {/* Cancel button — only for pending/confirmed with a known UUID */}
      {CANCELLABLE_STATUSES.includes(item.status) && !!item.id && (
        <Pressable
          onPress={() => onCancel(item)}
          style={[s.qrBtn, { borderColor: RED + "40", backgroundColor: RED + "08" }]}
        >
          <Ionicons name="close-circle-outline" size={14} color={RED} />
          <Text style={[s.qrBtnText, { color: RED }]}>Cancel Shipment</Text>
          <Ionicons name="chevron-forward" size={12} color={RED + "80"} />
        </Pressable>
      )}
    </FadeInView>
  );
}

export function HistoryScreen({ navigation }: { navigation: any }) {
  const { list: hookShipments, loading, refetch } = useShipments();
  const reduxShipments = useSelector((s: RootState) => s.shipments.list);
  const boxOrders = useBoxOrdersSupported();

  // Prefer the hook's live list, fall back to Redux cache, else empty.
  // DEMO_SHIPMENTS retained above for Storybook/local dev but never shown to
  // real users — an empty backend response must render the empty state.
  const shipments: ShipmentRecord[] = hookShipments.length > 0
    ? (hookShipments as ShipmentRecord[])
    : reduxShipments;

  const [filter,       setFilter]       = useState<FilterTab>("all");
  const [qrAwb,        setQrAwb]        = useState<string | null>(null);
  const [cancelTarget, setCancelTarget] = useState<ShipmentRecord | null>(null);
  const [cancelling,   setCancelling]   = useState(false);
  // undefined while loading; null when the server has no preview (the sheet keeps its old wording).
  const [cancelPreview, setCancelPreview] = useState<CancellationPreview | null | undefined>(undefined);
  // The shipment the open preview request is for, so a slow answer cannot land on the next sheet.
  const previewFor = useRef<string | null>(null);

  function handleViewReceipt(item: ShipmentRecord) {
    navigation.navigate("Receipt", { shipment: item });
  }

  function handleTrackPickup(item: ShipmentRecord) {
    navigation.navigate("Collection", {
      awb: item.awb,
      shipmentId: item.id,
      type: item.type,
    });
  }

  function handleCancelPress(item: ShipmentRecord) {
    setCancelTarget(item);
    setCancelPreview(undefined);
    const id = item.id;
    previewFor.current = id ?? null;
    if (!id) {
      setCancelPreview(null);
      return;
    }
    getCancellationPreview(id)
      // A failed preview must not block a cancel the server would allow; it enforces the rules either way.
      .catch(() => null)
      .then(preview => {
        if (previewFor.current === id) setCancelPreview(preview);
      });
  }

  function closeCancelSheet() {
    previewFor.current = null;
    setCancelTarget(null);
  }

  async function handleCancelConfirm() {
    if (!cancelTarget?.id) return;
    setCancelling(true);
    try {
      await cancelShipment(cancelTarget.id, "Cancelled by customer");
      closeCancelSheet();
      // Refresh the list so the updated status shows immediately
      refetch();
    } catch (err: any) {
      // A backend without the cancel-scoping fix (PR #162) refuses every customer cancel with 403.
      const message = err?.status === 403
        ? "This account can't cancel shipments yet. Contact support to cancel this one."
        : err?.message ?? "Could not cancel shipment. Please try again.";
      Alert.alert("Cancel Failed", message);
    } finally {
      setCancelling(false);
    }
  }

  const cancelTerms = describeCancellation(cancelPreview ?? null);

  const filtered = shipments.filter((s) => {
    if (filter === "active") return ACTIVE_STATUSES.includes(s.status);
    if (filter === "done")   return DONE_STATUSES.includes(s.status);
    return true;
  });

  const activeCount = shipments.filter(s => ACTIVE_STATUSES.includes(s.status)).length;
  const doneCount   = shipments.filter(s => DONE_STATUSES.includes(s.status)).length;

  const qrShipment = qrAwb ? shipments.find(s => s.awb === qrAwb) : null;

  // Show loading state with skeleton loaders if hook is loading
  if (loading && hookShipments.length === 0) {
    return (
      <View style={{ flex: 1, backgroundColor: CANVAS }}>
        <ScrollView style={s.container} contentContainerStyle={{ paddingBottom: 40 }}>
          {/* Hero */}
          <LinearGradient colors={["rgba(168,85,247,0.10)", "transparent"]} style={s.hero}>
            <FadeInView fromY={-16}>
              <Text style={s.heroTitle}>My Shipments</Text>
              <Text style={s.heroSub}>Loading shipments...</Text>
            </FadeInView>
          </LinearGradient>

          {/* Skeleton loaders */}
          <View style={{ paddingHorizontal: 16 }}>
            {[1, 2, 3, 4].map(i => (
              <View key={i} style={{ marginBottom: 12 }}>
                <SkeletonLoader width="100%" height={120} borderRadius={16} />
              </View>
            ))}
          </View>
        </ScrollView>
      </View>
    );
  }

  return (
    <View style={{ flex: 1, backgroundColor: CANVAS }}>
    <ScrollView style={s.container} contentContainerStyle={{ paddingBottom: 40 }}>
      {/* Hero */}
      <LinearGradient colors={["rgba(168,85,247,0.10)", "transparent"]} style={s.hero}>
        <FadeInView fromY={-16}>
          <Text style={s.heroTitle}>My Shipments</Text>
          <Text style={s.heroSub}>{shipments.length} total · {activeCount} active</Text>
        </FadeInView>
      </LinearGradient>

      {/* Filter tabs */}
      <FadeInView delay={60} fromY={-16} style={s.filterRow}>
        {([
          { key: "all",    label: `All (${shipments.length})`  },
          { key: "active", label: `Active (${activeCount})`    },
          { key: "done",   label: `Done (${doneCount})`        },
        ] as const).map((tab) => (
          <Pressable
            key={tab.key}
            onPress={() => setFilter(tab.key)}
            style={[s.filterTab, filter === tab.key && s.filterTabActive]}
          >
            <Text style={[s.filterTabText, filter === tab.key && { color: CYAN }]}>{tab.label}</Text>
          </Pressable>
        ))}
      </FadeInView>

      <RebookNotice />

      {boxOrders && (
        <Pressable
          onPress={() => navigation.navigate("BoxOrders")}
          accessibilityRole="button"
          style={s.boxOrders}
        >
          <Text style={s.boxOrdersText}>My box orders</Text>
          <Ionicons name="chevron-forward" size={16} color={CYAN} />
        </Pressable>
      )}

      {/* List */}
      {filtered.length === 0 ? (
        <FadeInView fromY={16} style={s.emptyCard}>
          <Ionicons name="cube-outline" size={36} color="rgba(255,255,255,0.1)" />
          <Text style={s.emptyText}>No shipments yet</Text>
          <Text style={s.emptySub}>Book your first shipment from the Book tab</Text>
        </FadeInView>
      ) : (
        <View style={s.list}>
          {filtered.map((item) => (
            <ShipmentCard key={item.awb} item={item} onShowQR={setQrAwb} onViewReceipt={handleViewReceipt} onTrackPickup={handleTrackPickup} onCancel={handleCancelPress} />
          ))}
        </View>
      )}
    </ScrollView>

    {/* QR overlay */}
    {qrAwb && (
      <AwbQRCode
        awb={qrAwb}
        accent={qrShipment?.type === "international" ? PURPLE : CYAN}
        fullscreen
        onClose={() => setQrAwb(null)}
      />
    )}

    {/* Cancel confirmation modal */}
    <Modal visible={!!cancelTarget} transparent animationType="fade" onRequestClose={closeCancelSheet}>
      <View style={s.modalOverlay}>
        <View style={s.modalSheet}>
          <View style={[s.modalIconWrap, { backgroundColor: RED + "18" }]}>
            <Ionicons name="close-circle-outline" size={36} color={RED} />
          </View>
          <Text style={s.modalTitle}>Cancel Shipment?</Text>
          {cancelPreview === undefined ? (
            <View style={s.previewLoading}>
              <ActivityIndicator size="small" color="rgba(255,255,255,0.6)" />
              <Text style={s.modalDetail}>Checking cancellation terms…</Text>
            </View>
          ) : (
            <>
              <Text style={s.modalBody}>
                {cancelTarget?.awb}{"\n\n"}{cancelTerms.headline}
              </Text>
              {cancelTerms.detail && <Text style={s.modalDetail}>{cancelTerms.detail}</Text>}
            </>
          )}
          {cancelTerms.canCancel && (
            <Pressable
              onPress={handleCancelConfirm}
              disabled={cancelling || cancelPreview === undefined}
              style={({ pressed }) => [s.modalPrimaryBtn, { opacity: pressed || cancelling || cancelPreview === undefined ? 0.75 : 1 }]}
            >
              <View style={[s.modalBtnInner, { backgroundColor: RED }]}>
                {cancelling
                  ? <ActivityIndicator size="small" color="#FFF" />
                  : <Text style={s.modalBtnText}>Yes, Cancel It</Text>}
              </View>
            </Pressable>
          )}
          <Pressable onPress={closeCancelSheet} style={s.modalSecondaryBtn}>
            <Text style={s.modalSecondaryText}>{cancelTerms.canCancel ? "Keep Shipment" : "Close"}</Text>
          </Pressable>
        </View>
      </View>
    </Modal>
    </View>
  );
}

const s = StyleSheet.create({
  container:      { flex: 1, backgroundColor: CANVAS },
  hero:           { paddingHorizontal: 20, paddingTop: 52, paddingBottom: 20 },
  heroTitle:      { fontSize: 26, fontWeight: "700", color: "#FFF", fontFamily: "SpaceGrotesk-Bold" },
  heroSub:        { fontSize: 13, color: "rgba(255,255,255,0.4)", marginTop: 4 },

  filterRow:      { flexDirection: "row", gap: 8, paddingHorizontal: 16, marginBottom: 16 },
  filterTab:      { paddingHorizontal: 14, paddingVertical: 7, borderRadius: 20, borderWidth: 1, borderColor: BORDER, backgroundColor: GLASS },
  filterTabActive:{ borderColor: CYAN + "50", backgroundColor: CYAN + "0F" },
  filterTabText:  { fontSize: 12, fontFamily: "JetBrainsMono-Regular", color: "rgba(255,255,255,0.4)" },

  list:           { paddingHorizontal: 16, gap: 10 },
  boxOrders:      { flexDirection: "row", alignItems: "center", justifyContent: "space-between", minHeight: 44, marginHorizontal: 16, marginBottom: 12, paddingHorizontal: 14, borderRadius: 12, borderWidth: 1, borderColor: BORDER, backgroundColor: GLASS },
  boxOrdersText:  { fontSize: 14, color: "#FFF" },

  card:           { backgroundColor: GLASS, borderWidth: 1, borderColor: BORDER, borderRadius: 16, padding: 16, gap: 10 },
  cardHeader:     { flexDirection: "row", alignItems: "flex-start", gap: 10 },
  awb:            { fontSize: 15, fontFamily: "JetBrainsMono-Regular", color: "#FFF", fontWeight: "700", marginBottom: 4 },
  typeBadgeRow:   { flexDirection: "row" },
  typeBadge:      { flexDirection: "row", alignItems: "center", gap: 4, paddingHorizontal: 7, paddingVertical: 3, borderRadius: 6, borderWidth: 1 },
  typeBadgeLocal: { backgroundColor: "rgba(0,255,136,0.08)", borderColor: "rgba(0,255,136,0.2)" },
  typeBadgeIntl:  { backgroundColor: "rgba(168,85,247,0.08)", borderColor: "rgba(168,85,247,0.2)" },
  typeBadgeText:  { fontSize: 10, fontFamily: "JetBrainsMono-Regular" },
  statusChip:     { flexDirection: "row", alignItems: "center", gap: 4, paddingHorizontal: 9, paddingVertical: 5, borderRadius: 16, borderWidth: 1 },
  statusText:     { fontSize: 10, fontWeight: "600" },

  routeRow:       { flexDirection: "row", alignItems: "center", gap: 6 },
  routeCity:      { flex: 1, flexDirection: "row", alignItems: "center", gap: 5 },
  routeText:      { flex: 1, fontSize: 11, color: "rgba(255,255,255,0.45)", fontFamily: "JetBrainsMono-Regular" },

  metaRow:        { flexDirection: "row", alignItems: "center", gap: 8 },
  metaText:       { flex: 1, fontSize: 10, color: "rgba(255,255,255,0.25)", fontFamily: "JetBrainsMono-Regular" },
  codTag:         { paddingHorizontal: 7, paddingVertical: 3, borderRadius: 6, backgroundColor: "rgba(255,171,0,0.12)", borderWidth: 1, borderColor: "rgba(255,171,0,0.25)" },
  codTagText:     { fontSize: 10, fontFamily: "JetBrainsMono-Regular", color: AMBER },
  metaFee:        { fontSize: 13, fontFamily: "SpaceGrotesk-SemiBold" },

  etaRow:         { flexDirection: "row", alignItems: "center", gap: 5 },
  etaText:        { fontSize: 10, color: AMBER, fontFamily: "JetBrainsMono-Regular" },

  qrBtn:          { flexDirection: "row", alignItems: "center", gap: 8, borderWidth: 1, borderRadius: 10, paddingHorizontal: 12, paddingVertical: 9, marginTop: 4 },
  qrBtnText:      { flex: 1, fontSize: 12, fontFamily: "SpaceGrotesk-SemiBold" },

  emptyCard:      { marginHorizontal: 16, alignItems: "center", gap: 8, paddingVertical: 48 },
  emptyText:      { fontSize: 16, fontWeight: "600", color: "rgba(255,255,255,0.3)", fontFamily: "SpaceGrotesk-SemiBold" },
  emptySub:       { fontSize: 12, color: "rgba(255,255,255,0.2)", fontFamily: "JetBrainsMono-Regular", textAlign: "center" },

  // Cancel modal
  modalOverlay:      { flex: 1, backgroundColor: "rgba(0,0,0,0.85)", justifyContent: "flex-end" },
  modalSheet:        { backgroundColor: "#0A0E1A", borderTopLeftRadius: 24, borderTopRightRadius: 24, borderWidth: 1, borderColor: BORDER, padding: 28, paddingBottom: 48, alignItems: "center", gap: 14 },
  modalIconWrap:     { width: 64, height: 64, borderRadius: 20, alignItems: "center", justifyContent: "center", marginBottom: 4 },
  modalTitle:        { fontSize: 20, fontWeight: "700", color: "#FFF", fontFamily: "SpaceGrotesk-Bold", textAlign: "center" },
  modalBody:         { fontSize: 14, color: "rgba(255,255,255,0.5)", textAlign: "center", lineHeight: 20, paddingHorizontal: 8 },
  modalDetail:       { fontSize: 13, color: "rgba(255,255,255,0.6)", textAlign: "center", lineHeight: 18, paddingHorizontal: 8, fontVariant: ["tabular-nums"] },
  previewLoading:    { flexDirection: "row", alignItems: "center", gap: 10, paddingVertical: 8 },
  modalPrimaryBtn:   { width: "100%", borderRadius: 14, overflow: "hidden", marginTop: 6 },
  modalBtnInner:     { paddingVertical: 16, alignItems: "center", justifyContent: "center", borderRadius: 14 },
  modalBtnText:      { fontSize: 15, fontWeight: "700", color: "#FFF", fontFamily: "SpaceGrotesk-Bold" },
  modalSecondaryBtn: { paddingVertical: 12 },
  modalSecondaryText:{ fontSize: 14, color: "rgba(255,255,255,0.35)" },
});
