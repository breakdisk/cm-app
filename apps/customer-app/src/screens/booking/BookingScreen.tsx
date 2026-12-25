/**
 * Customer App — Booking Screen
 *
 * Simplified logic:
 *   - No manual Local/International toggle
 *   - Sender + Receiver both have: Name, Phone, Address, City, ZIP, Country
 *   - Sender has "Use My Location" → GPS → reverse geocode → fills Address, City, ZIP, Country
 *   - isIntl = senderCountry !== receiverCountry (auto-detected)
 *   - If isIntl → show freight mode (Sea/Air), box dimensions, declared value, passport step
 *   - The price is the server's (usePrice), asked again when the form changes
 *   - A box to the Philippines is booked with a partner's offer (useBoxOffers)
 *
 * Steps:
 *   Step 1 — Sender details (name, phone, address, city, zip, country, GPS)
 *   Step 2 — Receiver details (name, phone, address, city, zip, country)
 *   Step 3 — Package details (weight, description, COD; or box dims + declared value + freight if intl)
 *   Step 4 — Sender's passport (international only)
 *   Step 5 — Review & Confirm
 */
import React, { useState } from "react";
import { useNavigation } from "@react-navigation/native";
import { FadeInView } from '../../components/FadeInView';
import {
  View, Text, StyleSheet, ScrollView, Pressable, Image, ActivityIndicator,
  TextInput, Switch, KeyboardAvoidingView, Platform, Alert,
} from "react-native";
import { LinearGradient } from "expo-linear-gradient";
import { Ionicons } from "@expo/vector-icons";
import * as ImagePicker from "expo-image-picker";
import * as Location from "expo-location";
import * as priceService from "../../services/api/price";
import { usePrice } from "./usePrice";
import { PriceSummary } from "./PriceSummary";
import { useBoxOffers } from "./useBoxOffers";
import { PartnerOffers, SizeChips, transitText } from "./PartnerOffers";
import { usePoints } from "../../hooks/usePoints";
import { makeIdempotencyKey } from "../../utils/idempotency";
import { declaredValueCents } from "../../utils/validation";
import { useDispatch, useSelector } from "react-redux";
import { useNetInfo } from "@react-native-community/netinfo";
import { shipmentsActions } from "../../store";
import type { AppDispatch, RootState } from "../../store";
import { AwbQRCode } from "../../components/AwbQRCode";
import { DeliveryPinCard } from "../../components/DeliveryPinCard";
import Toast from "../../components/Toast";
import { keyboardOpen, useKeyboardHeight } from "../../hooks/useKeyboardHeight";
import * as shipmentsService from "../../services/api/shipments";
import { lookupByPostalCode, lookupByCity, type AddressCode } from "../../services/api/addresses";
import { getStoredCustomerId, getStoredToken } from "../../services/api/auth";
import { signOut } from "../../services/signOut";
import { getMyTenant } from "../../services/api/tenant";
import { savePendingShipment } from "../../db/sync";
import { usePassport } from "./usePassport";
import { COUNTRY_FOR_CURRENCY } from "../../services/api/move";
import { describeParcel, stillNeededLine, type ParcelPrefill } from "../move/parcelIntent";
import { hasPostalCodes } from "../move/intakeDetails";
import { B, BOOKING_GRAD } from "./bookingTheme";

// Colours and type come from the build's theme: the default build keeps its
// original palette; the Move build uses the Move tokens (see bookingTheme).
const CANVAS  = B.canvas;
const CYAN    = B.accent;
const GREEN   = B.local;
const AMBER   = B.amber;
const PURPLE  = B.intl;
const GLASS   = B.glass;
const BORDER  = B.border;

type FreightMode = "sea" | "air";

interface PieceEntry { weight: string; l: string; w: string; h: string; description: string; }

const SEA_DAYS = "30–45 days";
const AIR_DAYS = "5–10 days";

/** A typed side in whole centimetres, rounded up so a box never counts as smaller. */
function side(text: string): number | undefined {
  const cm = Math.ceil(parseFloat(text.replace(',', '.')));
  return cm > 0 ? cm : undefined;
}

interface Country { code: string; label: string; flag: string; }

const POPULAR_COUNTRIES: Country[] = [
  { code: "PH", label: "Philippines",    flag: "🇵🇭" },
  { code: "US", label: "United States",  flag: "🇺🇸" },
  { code: "CA", label: "Canada",         flag: "🇨🇦" },
  { code: "GB", label: "United Kingdom", flag: "🇬🇧" },
  { code: "IN", label: "India",          flag: "🇮🇳" },
  { code: "SA", label: "Saudi Arabia",   flag: "🇸🇦" },
  { code: "QA", label: "Qatar",          flag: "🇶🇦" },
  { code: "OM", label: "Oman",           flag: "🇴🇲" },
  { code: "KW", label: "Kuwait",         flag: "🇰🇼" },
  { code: "BH", label: "Bahrain",        flag: "🇧🇭" },
  { code: "AE", label: "United Arab Emirates", flag: "🇦🇪" },
];

const ALL_COUNTRIES: Country[] = [
  { code: "AU", label: "Australia",    flag: "🇦🇺" },
  { code: "AT", label: "Austria",      flag: "🇦🇹" },
  { code: "BE", label: "Belgium",      flag: "🇧🇪" },
  { code: "BR", label: "Brazil",       flag: "🇧🇷" },
  { code: "CN", label: "China",        flag: "🇨🇳" },
  { code: "DK", label: "Denmark",      flag: "🇩🇰" },
  { code: "EG", label: "Egypt",        flag: "🇪🇬" },
  { code: "FR", label: "France",       flag: "🇫🇷" },
  { code: "DE", label: "Germany",      flag: "🇩🇪" },
  { code: "GR", label: "Greece",       flag: "🇬🇷" },
  { code: "HK", label: "Hong Kong",    flag: "🇭🇰" },
  { code: "ID", label: "Indonesia",    flag: "🇮🇩" },
  { code: "IE", label: "Ireland",      flag: "🇮🇪" },
  { code: "IT", label: "Italy",        flag: "🇮🇹" },
  { code: "JP", label: "Japan",        flag: "🇯🇵" },
  { code: "JO", label: "Jordan",       flag: "🇯🇴" },
  { code: "KR", label: "South Korea",  flag: "🇰🇷" },
  { code: "LB", label: "Lebanon",      flag: "🇱🇧" },
  { code: "MY", label: "Malaysia",     flag: "🇲🇾" },
  { code: "MX", label: "Mexico",       flag: "🇲🇽" },
  { code: "NL", label: "Netherlands",  flag: "🇳🇱" },
  { code: "NZ", label: "New Zealand",  flag: "🇳🇿" },
  { code: "NO", label: "Norway",       flag: "🇳🇴" },
  { code: "PK", label: "Pakistan",     flag: "🇵🇰" },
  { code: "PT", label: "Portugal",     flag: "🇵🇹" },
  { code: "SG", label: "Singapore",    flag: "🇸🇬" },
  { code: "ZA", label: "South Africa", flag: "🇿🇦" },
  { code: "ES", label: "Spain",        flag: "🇪🇸" },
  { code: "SE", label: "Sweden",       flag: "🇸🇪" },
  { code: "CH", label: "Switzerland",  flag: "🇨🇭" },
  { code: "TW", label: "Taiwan",       flag: "🇹🇼" },
  { code: "TH", label: "Thailand",     flag: "🇹🇭" },
  { code: "TR", label: "Turkey",       flag: "🇹🇷" },
  { code: "VN", label: "Vietnam",      flag: "🇻🇳" },
].sort((a, b) => a.label.localeCompare(b.label));

const ALL_COUNTRY_LIST: Country[] = [...POPULAR_COUNTRIES, ...ALL_COUNTRIES];

// ── Country picker ──────────────────────────────────────────────────────────

function CountryPickerRN({ value, onChange, accent = CYAN }: {
  value: string;
  onChange: (code: string) => void;
  accent?: string;
}) {
  const [open,   setOpen]   = React.useState(false);
  const [search, setSearch] = React.useState("");

  const selected = ALL_COUNTRY_LIST.find(c => c.code === value);
  const q = search.toLowerCase();
  const filtPop  = POPULAR_COUNTRIES.filter(c => !q || c.label.toLowerCase().includes(q) || c.code.toLowerCase().includes(q));
  const filtRest = ALL_COUNTRIES.filter(c => !q || c.label.toLowerCase().includes(q) || c.code.toLowerCase().includes(q));

  return (
    <View>
      <Pressable onPress={() => setOpen(v => !v)} style={[s.inputWrap, { alignItems: "center" }]}>
        <Text style={{ fontSize: 16 }}>{selected?.flag ?? "🌐"}</Text>
        <Text style={[s.input, { color: B.ink, flex: 1 }]}>{selected?.label ?? "Select country"}</Text>
        <Text style={{ fontSize: 11, ...B.mono, color: "rgba(255,255,255,0.3)" }}>{selected?.code}</Text>
        <Ionicons name={open ? "chevron-up" : "chevron-down"} size={13} color="rgba(255,255,255,0.3)" />
      </Pressable>
      {open && (
        <FadeInView duration={150} style={s.countryPickerDrop}>
          <View style={s.countrySearchRow}>
            <Ionicons name="search-outline" size={13} color="rgba(255,255,255,0.3)" />
            <TextInput
              value={search}
              onChangeText={setSearch}
              placeholder="Search country..."
              placeholderTextColor="rgba(255,255,255,0.2)"
              style={s.countrySearchInput}
            />
            {search.length > 0 && (
              <Pressable onPress={() => setSearch("")}>
                <Ionicons name="close" size={13} color="rgba(255,255,255,0.3)" />
              </Pressable>
            )}
          </View>
          <ScrollView style={{ maxHeight: 220 }} nestedScrollEnabled>
            {filtPop.length > 0 && (
              <>
                {!search && <Text style={s.countryGroupLabel}>Common</Text>}
                {filtPop.map(c => (
                  <Pressable key={c.code} onPress={() => { onChange(c.code); setOpen(false); setSearch(""); }}
                    style={[s.countryOption, value === c.code && { backgroundColor: accent + "15" }]}>
                    <Text style={{ fontSize: 15 }}>{c.flag}</Text>
                    <Text style={[s.countryOptionText, value === c.code && { color: accent }]}>{c.label}</Text>
                    <Text style={s.countryCode}>{c.code}</Text>
                    {value === c.code && <Ionicons name="checkmark" size={12} color={accent} />}
                  </Pressable>
                ))}
              </>
            )}
            {!search && filtRest.length > 0 && (
              <>
                <View style={{ height: 1, backgroundColor: BORDER, marginHorizontal: 12, marginVertical: 4 }} />
                <Text style={s.countryGroupLabel}>All Countries</Text>
              </>
            )}
            {filtRest.map(c => (
              <Pressable key={c.code} onPress={() => { onChange(c.code); setOpen(false); setSearch(""); }}
                style={[s.countryOption, value === c.code && { backgroundColor: accent + "15" }]}>
                <Text style={{ fontSize: 15 }}>{c.flag}</Text>
                <Text style={[s.countryOptionText, value === c.code && { color: accent }]}>{c.label}</Text>
                <Text style={s.countryCode}>{c.code}</Text>
                {value === c.code && <Ionicons name="checkmark" size={12} color={accent} />}
              </Pressable>
            ))}
            {filtPop.length === 0 && filtRest.length === 0 && (
              <Text style={{ textAlign: "center", padding: 20, color: "rgba(255,255,255,0.2)", fontSize: 12 }}>
                No countries found
              </Text>
            )}
          </ScrollView>
        </FadeInView>
      )}
    </View>
  );
}

// ── Main screen ─────────────────────────────────────────────────────────────

export function BookingScreen({ route }: { route?: any }) {
  const dispatch      = useDispatch<AppDispatch>();
  const navigation    = useNavigation<any>();
  const authEmail     = useSelector((s: RootState) => s.auth.email);
  const { isConnected } = useNetInfo();
  const keyboard      = useKeyboardHeight();

  const [step, setStep] = useState(1);
  const [confirmedAwb, setConfirmedAwb]             = useState<string | null>(null);
  const [confirmedShipmentId, setConfirmedShipmentId] = useState<string | null>(null);
  const [isDemo, setIsDemo]             = useState(false);

  // Detect demo mode (no real JWT) on mount
  React.useEffect(() => {
    getStoredToken().then((t) => setIsDemo(!t));
  }, []);

  // Pre-populate the form: from QuoteScreen (sizes + freight mode), or from
  // the Move app's prompt and tiles (a parcel kind + whatever was said).
  // Only what was given is filled; every other field stays for the customer.
  const prefill = route?.params?.prefill as (Partial<ParcelPrefill> & {
    length_cm?: number; width_cm?: number; height_cm?: number; freight_mode?: FreightMode;
  }) | undefined;
  const parcelKindParam = prefill?.kind;
  // Opened inside the Move app's stack: no tab bar, so it needs its own back.
  const fromMove: boolean = !!route?.params?.fromMove;
  // Opened from a typed request (not a bare tile): say what was read.
  const fromPrompt: boolean = !!prefill?.kind && Object.keys(prefill).some((k) => k !== 'kind' && k !== 'description');
  // Opened from a photo: 'read' when the AI made it out, 'unread' when it
  // could not (AI down, no signal, a blurry shot) and the form is the backup.
  const photo = route?.params?.photo as { uri: string; status: 'read' | 'unread' } | undefined;
  React.useEffect(() => {
    if (!prefill) return;
    const desc = prefill.description ?? "";
    const count = Math.max(1, Math.min(prefill.pieces ?? 1, 20));
    if (prefill.weight_kg || prefill.length_cm || prefill.width_cm || prefill.height_cm || desc || count > 1) {
      const first: PieceEntry = {
        weight: prefill.weight_kg ? String(prefill.weight_kg) : "",
        l:      prefill.length_cm ? String(prefill.length_cm) : "",
        w:      prefill.width_cm  ? String(prefill.width_cm)  : "",
        h:      prefill.height_cm ? String(prefill.height_cm) : "",
        description: desc,
      };
      // A photo of three boxes is three pieces, each weighed on its own.
      setPieces([first, ...Array.from({ length: count - 1 }, () => ({ ...EMPTY_PIECE }))]);
    }
    if (prefill.from_name)  setSenderName(prefill.from_name);
    if (prefill.from_phone) setSenderPhone(prefill.from_phone);
    if (prefill.to_name)    setReceiverName(prefill.to_name);
    if (prefill.to_phone)   setReceiverPhone(prefill.to_phone);
    if (prefill.weight_kg) setWeight(String(prefill.weight_kg));
    if (desc) setDescription(count > 1 ? `${count} pieces · ${desc}` : desc);
    else if (count > 1) setDescription(`${count} pieces`);
    if (prefill.from_line) setSenderAddress(prefill.from_line);
    if (prefill.from_city) setSenderCity(prefill.from_city);
    if (prefill.to_line)   setReceiverAddress(prefill.to_line);
    if (prefill.to_city)   setReceiverCity(prefill.to_city);
    if (prefill.freight_mode) setFreightMode(prefill.freight_mode);

    if (!prefill.kind) {
      // QuoteScreen: the balikbayan quote is always to the Philippines.
      setReceiverCountry('PH');
      return;
    }
    if (prefill.kind === 'balikbayan') {
      setReceiverCountry('PH');
      setFreightMode(prefill.freight_mode ?? 'sea');
    }
    // A country written on the label wins over every default below.
    if (prefill.from_country) setSenderCountry(prefill.from_country);
    if (prefill.to_country)   setReceiverCountry(prefill.to_country);
    if (prefill.from_zip)     setSenderZip(prefill.from_zip);
    if (prefill.to_zip)       setReceiverZip(prefill.to_zip);
    // A parcel stays in the tenant's own country unless the customer says
    // otherwise: "Abu Dhabi to Dubai" for a UAE tenant is local, not PH → AE.
    let cancelled = false;
    getMyTenant()
      .then((t) => {
        const home = t.currency ? COUNTRY_FOR_CURRENCY[t.currency] : undefined;
        if (cancelled || !home) return;
        if (!prefill.from_country) setSenderCountry(home);
        if (prefill.kind !== 'balikbayan' && !prefill.to_country) setReceiverCountry(home);
      })
      .catch(() => {});
    return () => { cancelled = true; };
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  // Toast & loading
  const [toastMessage, setToastMessage] = useState("");
  const [toastType, setToastType]       = useState<"success" | "error" | "info">("info");
  const [toastVisible, setToastVisible] = useState(false);
  const [isLoading, setIsLoading]       = useState(false);
  const [locLoading, setLocLoading]     = useState(false);

  const showToast = (msg: string, type: "success" | "error" | "info") => {
    setToastMessage(msg); setToastType(type); setToastVisible(true);
  };

  // ── Step 1 — Sender
  const [senderName,    setSenderName]    = useState("");
  const [senderPhone,   setSenderPhone]   = useState("");
  const [senderAddress, setSenderAddress] = useState("");
  const [senderCity,    setSenderCity]    = useState("");
  const [senderZip,     setSenderZip]     = useState("");
  const [senderCountry, setSenderCountry] = useState("PH");
  const [pickupCoords,  setPickupCoords]  = useState<{ lat: number; lng: number } | null>(null);

  // ── Step 2 — Receiver
  const [receiverName,    setReceiverName]    = useState("");
  const [receiverPhone,   setReceiverPhone]   = useState("");
  const [receiverAddress, setReceiverAddress] = useState("");
  const [receiverCity,    setReceiverCity]    = useState("");
  const [receiverZip,     setReceiverZip]     = useState("");
  const [receiverCountry, setReceiverCountry] = useState("PH");
  /** Optional: from the address lookup, or typed when partners need it. */
  const [receiverProvince, setReceiverProvince] = useState("");

  // ── Address reference lookup (city/zip autofill + type-ahead) ────────────
  const [senderCitySuggestions,   setSenderCitySuggestions]   = React.useState<AddressCode[]>([]);
  const [receiverCitySuggestions, setReceiverCitySuggestions] = React.useState<AddressCode[]>([]);
  const senderCityTimer   = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const receiverCityTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const senderZipTimer    = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const receiverZipTimer  = React.useRef<ReturnType<typeof setTimeout> | null>(null);

  function onSenderZipChange(text: string) {
    setSenderZip(text);
    if (senderZipTimer.current) clearTimeout(senderZipTimer.current);
    if (text.length >= 3) {
      const country = senderCountry;
      senderZipTimer.current = setTimeout(async () => {
        const hits = await lookupByPostalCode(country, text);
        if (hits[0]) { setSenderCity(hits[0].city); setSenderCitySuggestions([]); }
      }, 500);
    }
  }

  function onReceiverZipChange(text: string) {
    setReceiverZip(text);
    if (receiverZipTimer.current) clearTimeout(receiverZipTimer.current);
    if (text.length >= 3) {
      const country = receiverCountry;
      receiverZipTimer.current = setTimeout(async () => {
        const hits = await lookupByPostalCode(country, text);
        if (hits[0]) {
          setReceiverCity(hits[0].city); setReceiverProvince(hits[0].state_province ?? "");
          setReceiverCitySuggestions([]);
        }
      }, 500);
    }
  }

  function onSenderCityChange(text: string) {
    setSenderCity(text);
    if (senderCityTimer.current) clearTimeout(senderCityTimer.current);
    if (text.length >= 2) {
      senderCityTimer.current = setTimeout(async () => {
        setSenderCitySuggestions(await lookupByCity(senderCountry, text));
      }, 400);
    } else {
      setSenderCitySuggestions([]);
    }
  }

  function onReceiverCityChange(text: string) {
    setReceiverCity(text);
    setReceiverProvince("");
    if (receiverCityTimer.current) clearTimeout(receiverCityTimer.current);
    if (text.length >= 2) {
      receiverCityTimer.current = setTimeout(async () => {
        setReceiverCitySuggestions(await lookupByCity(receiverCountry, text));
      }, 400);
    } else {
      setReceiverCitySuggestions([]);
    }
  }

  // ── Step 3 — Package
  const [weight,        setWeight]        = useState("");
  const [description,   setDescription]   = useState("");
  const [isCOD,         setIsCOD]         = useState(false);
  const [codAmount,     setCodAmount]      = useState("");
  const [isFragile,     setIsFragile]      = useState(false);
  // International extras — per-piece declarations
  const EMPTY_PIECE: PieceEntry = { weight: "", l: "", w: "", h: "", description: "" };
  const [pieces,        setPieces]        = useState<PieceEntry[]>([{ ...EMPTY_PIECE }]);
  const [declaredValue, setDeclaredValue] = useState("");
  const [freightMode,   setFreightMode]   = useState<FreightMode>("sea");

  // ── Pay Online (AE-region tenants only) ───────────────────────────────────
  // Eligibility is read from the tenant's actual billing currency
  // (GET /v1/tenants/me, fetched once per session — see the effect below),
  // not probed by firing a quote and inspecting whether it 422s.
  // `tenantCurrency` (undefined until read) decides it; `onlineQuote` is the
  // live-priced amount for whatever's currently in the form.
  const [payOnline,          setPayOnline]          = useState(false);
  const [onlineQuote,        setOnlineQuote]         = useState<{ amountCents: number; token: string } | null>(null);
  const [quoteLoading,       setQuoteLoading]        = useState(false);
  const [tenantCurrency,     setTenantCurrency]      = useState<string | null | undefined>(undefined);
  const payOnlineAvailable = tenantCurrency === 'AED';
  const quoteTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const bookingIdempotencyKey = React.useRef<string>(makeIdempotencyKey());

  // What was last sent, to tell a retry from an edited booking.
  const sentBody = React.useRef<string | null>(null);
  // The price the confirmation screen shows: the one the server booked at.
  const [bookedFee, setBookedFee] = useState<string | null>(null);
  // A refused booking: the price asked for is higher than the one shown.
  const [priceChange, setPriceChange] = useState<{ was: number; now: priceService.Price; key: string | null } | null>(null);

  // ── Loyalty
  const [redeemPoints, setRedeemPoints] = useState(false);
  const { points, reload: reloadPoints } = usePoints(navigation);

  // Auto-detect shipment type
  const isIntl   = senderCountry !== receiverCountry;
  const totalSteps = isIntl ? 5 : 4; // passport step only for international
  const accent   = isIntl ? PURPLE : CYAN;
  const accentAlt = isIntl ? PURPLE : GREEN;

  // ── Step 4 — the sender's passport (international only)
  const passport = usePassport(isIntl && step === 4, !!isConnected);

  // ── GPS ──────────────────────────────────────────────────────────────────

  async function useMyLocation() {
    setLocLoading(true);
    try {
      const { status } = await Location.requestForegroundPermissionsAsync();
      if (status !== "granted") {
        Alert.alert("Permission needed", "Allow location access so the driver can find you for pickup.");
        return;
      }
      const pos = await Location.getCurrentPositionAsync({ accuracy: Location.Accuracy.High });
      const { latitude, longitude } = pos.coords;
      setPickupCoords({ lat: latitude, lng: longitude });

      const geo = await Location.reverseGeocodeAsync({ latitude, longitude });
      if (geo.length > 0) {
        const g = geo[0];
        const street = [g.streetNumber, g.street].filter(Boolean).join(" ");
        if (street)        setSenderAddress(street);
        if (g.city)        setSenderCity(g.city);
        if (g.postalCode)  setSenderZip(g.postalCode);
        // Map expo's isoCountryCode to our country code
        if (g.isoCountryCode) setSenderCountry(g.isoCountryCode);
      }
      showToast("📍 Location captured — driver will navigate to your pin", "success");
    } catch {
      Alert.alert("Location error", "Could not get your location. Please enter address manually.");
    } finally {
      setLocLoading(false);
    }
  }

  // ── Passport ─────────────────────────────────────────────────────────────

  async function pickPassport() {
    const perm = await ImagePicker.requestMediaLibraryPermissionsAsync();
    if (!perm.granted) { Alert.alert("Permission needed", "Allow photo access to upload the passport."); return; }
    const result = await ImagePicker.launchImageLibraryAsync({ mediaTypes: ['images'] as any, quality: 0.85, allowsEditing: true, aspect: [4, 3] });
    if (!result.canceled && result.assets.length > 0) passport.pick(result.assets[0].uri);
  }

  async function takePassportPhoto() {
    if (Platform.OS === "web") { pickPassport(); return; }
    const perm = await ImagePicker.requestCameraPermissionsAsync();
    if (!perm.granted) { Alert.alert("Permission needed", "Allow camera access to photograph the passport."); return; }
    const result = await ImagePicker.launchCameraAsync({ quality: 0.85, allowsEditing: true, aspect: [4, 3] });
    if (!result.canceled) passport.pick(result.assets[0].uri);
  }

  // ── The price ─────────────────────────────────────────────────────────────
  // One set of inputs for the price and the booking, so they cannot differ.
  function parcelInputs() {
    const intlTotalGrams = Math.round(pieces.reduce((s, p) => s + parseFloat(p.weight || '0') * 1000, 0)) || 1000;
    return {
      service_type:  (isIntl ? (freightMode === 'sea' ? 'balikbayan' : 'express') : 'standard') as priceService.PriceRequest['service_type'],
      weight_grams:  isIntl ? intlTotalGrams : Math.round((parseFloat(weight) || 1) * 1000),
      pieces:        isIntl ? pieces.map(p => ({
        weight_grams: Math.round(parseFloat(p.weight || '0') * 1000),
        length_cm:    side(p.l),
        width_cm:     side(p.w),
        height_cm:    side(p.h),
        description:  p.description || undefined,
      })) : undefined,
      freight_mode:  isIntl ? freightMode : undefined,
      fragile:       !isIntl && isFragile,
    };
  }

  function priceRequest(): priceService.PriceRequest | null {
    const complete = isIntl ? pieces.every(p => p.weight.trim() !== '') : weight.trim() !== '';
    if (!complete) return null;
    const { pieces: boxes, ...inputs } = parcelInputs();
    return {
      ...inputs,
      pieces:        boxes?.map(p => ({ weight_grams: p.weight_grams })),
      origin:        { country_code: senderCountry || 'PH' },
      destination:   { country_code: receiverCountry || 'PH' },
      // A card quote is priced on its own and spends no points.
      redeem_points: redeemPoints && !!isConnected,
    };
  }

  const quoted = priceRequest();

  // ── Partner offers: a box to the Philippines, online only ────────────────
  const offerRequest: priceService.PriceRequest | null =
    quoted && isIntl && receiverCountry === 'PH' && step >= 3 && !confirmedAwb && !isDemo && isConnected !== false
      ? {
          ...quoted,
          redeem_points: false,
          pieces: parcelInputs().pieces?.map(({ description: _, ...box }) => box),
          origin: { ...quoted.origin, city: senderCity.trim() },
          destination: {
            ...quoted.destination,
            city: receiverCity.trim(),
            province: receiverProvince.trim() || receiverCity.trim(),
          },
        }
      : null;
  const offers = useBoxOffers(offerRequest);
  const partner = offers.chosen;
  const partnerChoice: priceService.PartnerChoice | undefined = partner
    ? { carrier_id: partner.carrier_id, origin_name: partner.origin_name, currency: partner.currency }
    : undefined;
  // A partner's box is not paid by card.
  const cardOn = payOnline && !partner;
  React.useEffect(() => { if (partner) setPayOnline(false); }, [partner]);

  // A card quote is priced on its own and spends no points.
  const redeem = !!quoted?.redeem_points && !cardOn;
  const priced: priceService.PriceRequest | null = !quoted || offers.blocked ? null
    : partnerChoice ? { ...offerRequest!, redeem_points: redeem, partner: partnerChoice }
    : { ...quoted, redeem_points: redeem };
  const server = usePrice(!confirmedAwb && step >= 3 && isConnected !== false ? priced : null);
  const offlineCents = !isConnected && quoted
    ? priceService.offlineFullPriceCents(quoted, tenantCurrency)
    : null;
  const card = cardOn ? onlineQuote : null;
  // What the customer is looking at, sent as `expected_fee_cents`.
  const shownCents = offlineCents ?? (cardOn ? card?.amountCents : server.price?.amount_cents);
  const currency = cardOn ? 'AED' : server.price?.currency ?? (tenantCurrency || 'PHP');
  const change = priceChange && priceChange.key === server.key ? priceChange : null;
  const noPrice = offers.blocked
    || (cardOn ? quoteLoading || !onlineQuote : !!isConnected && !isDemo && !server.price);
  const canRedeem = !!isConnected && !cardOn && !!points?.enabled && points.balance >= 100
    && currency === 'PHP';

  // ── Pay Online eligibility (AE-region tenants only) ───────────────────────
  // Fetched once per app session from GET /v1/tenants/me (cached at the API
  // layer — see services/api/tenant.ts). A failed fetch (offline, 5xx) just
  // leaves the toggle hidden; it never blocks the cash-on-pickup flow.
  React.useEffect(() => {
    let cancelled = false;
    getMyTenant()
      .then(tenant => { if (!cancelled) setTenantCurrency(tenant.currency ?? null); })
      .catch(() => {});
    return () => { cancelled = true; };
  }, []);

  // ── Pay Online quote ───────────────────────────────────────────────────────
  // Mirrors exactly how `handleBook` derives `service_type`/`weight_grams`/
  // `pieces` for `createShipment` below, so a quote can never be priced on
  // different inputs than the booking it's later attached to via
  // `quote_token`. Covers both the local/standard step and the
  // Balikbayan/international step (per-piece weights, sea vs. air).
  function deriveQuoteRequest(): shipmentsService.QuoteRequest | null {
    if (isIntl) {
      if (pieces.length === 0 || pieces.some(p => !p.weight.trim())) return null;
      const intlTotalGrams = Math.round(pieces.reduce((s, p) => s + parseFloat(p.weight || '0') * 1000, 0)) || 1000;
      return {
        service_type: freightMode === 'sea' ? 'balikbayan' : 'express',
        weight_grams: intlTotalGrams,
        pieces: pieces.map(p => ({ weight_grams: Math.round(parseFloat(p.weight || '0') * 1000) })),
      };
    }
    if (!weight.trim()) return null;
    return {
      service_type: 'standard',
      weight_grams: Math.round((parseFloat(weight) || 1) * 1000),
    };
  }

  React.useEffect(() => {
    if (quoteTimer.current) clearTimeout(quoteTimer.current);

    // Don't even try to price a quote for a tenant we already know isn't
    // AE-eligible — no more firing a request we know will 422.
    if (!payOnlineAvailable) {
      setOnlineQuote(null);
      return;
    }

    const req = deriveQuoteRequest();
    if (!req) {
      setOnlineQuote(null);
      return;
    }

    quoteTimer.current = setTimeout(async () => {
      setQuoteLoading(true);
      try {
        const quote = await shipmentsService.getShipmentQuote(req);
        setOnlineQuote({ amountCents: quote.amount_cents, token: quote.quote_token });
      } catch (error: any) {
        setOnlineQuote(null);
        // Only alarm the user if they'd actually opted in — a background
        // repricing failure while they haven't toggled Pay Online on should
        // stay silent.
        if (payOnline) {
          const apiMsg = error?.message ?? error?.data?.error?.message ?? error?.response?.data?.error?.message;
          showToast(apiMsg ?? "Couldn't get an online payment quote. Try again or pay on pickup instead.", "error");
        }
      } finally {
        setQuoteLoading(false);
      }
    }, 500);

    return () => { if (quoteTimer.current) clearTimeout(quoteTimer.current); };
    // Deliberately keyed on piece *weights* (joined), not the `pieces` array
    // itself — editing a box's description/dimensions doesn't change the
    // price, so it shouldn't re-trigger a quote fetch.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [weight, isIntl, payOnline, payOnlineAvailable, freightMode, pieces.map(p => p.weight).join('|')]);

  // ── Booking submission ────────────────────────────────────────────────────

  /** `accepted`: the higher price the customer has just confirmed. */
  async function handleBook(accepted?: priceService.Price) {
    const expected = accepted?.amount_cents ?? shownCents;
    if (offers.blocked || (noPrice && !accepted)) return;
    setPriceChange(null);
    setIsLoading(true);
    try {
      const token = await getStoredToken();
      if (!token) {
        Alert.alert(
          "Session expired",
          "You're in demo mode. Log out and sign in with your phone number to book shipments.",
          [
            { text: "Log out", style: "destructive", onPress: () => signOut(dispatch) },
            { text: "Cancel", style: "cancel" },
          ]
        );
        return;
      }
      // Online, a box is booked only once the passport is with the server.
      if (isIntl && !passport.ready) {
        setStep(4);
        showToast("Send your passport before booking.", "error");
        return;
      }
      const storedCustomerId = await getStoredCustomerId();

      const senderCountryLabel = ALL_COUNTRY_LIST.find(c => c.code === senderCountry)?.label ?? senderCountry;
      const receiverCountryLabel = ALL_COUNTRY_LIST.find(c => c.code === receiverCountry)?.label ?? receiverCountry;

      const origin = `${senderAddress}, ${senderCity} ${senderZip}, ${senderCountryLabel}${pickupCoords ? ` [GPS:${pickupCoords.lat.toFixed(6)},${pickupCoords.lng.toFixed(6)}]` : ""}`;
      const destination = `${receiverAddress}, ${receiverCity} ${receiverZip}, ${receiverCountryLabel}`;

      const intlDesc = pieces.map(p => p.description).filter(Boolean).join(', ') || 'Balikbayan Box';

      // One request for both paths: offline it is stored and replayed as it is.
      const request: shipmentsService.CreateShipmentRequest = {
        customer_name:  receiverName,
        customer_phone: receiverPhone,
        customer_email: authEmail ?? undefined,
        origin: {
          line1:        senderAddress,
          city:         senderCity,
          province:     senderCity,
          postal_code:  senderZip || '0000',
          country_code: senderCountry || 'PH',
        },
        destination: {
          line1:        receiverAddress,
          city:         receiverCity,
          province:     (partner && receiverProvince.trim()) || receiverCity,
          postal_code:  receiverZip || '0000',
          country_code: receiverCountry || 'PH',
        },
        ...parcelInputs(),
        redeem_points: redeem,
        // Never queued: a partner's price cannot be checked offline.
        ...(isConnected && partnerChoice ? { partner: partnerChoice } : {}),
        description:   isIntl ? intlDesc : (description || 'Parcel'),
        cod_amount_cents:     isCOD && !isIntl ? Math.round(parseInt(codAmount || '0') * 100) : undefined,
        // Only a box declares one, and it is the sender's figure, never the fee:
        // the server insures it and caps cash on delivery with it.
        declared_value_cents: isIntl ? declaredValueCents(declaredValue) ?? undefined : undefined,
        quote_token: card?.token,
      };

      // The same booking again (answer lost) keeps its key, so the server
      // answers with the first one. An edited booking, or a confirmed new
      // price, is a new attempt. The price and card token are not the booking.
      const body = JSON.stringify({ ...request, quote_token: !!request.quote_token });
      if (accepted || (sentBody.current !== null && sentBody.current !== body)) {
        bookingIdempotencyKey.current = makeIdempotencyKey();
      }
      sentBody.current = body;
      request.idempotency_key = bookingIdempotencyKey.current;
      request.expected_fee_cents = expected;

      if (!isConnected) {
        // A card checkout cannot be queued: its price token expires, and there
        // would be no page to pay on when it was sent later.
        if (request.quote_token) {
          showToast("Paying online needs a connection. Turn off Pay Online to save this booking.", "error");
          return;
        }
        await savePendingShipment(storedCustomerId, {
          origin, destination,
          recipientName: receiverName,
          recipientPhone: receiverPhone,
          weight: isIntl
            ? pieces.reduce((s, p) => s + (parseFloat(p.weight || '0') || 0), 0) || 1
            : parseFloat(weight) || 1,
          type: isIntl ? "international" : "local",
          fee: (expected ?? 0) / 100,
          currency,
          codAmount: isCOD && !isIntl ? parseInt(codAmount) : undefined,
        }, request, isIntl ? passport.queued : undefined);
        passport.reset();
        const tempAwb = `OFFLINE-${Math.random().toString(36).substring(2, 10).toUpperCase()}`;
        setConfirmedAwb(tempAwb);
        showToast("Saved offline. Will sync when online.", "info");
        return;
      }

      const response = await shipmentsService.createShipment(request);

      if (response.checkout_url) {
        navigation.navigate('PaymentWebView', {
          checkoutUrl: response.checkout_url,
          shipmentId: response.id,
        });
        return; // the pending screen owns the flow from here
      }

      const feeCents = response.fee_cents ?? expected;
      const feeCurrency = response.fee_currency ?? currency;
      setBookedFee(feeCents === undefined ? null : priceService.money(feeCents, feeCurrency));

      const now = new Date();
      const bookedAt = now.toLocaleDateString("en-PH", { month: "short", day: "numeric", year: "numeric", hour: "2-digit", minute: "2-digit" });
      const eta = isIntl
        ? (partner ? transitText(partner.transit_days) : freightMode === "sea" ? SEA_DAYS : AIR_DAYS)
        : now.toLocaleDateString("en-PH", { month: "short", day: "numeric", year: "numeric" });

      const intlWeightStr = isIntl
        ? pieces.reduce((s, p) => s + parseFloat(p.weight || '0'), 0).toFixed(1)
        : undefined;
      const intlDescStore = pieces.map(p => p.description).filter(Boolean).join(', ') || "Balikbayan Box";
      dispatch(shipmentsActions.addShipment({
        id: response.id,
        awb: response.awb ?? response.tracking_number,
        type: isIntl ? "international" : "local",
        status: "confirmed",
        origin, destination,
        destCountry: isIntl ? receiverCountry : undefined,
        recipientName: receiverName,
        recipientPhone: receiverPhone,
        description: isIntl ? intlDescStore : (description || "Parcel"),
        weight: isIntl ? intlWeightStr : (weight || undefined),
        isCOD: isCOD && !isIntl,
        codAmount: isCOD && !isIntl ? codAmount : undefined,
        freightMode: isIntl ? freightMode : undefined,
        bookedAt, estimatedDelivery: eta,
        totalFee: (feeCents ?? 0) / 100,
      }));
      reloadPoints();

      setConfirmedAwb(response.awb);
      setConfirmedShipmentId(response.id);
      showToast(response.discounts_unavailable ? "Booked. Discounts are not available right now." : "Booked!", "success");
    } catch (error: any) {
      const price = priceService.changedPrice(error);
      // Another currency than the offer's: the offers are out of date too.
      if (price && partner && price.currency !== partner.currency) {
        showToast("Prices changed. Please check the partner offers again.", "error");
        offers.retry();
        return;
      }
      if (price) {
        setPriceChange({ was: expected ?? 0, now: price, key: server.key });
        server.accept(price);
        return;
      }
      const status = error?.status ?? error?.response?.status;
      // Refused with a partner: the offer may be gone, so ask again.
      if (status === 409 && partner) {
        showToast(error?.message ?? "This partner can't take the booking. Please check the offers again.", "error");
        offers.retry();
        return;
      }
      const apiMsg = error?.data?.error?.message
        ?? error?.data?.message
        ?? error?.response?.data?.error?.message
        ?? error?.response?.data?.message
        ?? error?.message;
      const friendly = status === 401
        ? "Your session expired. Please log out and sign in again."
        : status === 403
          ? "You don't have permission to book shipments."
          : status === 422 || status === 400
            ? `Validation failed: ${apiMsg ?? "check your inputs"}`
            : apiMsg ?? "Failed to book shipment.";
      showToast(friendly, "error");
    } finally {
      setIsLoading(false);
    }
  }

  function handleBookAnother() {
    setConfirmedAwb(null); setConfirmedShipmentId(null); setStep(1);
    setSenderName(""); setSenderPhone(""); setSenderAddress(""); setSenderCity(""); setSenderZip(""); setSenderCountry("PH"); setPickupCoords(null);
    setReceiverName(""); setReceiverPhone(""); setReceiverAddress(""); setReceiverCity(""); setReceiverZip(""); setReceiverCountry("PH");
    setWeight(""); setDescription(""); setIsCOD(false); setCodAmount(""); setIsFragile(false);
    setPieces([{ weight: "", l: "", w: "", h: "", description: "" }]); setDeclaredValue(""); setFreightMode("sea");
    passport.reset(); offers.reset(); setReceiverProvince(""); setRedeemPoints(false); setPriceChange(null); setBookedFee(null);
    sentBody.current = null;
    // payOnlineAvailable is session/tenant-scoped (from GET /v1/tenants/me),
    // not per-booking — leave it as-is so the toggle doesn't flicker away.
    setPayOnline(false); setOnlineQuote(null);
    bookingIdempotencyKey.current = makeIdempotencyKey();
  }

  // ── Validation per step ───────────────────────────────────────────────────

  const canStep1 = senderName.trim().length >= 1 && senderPhone.trim().length >= 7 && senderAddress.trim().length >= 5 && senderCity.trim().length >= 2 && (senderZip.trim().length >= 1 || !hasPostalCodes(senderCountry));
  const canStep2 = receiverName.trim().length >= 1 && receiverPhone.trim().length >= 7 && receiverAddress.trim().length >= 5 && receiverCity.trim().length >= 2 && (receiverZip.trim().length >= 1 || !hasPostalCodes(receiverCountry));
  const canStep3 = isIntl
    ? pieces.length > 0 && pieces.every(p => p.weight.trim() !== '') && declaredValueCents(declaredValue) !== null
    : weight.trim() !== '';

  // Step numbers for review
  const reviewStep = isIntl ? 5 : 4;
  const passportStep = 4; // only reached when isIntl

  // ── Helpers ───────────────────────────────────────────────────────────────

  const senderCountryInfo   = ALL_COUNTRY_LIST.find(c => c.code === senderCountry);
  const receiverCountryInfo = ALL_COUNTRY_LIST.find(c => c.code === receiverCountry);

  function BackBtn({ to }: { to: number }) {
    return (
      <Pressable onPress={() => setStep(to)} style={({ pressed }) => [s.btn, { flex: 0.4, opacity: pressed ? 0.7 : 1 }]}>
        <View style={[s.btnGradient, { backgroundColor: GLASS }]}>
          <Text style={[s.btnText, { color: "rgba(255,255,255,0.6)" }]}>← Back</Text>
        </View>
      </Pressable>
    );
  }

  // ── Render ────────────────────────────────────────────────────────────────

  return (
    <KeyboardAvoidingView style={{ flex: 1, backgroundColor: CANVAS }} behavior={Platform.OS === "ios" ? "padding" : undefined}>
      {/* Android draws edge-to-edge, so the window no longer shrinks for the
          keyboard: the list ends at the keyboard's top instead, and the field
          being typed in scrolls into view rather than sitting under the keys. */}
      <ScrollView
        style={{ marginBottom: keyboard }}
        contentContainerStyle={{ paddingBottom: keyboardOpen(keyboard) ? 24 : 40 }}
        keyboardShouldPersistTaps="handled"
      >

        {/* Hero */}
        {!confirmedAwb && (
          <LinearGradient
            colors={isIntl ? [B.intlA(0.12), "transparent"] : [B.accentA(0.10), "transparent"]}
            style={s.hero}
          >
            <FadeInView fromY={-12}>
              {fromMove && (
                <Pressable
                  onPress={() => (step > 1 ? setStep(step - 1) : navigation.goBack())}
                  accessibilityRole="button"
                  accessibilityLabel={step > 1 ? "Previous step" : "Back"}
                  hitSlop={10}
                  style={s.heroBack}
                >
                  <Ionicons name="chevron-back" size={20} color={B.ink} />
                </Pressable>
              )}
              <Text style={s.heroTitle}>{parcelKindParam ? `Send ${parcelKindParam === 'parcel' ? 'a parcel' : parcelKindParam === 'document' ? 'documents' : 'a balikbayan box'}` : "New Shipment"}</Text>
              <Text style={s.heroSub}>Step {step} of {totalSteps}</Text>
            </FadeInView>
          </LinearGradient>
        )}

        {/* What the Move app's prompt already gave, and what is still to fill in */}
        {photo && prefill?.kind && step === 1 && !confirmedAwb && (
          <FadeInView delay={20} fromY={-8} style={s.prefillNote}>
            <Image source={{ uri: photo.uri }} style={s.prefillThumb} accessibilityLabel="The photo you took" />
            <View style={{ flex: 1 }}>
              <Text style={s.prefillTitle}>
                {photo.status === 'read'
                  ? `From your photo: ${describeParcel({ ...prefill, kind: prefill.kind })}`
                  : "Couldn't read the photo just now"}
              </Text>
              <Text style={s.prefillBody}>
                {photo.status === 'read'
                  ? `Check the names and numbers it filled in. ${stillNeededLine({ ...prefill, kind: prefill.kind })}`.trim()
                  : "Fill in the details below — nothing was guessed."}
              </Text>
            </View>
          </FadeInView>
        )}

        {!photo && fromPrompt && prefill?.kind && step === 1 && !confirmedAwb && (
          <FadeInView delay={20} fromY={-8} style={s.prefillNote}>
            <Ionicons name="sparkles-outline" size={15} color={CYAN} />
            <View style={{ flex: 1 }}>
              <Text style={s.prefillTitle}>From your message: {describeParcel({ ...prefill, kind: prefill.kind })}</Text>
              {!!stillNeededLine({ ...prefill, kind: prefill.kind }) && (
                <Text style={s.prefillBody}>{stillNeededLine({ ...prefill, kind: prefill.kind })}</Text>
              )}
            </View>
          </FadeInView>
        )}

        {/* Demo-mode banner — no real JWT, booking will be rejected */}
        {isDemo && !confirmedAwb && (
          <FadeInView fromY={-8} style={s.demoBanner}>
            <Ionicons name="warning-outline" size={16} color={B.danger} />
            <View style={{ flex: 1 }}>
              <Text style={s.demoBannerTitle}>Demo mode — bookings disabled</Text>
              <Text style={s.demoBannerBody}>
                Sign in with your real phone number and provider code to book shipments.
              </Text>
            </View>
            <Pressable
              onPress={() => signOut(dispatch)}
              style={s.demoBannerBtn}
            >
              <Text style={s.demoBannerBtnText}>Log out</Text>
            </Pressable>
          </FadeInView>
        )}

        {/* Auto-detected type badge */}
        {!confirmedAwb && (
          <FadeInView delay={40} fromY={-8} style={s.typeBadgeWrap}>
            <View style={[s.typeBadge, isIntl ? s.typeBadgeIntl : s.typeBadgeLocal]}>
              <Ionicons name={isIntl ? "globe-outline" : "home-outline"} size={13} color={isIntl ? PURPLE : GREEN} />
              <Text style={[s.typeBadgeText, { color: isIntl ? PURPLE : GREEN }]}>
                {isIntl ? `International · ${senderCountryInfo?.flag ?? ""} → ${receiverCountryInfo?.flag ?? ""}` : "Local Delivery"}
              </Text>
            </View>
          </FadeInView>
        )}

        {/* Step progress dots */}
        {!confirmedAwb && (
          <View style={s.stepRow}>
            {Array.from({ length: totalSteps }, (_, i) => i + 1).map(n => (
              <View key={n} style={[s.stepDot, {
                backgroundColor: n < step ? (B.stepDone ?? accentAlt) : n === step ? accent : BORDER,
              }]} />
            ))}
          </View>
        )}

        {/* ── STEP 1 — Sender ──────────────────────────────────────────── */}
        {!confirmedAwb && step === 1 && (
          <FadeInView fromY={16} style={s.card}>

            <View style={s.sectionHeader}>
              <Ionicons name="navigate-circle-outline" size={15} color={CYAN} />
              <Text style={[s.sectionHeading, { color: CYAN }]}>Sender / Pickup</Text>
            </View>

            {/* GPS button */}
            <Pressable onPress={useMyLocation} disabled={locLoading} style={[s.gpsBtn, pickupCoords && s.gpsBtnActive]}>
              <Ionicons name={pickupCoords ? "location" : "locate-outline"} size={16} color={pickupCoords ? GREEN : CYAN} />
              <Text style={[s.gpsBtnText, pickupCoords && { color: GREEN }]}>
                {locLoading ? "Getting location…" : pickupCoords ? `📍 GPS pin saved (${pickupCoords.lat.toFixed(4)}, ${pickupCoords.lng.toFixed(4)})` : "Use My Current Location"}
              </Text>
              {pickupCoords && (
                <Pressable onPress={() => setPickupCoords(null)} hitSlop={8}>
                  <Ionicons name="close-circle" size={15} color="rgba(255,255,255,0.3)" />
                </Pressable>
              )}
            </Pressable>

            <TextInput value={senderName} onChangeText={setSenderName}
              placeholder="Sender's Full Name *" placeholderTextColor="rgba(255,255,255,0.2)" style={s.fieldInput} />

            <TextInput value={senderPhone} onChangeText={setSenderPhone}
              placeholder="Sender's Phone Number *" placeholderTextColor="rgba(255,255,255,0.2)"
              style={s.fieldInput} keyboardType="phone-pad" />

            <TextInput value={senderAddress} onChangeText={setSenderAddress}
              placeholder="Street Address *" placeholderTextColor="rgba(255,255,255,0.2)" style={s.fieldInput} />

            <View style={s.rowInputs}>
              <TextInput value={senderCity} onChangeText={onSenderCityChange}
                placeholder="City *" placeholderTextColor="rgba(255,255,255,0.2)"
                style={[s.fieldInput, { flex: 1 }]} />
              <TextInput value={senderZip} onChangeText={onSenderZipChange}
                placeholder="ZIP *" placeholderTextColor="rgba(255,255,255,0.2)"
                style={[s.fieldInput, { flex: 0.7 }]} keyboardType="number-pad" maxLength={10} />
            </View>
            {senderCitySuggestions.length > 0 && (
              <ScrollView horizontal showsHorizontalScrollIndicator={false}
                style={{ marginTop: -4, marginBottom: 4 }} keyboardShouldPersistTaps="handled">
                {senderCitySuggestions.map((item) => (
                  <Pressable key={`${item.postal_code}-${item.city}`}
                    onPress={() => { setSenderCity(item.city); setSenderZip(item.postal_code); setSenderCitySuggestions([]); }}
                    style={{ backgroundColor: B.accentA(0.08), borderWidth: 1, borderColor: B.accentA(0.2), borderRadius: 20, paddingHorizontal: 12, paddingVertical: 6, marginRight: 6 }}>
                    <Text style={{ color: CYAN, fontSize: 12, ...B.mono }}>
                      {item.city}  {item.postal_code}
                    </Text>
                  </Pressable>
                ))}
              </ScrollView>
            )}

            <Text style={s.label}>Country</Text>
            <CountryPickerRN value={senderCountry} onChange={setSenderCountry} accent={CYAN} />

            <Pressable onPress={() => setStep(2)} disabled={!canStep1}
              style={({ pressed }) => [s.btn, { opacity: pressed || !canStep1 ? 0.5 : 1, marginTop: 8 }]}>
              <LinearGradient colors={BOOKING_GRAD.primary} start={{ x: 0, y: 0 }} end={{ x: 1, y: 0 }} style={s.btnGradient}>
                <Text style={s.btnText}>Next →</Text>
              </LinearGradient>
            </Pressable>
          </FadeInView>
        )}

        {/* ── STEP 2 — Receiver ────────────────────────────────────────── */}
        {!confirmedAwb && step === 2 && (
          <FadeInView fromY={16} style={s.card}>

            <View style={s.sectionHeader}>
              <Ionicons name="location-outline" size={15} color={accentAlt} />
              <Text style={[s.sectionHeading, { color: accentAlt }]}>Receiver / Delivery</Text>
            </View>

            <TextInput value={receiverName} onChangeText={setReceiverName}
              placeholder="Receiver's Full Name *" placeholderTextColor="rgba(255,255,255,0.2)" style={s.fieldInput} />

            <TextInput value={receiverPhone} onChangeText={setReceiverPhone}
              placeholder="Receiver's Phone Number *" placeholderTextColor="rgba(255,255,255,0.2)"
              style={s.fieldInput} keyboardType="phone-pad" />

            <TextInput value={receiverAddress} onChangeText={setReceiverAddress}
              placeholder="Street Address *" placeholderTextColor="rgba(255,255,255,0.2)" style={s.fieldInput} />

            <View style={s.rowInputs}>
              <TextInput value={receiverCity} onChangeText={onReceiverCityChange}
                placeholder="City *" placeholderTextColor="rgba(255,255,255,0.2)"
                style={[s.fieldInput, { flex: 1 }]} />
              <TextInput value={receiverZip} onChangeText={onReceiverZipChange}
                placeholder="ZIP *" placeholderTextColor="rgba(255,255,255,0.2)"
                style={[s.fieldInput, { flex: 0.7 }]} keyboardType="number-pad" maxLength={10} />
            </View>
            {receiverCitySuggestions.length > 0 && (
              <ScrollView horizontal showsHorizontalScrollIndicator={false}
                style={{ marginTop: -4, marginBottom: 4 }} keyboardShouldPersistTaps="handled">
                {receiverCitySuggestions.map((item) => (
                  <Pressable key={`${item.postal_code}-${item.city}`}
                    onPress={() => { setReceiverProvince(item.state_province ?? ""); setReceiverCity(item.city); setReceiverZip(item.postal_code); setReceiverCitySuggestions([]); }}
                    style={{ backgroundColor: B.intlA(0.08), borderWidth: 1, borderColor: B.intlA(0.2), borderRadius: 20, paddingHorizontal: 12, paddingVertical: 6, marginRight: 6 }}>
                    <Text style={{ color: PURPLE, fontSize: 12, ...B.mono }}>
                      {item.city}  {item.postal_code}
                    </Text>
                  </Pressable>
                ))}
              </ScrollView>
            )}

            <Text style={s.label}>Country</Text>
            <CountryPickerRN value={receiverCountry} onChange={setReceiverCountry} accent={accentAlt} />

            {/* International auto-detected hint */}
            {isIntl && (
              <FadeInView duration={250} style={s.intlHint}>
                <Ionicons name="globe-outline" size={14} color={PURPLE} />
                <Text style={s.intlHintText}>
                  Detected: <Text style={{ color: PURPLE, fontWeight: "600" }}>International Shipment</Text> — freight mode and customs docs will be requested next.
                </Text>
              </FadeInView>
            )}

            <View style={{ flexDirection: "row", gap: 10, marginTop: 8 }}>
              <BackBtn to={1} />
              <Pressable onPress={() => setStep(3)} disabled={!canStep2}
                style={({ pressed }) => [s.btn, { flex: 1, opacity: pressed || !canStep2 ? 0.5 : 1 }]}>
                <LinearGradient colors={isIntl ? BOOKING_GRAD.intl : BOOKING_GRAD.primary}
                  start={{ x: 0, y: 0 }} end={{ x: 1, y: 0 }} style={s.btnGradient}>
                  <Text style={s.btnText}>Next →</Text>
                </LinearGradient>
              </Pressable>
            </View>
          </FadeInView>
        )}

        {/* ── STEP 3 — Package (local) ──────────────────────────────────── */}
        {!confirmedAwb && step === 3 && !isIntl && (
          <FadeInView fromY={16} style={s.card}>
            <Text style={s.cardTitle}>Package Details</Text>

            <Text style={s.label}>Weight (kg)</Text>
            <View style={s.inputWrap}>
              <Ionicons name="scale-outline" size={16} color="rgba(255,255,255,0.3)" />
              <TextInput value={weight} onChangeText={setWeight} placeholder="e.g. 1.5"
                placeholderTextColor="rgba(255,255,255,0.2)" style={s.input} keyboardType="decimal-pad" />
            </View>

            <Text style={s.label}>Package Description</Text>
            <View style={s.inputWrap}>
              <Ionicons name="cube-outline" size={16} color="rgba(255,255,255,0.3)" />
              <TextInput value={description} onChangeText={setDescription} placeholder="e.g. Electronics, Clothes"
                placeholderTextColor="rgba(255,255,255,0.2)" style={s.input} />
            </View>

            <View style={s.toggleRow}>
              <View style={{ flex: 1 }}>
                <Text style={s.toggleLabel}>Cash on Delivery (COD)</Text>
                <Text style={s.toggleSub}>Recipient pays on delivery</Text>
              </View>
              <Switch value={isCOD} onValueChange={setIsCOD}
                trackColor={{ false: BORDER, true: AMBER + "60" }} thumbColor={isCOD ? AMBER : "rgba(255,255,255,0.3)"} />
            </View>
            {isCOD && (
              <View style={[s.inputWrap, { marginTop: 0 }]}>
                <Text style={[s.input, { color: AMBER, flexGrow: 0 }]}>₱</Text>
                <TextInput value={codAmount} onChangeText={setCodAmount} placeholder="0.00"
                  placeholderTextColor="rgba(255,171,0,0.3)" style={[s.input, { color: AMBER }]} keyboardType="decimal-pad" />
              </View>
            )}

            <View style={s.toggleRow}>
              <View style={{ flex: 1 }}>
                <Text style={s.toggleLabel}>Fragile Item</Text>
                <Text style={s.toggleSub}>Handle with care (extra charge)</Text>
              </View>
              <Switch value={isFragile} onValueChange={setIsFragile}
                trackColor={{ false: BORDER, true: CYAN + "60" }} thumbColor={isFragile ? CYAN : "rgba(255,255,255,0.3)"} />
            </View>

            {/* AE-region tenants only — see the tenant-currency effect above. */}
            {payOnlineAvailable && (
              <View style={s.toggleRow}>
                <View style={{ flex: 1 }}>
                  <Text style={s.toggleLabel}>Pay Online</Text>
                  <Text style={s.toggleSub}>
                    {quoteLoading
                      ? "Getting live price…"
                      : onlineQuote
                        ? `Pay AED ${(onlineQuote.amountCents / 100).toFixed(2)} now by card`
                        : "Pay the shipping fee now instead of at pickup"}
                  </Text>
                </View>
                <Switch value={payOnline} onValueChange={setPayOnline}
                  trackColor={{ false: BORDER, true: GREEN + "60" }} thumbColor={payOnline ? GREEN : "rgba(255,255,255,0.3)"} />
              </View>
            )}

            <View style={{ flexDirection: "row", gap: 10 }}>
              <BackBtn to={2} />
              <Pressable onPress={() => setStep(reviewStep)} disabled={!canStep3}
                style={({ pressed }) => [s.btn, { flex: 1, opacity: pressed || !canStep3 ? 0.5 : 1 }]}>
                <LinearGradient colors={BOOKING_GRAD.primary} start={{ x: 0, y: 0 }} end={{ x: 1, y: 0 }} style={s.btnGradient}>
                  <Text style={s.btnText}>Review →</Text>
                </LinearGradient>
              </Pressable>
            </View>
          </FadeInView>
        )}

        {/* ── STEP 3 — Package (international / Balikbayan) ────────────── */}
        {!confirmedAwb && step === 3 && isIntl && (
          <FadeInView fromY={16} style={s.card}>
            <Text style={s.cardTitle}>Box Details</Text>

            {/* Live fee estimate */}
            <View style={s.feeSummaryRow}>
              <Ionicons name="calculator-outline" size={14} color={PURPLE} />
              <Text style={s.feeSummaryText}>
                {pieces.length} box{pieces.length > 1 ? 'es' : ''}
                {shownCents !== undefined && offlineCents === null
                  ? ` · ${priceService.money(shownCents, currency)}`
                  : server.loading ? ' · checking price…' : ''}
              </Text>
            </View>

            {/* Pre-fill banner from QuoteScreen */}
            {route?.params?.prefill && (
              <FadeInView duration={250} style={[s.intlHint, { borderColor: B.localA(0.25), backgroundColor: B.localA(0.06) }]}>
                <Ionicons name="checkmark-circle-outline" size={14} color={GREEN} />
                <Text style={[s.intlHintText, { color: B.localA(0.8) }]}>
                  Dimensions pre-filled from your quote. Review and adjust if needed.
                </Text>
              </FadeInView>
            )}

            {/* Per-piece cards */}
            {pieces.map((piece, idx) => (
              <View key={idx} style={s.pieceCard}>
                <View style={s.pieceCardHeader}>
                  <Text style={s.pieceCardTitle}>Box {idx + 1} of {pieces.length}</Text>
                  {pieces.length > 1 && (
                    <Pressable onPress={() => setPieces(pieces.filter((_, i) => i !== idx))} hitSlop={8}>
                      <Ionicons name="close-circle" size={18} color="rgba(255,255,255,0.3)" />
                    </Pressable>
                  )}
                </View>

                <Text style={s.label}>Weight (kg) *</Text>
                <View style={s.inputWrap}>
                  <Ionicons name="scale-outline" size={16} color="rgba(255,255,255,0.3)" />
                  <TextInput
                    value={piece.weight}
                    onChangeText={v => setPieces(pieces.map((p, i) => i === idx ? { ...p, weight: v } : p))}
                    placeholder="e.g. 20.5"
                    placeholderTextColor="rgba(255,255,255,0.2)"
                    style={s.input}
                    keyboardType="decimal-pad"
                  />
                </View>

                <Text style={s.label}>Dimensions (cm) — Optional</Text>
                <SizeChips box={idx + 1} sides={piece} onPick={({ dims_cm: [l, w, h] }) =>
                  setPieces(pieces.map((p, i) => i === idx ? { ...p, l: String(l), w: String(w), h: String(h) } : p))} />
                <View style={{ flexDirection: "row", gap: 8 }}>
                  {(["l", "w", "h"] as const).map((dim, di) => (
                    <View key={dim} style={[s.inputWrap, { flex: 1 }]}>
                      <TextInput
                        value={piece[dim]}
                        onChangeText={v => setPieces(pieces.map((p, i) => i === idx ? { ...p, [dim]: v } : p))}
                        // Single letters: "Length" and "Height" were cut off in a
                        // third of a 360 dp phone at large text.
                        placeholder={["L", "W", "H"][di]}
                        accessibilityLabel={`${["Length", "Width", "Height"][di]} in centimetres`}
                        placeholderTextColor="rgba(255,255,255,0.2)"
                        style={[s.input, { textAlign: "center" }]}
                        keyboardType="decimal-pad"
                      />
                    </View>
                  ))}
                </View>

                <Text style={s.label}>Contents</Text>
                <View style={s.inputWrap}>
                  <Ionicons name="cube-outline" size={16} color="rgba(255,255,255,0.3)" />
                  <TextInput
                    value={piece.description}
                    onChangeText={v => setPieces(pieces.map((p, i) => i === idx ? { ...p, description: v } : p))}
                    placeholder="e.g. Clothes, canned goods, gadgets"
                    placeholderTextColor="rgba(255,255,255,0.2)"
                    style={s.input}
                  />
                </View>
              </View>
            ))}

            {/* Add Box */}
            {pieces.length < 10 && (
              <Pressable
                onPress={() => setPieces([...pieces, { weight: "", l: "", w: "", h: "", description: "" }])}
                style={s.addPieceBtn}
              >
                <Ionicons name="add-circle-outline" size={18} color={PURPLE} />
                <Text style={s.addPieceBtnText}>Add Box ({pieces.length}/10)</Text>
              </Pressable>
            )}

            <Text style={s.label}>Declared Value (PHP) — for Customs</Text>
            <View style={s.inputWrap}>
              <Text style={{ fontSize: 14, color: AMBER, ...B.mono }}>₱</Text>
              <TextInput value={declaredValue} onChangeText={setDeclaredValue} placeholder="e.g. 15000"
                placeholderTextColor="rgba(255,171,0,0.3)" style={[s.input, { color: AMBER }]} keyboardType="decimal-pad" />
            </View>
            <Text style={s.fieldNote}>
              {declaredValue.trim() && declaredValueCents(declaredValue) === null
                ? "Enter the value in pesos, for example 15000."
                : "Must reflect actual contents value for customs clearance."}
            </Text>

            <Text style={s.label}>Freight Mode</Text>
            <View style={{ flexDirection: "row", gap: 10 }}>
              {([
                { val: "sea" as FreightMode, icon: "boat-outline",    label: "Sea Freight", sub: SEA_DAYS, color: CYAN,  note: "Most economical" },
                { val: "air" as FreightMode, icon: "airplane-outline", label: "Air Freight", sub: AIR_DAYS, color: AMBER, note: "Priced extra" },
              ] as const).map(opt => (
                <Pressable key={opt.val} onPress={() => setFreightMode(opt.val)}
                  style={[s.freightOption, freightMode === opt.val && { borderColor: opt.color + "60", backgroundColor: opt.color + "0F" }]}>
                  <Ionicons name={opt.icon as never} size={20} color={freightMode === opt.val ? opt.color : "rgba(255,255,255,0.35)"} />
                  <Text style={[s.freightLabel, { color: freightMode === opt.val ? opt.color : "rgba(255,255,255,0.7)" }]}>{opt.label}</Text>
                  {/* Partners have their own transit days. */}
                  {(offers.status === 'none' || offers.status === 'off') && <Text style={s.freightSub}>{opt.sub}</Text>}
                  <Text style={[s.freightNote, { color: freightMode === opt.val ? opt.color + "AA" : "rgba(255,255,255,0.25)" }]}>{opt.note}</Text>
                </Pressable>
              ))}
            </View>

            <PartnerOffers offers={offers} province={receiverProvince} onProvince={setReceiverProvince} />

            {/* AE-region tenants only — see the tenant-currency effect above. */}
            {payOnlineAvailable && !partner && (
              <View style={[s.toggleRow, { backgroundColor: B.intlA(0.04), borderColor: B.intlA(0.2) }]}>
                <View style={{ flex: 1 }}>
                  <Text style={s.toggleLabel}>Pay Online</Text>
                  <Text style={s.toggleSub}>
                    {quoteLoading
                      ? "Getting live price…"
                      : onlineQuote
                        ? `Pay AED ${(onlineQuote.amountCents / 100).toFixed(2)} now by card`
                        : "Pay the shipping fee now instead of at pickup"}
                  </Text>
                </View>
                <Switch value={payOnline} onValueChange={setPayOnline}
                  trackColor={{ false: BORDER, true: PURPLE + "60" }} thumbColor={payOnline ? PURPLE : "rgba(255,255,255,0.3)"} />
              </View>
            )}

            <View style={{ flexDirection: "row", gap: 10 }}>
              <BackBtn to={2} />
              <Pressable onPress={() => setStep(passportStep)} disabled={!canStep3 || offers.blocked}
                style={({ pressed }) => [s.btn, { flex: 1, opacity: pressed || !canStep3 || offers.blocked ? 0.5 : 1 }]}>
                <LinearGradient colors={BOOKING_GRAD.intl} start={{ x: 0, y: 0 }} end={{ x: 1, y: 0 }} style={s.btnGradient}>
                  <Text style={s.btnText}>Next →</Text>
                </LinearGradient>
              </Pressable>
            </View>
          </FadeInView>
        )}

        {/* ── STEP 4 — the sender's passport (international only) ───────────────────── */}
        {!confirmedAwb && step === passportStep && isIntl && (
          <FadeInView fromY={16} style={s.card}>
            <Text style={s.cardTitle}>Your Passport</Text>

            <View style={s.passportInfoBox}>
              <Ionicons name="information-circle-outline" size={15} color={PURPLE} />
              <Text style={s.passportInfoText}>
                We need your passport, as the sender, for the customs papers of this shipment, and we keep it with your documents as the sender.
              </Text>
            </View>

            {passport.held || passport.accepted ? (
              <View style={s.passportPreviewRow}>
                <Ionicons name="checkmark-circle" size={16} color={GREEN} />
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
                    <Image source={{ uri: passport.uri }} style={s.passportPreview} resizeMode="cover" />
                    {passport.upload === "sending" ? (
                      <View style={s.passportPreviewRow}>
                        <ActivityIndicator size="small" color={PURPLE} />
                        <Text style={s.passportPreviewText}>Sending your passport…</Text>
                      </View>
                    ) : (
                      <View style={s.passportPreviewRow}>
                        {isConnected ? (
                          <Pressable onPress={passport.send} style={[s.uploadBtn, { borderColor: B.intlA(0.3) }]}>
                            <Text style={[s.uploadBtnText, { color: PURPLE }]}>
                              {passport.upload === "failed" ? "Try again" : "Send passport"}
                            </Text>
                          </Pressable>
                        ) : (
                          <Text style={[s.passportPreviewText, { color: AMBER }]}>
                            You're offline. It is sent with this booking when you reconnect.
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
                <Text style={s.uploadSub}>One clear photo of the bio-data page</Text>
                <View style={s.uploadBtns}>
                  <Pressable onPress={takePassportPhoto} style={[s.uploadBtn, { borderColor: B.intlA(0.3) }]}>
                    <Ionicons name="camera-outline" size={15} color={PURPLE} />
                    <Text style={[s.uploadBtnText, { color: PURPLE }]}>Camera</Text>
                  </Pressable>
                  <Pressable onPress={pickPassport} style={[s.uploadBtn, { borderColor: B.intlA(0.3) }]}>
                    <Ionicons name="images-outline" size={15} color={PURPLE} />
                    <Text style={[s.uploadBtnText, { color: PURPLE }]}>Gallery</Text>
                  </Pressable>
                </View>
              </View>
                )}
              </>
            )}

            <View style={{ flexDirection: "row", gap: 10 }}>
              <BackBtn to={3} />
              <Pressable onPress={() => setStep(reviewStep)} disabled={!passport.ready}
                style={({ pressed }) => [s.btn, { flex: 1, opacity: pressed || !passport.ready ? 0.5 : 1 }]}>
                <LinearGradient colors={BOOKING_GRAD.intl} start={{ x: 0, y: 0 }} end={{ x: 1, y: 0 }} style={s.btnGradient}>
                  <Text style={s.btnText}>Review →</Text>
                </LinearGradient>
              </Pressable>
            </View>
          </FadeInView>
        )}

        {/* ── STEP 4 (local) / STEP 5 (intl) — Review & Confirm ────────── */}
        {!confirmedAwb && step === reviewStep && (
          <FadeInView fromY={16} style={s.card}>
            <Text style={s.cardTitle}>Review Booking</Text>

            <View style={[s.serviceTypeBadge, isIntl ? s.badgeIntl : s.badgeLocal]}>
              <Ionicons name={isIntl ? "globe-outline" : "home-outline"} size={13} color={isIntl ? PURPLE : GREEN} />
              <Text style={[s.serviceTypeText, { color: isIntl ? PURPLE : GREEN }]}>
                {isIntl
                  ? `International · ${senderCountryInfo?.flag ?? ""} ${senderCountryInfo?.label ?? senderCountry} → ${receiverCountryInfo?.flag ?? ""} ${receiverCountryInfo?.label ?? receiverCountry}${isIntl ? ` · ${freightMode === "sea" ? "Sea" : "Air"} Freight` : ""}`
                  : "Local Delivery"}
              </Text>
            </View>

            {/* Sender block */}
            <View style={s.reviewBlock}>
              <Text style={[s.reviewBlockTitle, { color: CYAN }]}>Sender</Text>
              <Text style={s.reviewBlockName}>{senderName}</Text>
              <Text style={s.reviewBlockAddr}>{senderPhone}</Text>
              <Text style={s.reviewBlockAddr}>{senderAddress}</Text>
              <Text style={s.reviewBlockAddr}>{senderCity}, {senderZip} · {senderCountryInfo?.flag} {senderCountryInfo?.label}</Text>
            </View>

            {/* Receiver block */}
            <View style={[s.reviewBlock, { borderColor: accentAlt + "30" }]}>
              <Text style={[s.reviewBlockTitle, { color: accentAlt }]}>Receiver</Text>
              <Text style={s.reviewBlockName}>{receiverName}</Text>
              <Text style={s.reviewBlockAddr}>{receiverPhone}</Text>
              <Text style={s.reviewBlockAddr}>{receiverAddress}</Text>
              <Text style={s.reviewBlockAddr}>{receiverCity}, {receiverZip} · {receiverCountryInfo?.flag} {receiverCountryInfo?.label}</Text>
            </View>

            {/* Package rows */}
            {!isIntl && ([
              { label: "Weight",      value: `${weight} kg` },
              { label: "Description", value: description || "—" },
              { label: "COD",         value: isCOD ? `₱${codAmount || "0"}` : "No" },
              { label: "Fragile",     value: isFragile ? "Yes" : "No" },
            ]).map(r => (
              <View key={r.label} style={s.reviewRow}>
                <Text style={s.reviewLabel}>{r.label}</Text>
                <Text style={s.reviewValue}>{r.value}</Text>
              </View>
            ))}

            {isIntl && ([
              { label: "Boxes",          value: `${pieces.length} box${pieces.length > 1 ? 'es' : ''}` },
              { label: "Total Weight",   value: `${pieces.reduce((s, p) => s + parseFloat(p.weight || '0'), 0).toFixed(1)} kg` },
              { label: "Contents",       value: pieces.map(p => p.description).filter(Boolean).join(', ') || "—" },
              { label: "Declared Value", value: `₱${declaredValue}` },
              { label: "Freight Mode",   value: (freightMode === "sea" ? "Sea Freight" : "Air Freight")
                + (partner ? "" : ` (${freightMode === "sea" ? SEA_DAYS : AIR_DAYS})`) },
              ...(partner ? [{ label: "Partner", value: `${partner.carrier_name} · ${partner.origin_name}` }] : []),
              { label: "Sender ID",      value: passport.accepted ? "✓ Passport uploaded"
                : passport.held ? "✓ Passport on file" : passport.queued ? "Sent when online" : "—" },
            ]).map(r => (
              <View key={r.label} style={s.reviewRow}>
                <Text style={s.reviewLabel}>{r.label}</Text>
                <Text style={s.reviewValue}>{r.value}</Text>
              </View>
            ))}

            {canRedeem && (
              <View style={s.loyaltyRedeemRow}>
                <View style={{ flex: 1 }}>
                  <Text style={s.loyaltyRedeemTitle}>Use Loyalty Points</Text>
                  <Text style={s.loyaltyRedeemSub}>{points!.balance} pts available</Text>
                </View>
                <Switch value={redeemPoints} onValueChange={setRedeemPoints}
                  accessibilityLabel="Use loyalty points"
                  thumbColor={redeemPoints ? GREEN : "rgba(255,255,255,0.3)"}
                  trackColor={{ false: BORDER, true: B.localA(0.3) }} />
              </View>
            )}

            {/* Reached with no partner, e.g. after reconnecting: choose it here. */}
            {(offers.blocked || !!offers.notice) && (
              <PartnerOffers offers={offers} province={receiverProvince} onProvince={setReceiverProvince} />
            )}
            {offers.blocked ? null : card ? (
              <View style={[s.reviewRow, s.totalRow]}>
                <Text style={s.totalLabel}>Total</Text>
                <Text style={[s.totalValue, { color: isIntl ? PURPLE : GREEN }]}>{priceService.money(card.amountCents, 'AED')}</Text>
              </View>
            ) : (
              <PriceSummary price={cardOn ? null : server.price}
                loading={cardOn ? quoteLoading : server.loading} failed={server.failed}
                onRetry={server.retry} offlineCents={offlineCents} currency={currency}
                accent={isIntl ? PURPLE : GREEN} />
            )}

            {/* The server does not say how many: no number is shown. */}
            {points?.enabled && (
              <View style={s.earnPtsRow}>
                <Ionicons name="star-outline" size={13} color={accentAlt} />
                <Text style={[s.earnPtsText, { color: accentAlt + "99" }]}>
                  You earn loyalty points when this is delivered
                </Text>
              </View>
            )}

            {isIntl && (
              <View style={s.transitNote}>
                <Ionicons name="time-outline" size={13} color={B.intlA(0.6)} />
                <Text style={s.transitNoteText}>
                  Estimated transit: {partner ? transitText(partner.transit_days) : freightMode === "sea" ? SEA_DAYS : AIR_DAYS}. Customs clearance may add 3–7 days.
                </Text>
              </View>
            )}

            {change && (
              <Text style={s.priceChanged} accessibilityLiveRegion="polite">
                {change.was
                  ? `The price changed from ${priceService.money(change.was, change.now.currency)} to ${priceService.money(change.now.amount_cents, change.now.currency)}. Nothing is booked yet.`
                  : `The price is ${priceService.money(change.now.amount_cents, change.now.currency)}. Nothing is booked yet.`}
              </Text>
            )}

            <View style={{ flexDirection: "row", gap: 10, marginTop: 4 }}>
              <BackBtn to={isIntl ? passportStep : 3} />
              <Pressable onPress={() => handleBook(change?.now)} disabled={isLoading || (noPrice && !change)}
                style={({ pressed }) => [s.btn, { flex: 1, opacity: pressed || isLoading || (noPrice && !change) ? 0.5 : 1 }]}>
                <LinearGradient colors={isIntl ? BOOKING_GRAD.intl : BOOKING_GRAD.local}
                  start={{ x: 0, y: 0 }} end={{ x: 1, y: 0 }} style={s.btnGradient}>
                  <Text style={s.btnText}>
                    {isLoading ? "Booking..."
                      : change ? `Book for ${priceService.money(change.now.amount_cents, change.now.currency)}`
                      : isIntl ? "Book Balikbayan Box" : "Confirm Booking"}
                  </Text>
                </LinearGradient>
              </Pressable>
            </View>
          </FadeInView>
        )}

        {/* ── Booking Confirmed ─────────────────────────────────────────── */}
        {confirmedAwb && (
          <FadeInView fromY={16} style={s.successCard}>
            <LinearGradient
              colors={isIntl ? [B.intlA(0.15), B.intlA(0.04)] : [B.localA(0.15), B.localA(0.04)]}
              style={s.successGradient}
            >
              <View style={[s.successIcon, { backgroundColor: accentAlt + "25" }]}>
                <Ionicons name="checkmark-circle" size={44} color={accentAlt} />
              </View>
              <Text style={s.successTitle}>Booking Confirmed!</Text>
              <Text style={s.successSub}>
                {isIntl ? "Your Balikbayan Box has been registered." : "Your shipment has been booked."}
              </Text>

              <View style={s.awbBox}>
                <Text style={s.awbBoxLabel}>Tracking Number</Text>
                <Text style={[s.awbBoxValue, { color: isIntl ? PURPLE : CYAN }]}>{confirmedAwb}</Text>
              </View>

              <AwbQRCode awb={confirmedAwb} size={232} accent={isIntl ? PURPLE : CYAN} />

              {/* Delivery PIN — issued now and kept until delivery; the driver needs it to complete */}
              {confirmedShipmentId && (
                <DeliveryPinCard shipmentId={confirmedShipmentId} recipientPhone={receiverPhone} autoIssue />
              )}

              <View style={s.successRows}>
                {[
                  { icon: "time-outline",     label: "Status",        value: "Confirmed" },
                  ...(bookedFee ? [{ icon: "cash-outline", label: "Total", value: bookedFee }] : []),
                  { icon: "navigate-outline", label: "From",          value: `${senderName} · ${senderCity}` },
                  { icon: "call-outline",     label: "Sender Phone",  value: senderPhone },
                  { icon: "location-outline", label: "To",            value: `${receiverName} · ${receiverCity} (${receiverCountryInfo?.flag} ${receiverCountryInfo?.label ?? receiverCountry})` },
                  { icon: "call-outline",     label: "Receiver Phone",value: receiverPhone },
                ].map(r => (
                  <View key={r.label} style={s.successRow}>
                    <Ionicons name={r.icon as any} size={13} color="rgba(255,255,255,0.3)" />
                    <Text style={s.successRowLabel}>{r.label}</Text>
                    <Text style={s.successRowValue}>{r.value}</Text>
                  </View>
                ))}
              </View>

              {/* Track Pickup — primary CTA after booking */}
              <Pressable
                onPress={() => navigation.navigate("Collection", {
                  awb: confirmedAwb,
                  shipmentId: confirmedShipmentId ?? undefined,
                  type: isIntl ? "international" : "local",
                })}
                style={[s.btn, { marginTop: 4 }]}
              >
                <LinearGradient
                  colors={isIntl ? BOOKING_GRAD.intl : BOOKING_GRAD.local}
                  start={{ x: 0, y: 0 }} end={{ x: 1, y: 0 }}
                  style={s.btnGradient}
                >
                  <Ionicons name="locate-outline" size={16} color={B.onAccent} />
                  <Text style={s.btnText}>Track Pickup</Text>
                </LinearGradient>
              </Pressable>

              <Pressable onPress={handleBookAnother} style={[s.btn, s.btnSecondary]}>
                <Text style={s.btnSecondaryText}>Book Another Shipment</Text>
              </Pressable>
            </LinearGradient>
          </FadeInView>
        )}

        <Toast message={toastMessage} type={toastType} visible={toastVisible} onHide={() => setToastVisible(false)} />
      </ScrollView>
    </KeyboardAvoidingView>
  );
}

const s = StyleSheet.create({
  demoBanner:        { flexDirection: "row", alignItems: "flex-start", gap: 10, marginHorizontal: 16, marginTop: 12, backgroundColor: "rgba(255,59,92,0.10)", borderWidth: 1, borderColor: "rgba(255,59,92,0.35)", borderRadius: 14, padding: 14 },
  demoBannerTitle:   { fontSize: 13, ...B.headingSemi, color: B.danger, marginBottom: 3 },
  demoBannerBody:    { fontSize: 12, color: "rgba(255,255,255,0.55)", lineHeight: 17 },
  demoBannerBtn:     { paddingHorizontal: 12, paddingVertical: 7, borderRadius: 8, borderWidth: 1, borderColor: "rgba(255,59,92,0.5)", alignSelf: "flex-start", marginTop: 8 },
  demoBannerBtnText: { fontSize: 12, ...B.headingSemi, color: B.danger },
  hero:              { paddingHorizontal: 20, paddingTop: 52, paddingBottom: 12 },
  heroBack:          { width: 36, height: 36, borderRadius: 12, alignItems: "center", justifyContent: "center", backgroundColor: GLASS, borderWidth: 1, borderColor: BORDER, marginBottom: 12, ...B.back },
  prefillThumb:      { width: 52, height: 52, borderRadius: 8, backgroundColor: "rgba(255,255,255,0.06)" },
  prefillNote:       { flexDirection: "row", gap: 10, marginHorizontal: 16, marginBottom: 12, padding: 12, borderRadius: 12, backgroundColor: B.accentA(0.06), borderWidth: 1, borderColor: B.accentA(0.22) },
  prefillTitle:      { fontSize: 13, fontWeight: "600", color: B.ink },
  prefillBody:       { fontSize: 12, lineHeight: 17, color: "rgba(255,255,255,0.55)", marginTop: 3 },
  heroTitle:         { fontSize: 26, fontWeight: "700", color: B.ink, ...B.heading },
  heroSub:           { fontSize: 13, color: "rgba(255,255,255,0.4)", marginTop: 4, ...B.kicker },

  typeBadgeWrap:     { paddingHorizontal: 16, marginBottom: 10 },
  typeBadge:         { flexDirection: "row", alignItems: "center", gap: 6, alignSelf: "flex-start", paddingHorizontal: 12, paddingVertical: 6, borderRadius: 20, borderWidth: 1 },
  typeBadgeLocal:    { backgroundColor: B.localA(0.08), borderColor: B.localA(0.25) },
  typeBadgeIntl:     { backgroundColor: B.intlA(0.08), borderColor: B.intlA(0.25) },
  typeBadgeText:     { fontSize: 12, fontWeight: "600" },

  stepRow:           { flexDirection: "row", gap: 6, paddingHorizontal: 20, marginBottom: 16 },
  stepDot:           { flex: 1, height: 3, borderRadius: 2 },

  card:              { marginHorizontal: 16, marginBottom: 16, backgroundColor: GLASS, borderWidth: 1, borderColor: BORDER, borderRadius: 16, padding: 20, gap: 10, ...B.card },

  sectionHeader:     { flexDirection: "row", alignItems: "center", gap: 8, marginBottom: 4 },
  sectionHeading:    { fontSize: 13, fontWeight: "700", letterSpacing: 0.5, textTransform: "uppercase", ...B.kicker },
  sectionDivider:    { height: 1, backgroundColor: BORDER, marginVertical: 4 },

  gpsBtn:            { flexDirection: "row", alignItems: "center", gap: 8, backgroundColor: B.accentA(0.06), borderWidth: 1, borderColor: B.accentA(0.2), borderRadius: 10, paddingHorizontal: 14, paddingVertical: 10 },
  gpsBtnActive:      { backgroundColor: B.localA(0.06), borderColor: B.localA(0.25) },
  gpsBtnText:        { flex: 1, fontSize: 12, color: CYAN, ...B.mono },

  fieldInput:        { backgroundColor: "rgba(255,255,255,0.04)", borderWidth: 1, borderColor: BORDER, borderRadius: 10, paddingHorizontal: 14, paddingVertical: 11, color: B.ink, fontSize: 14 },
  rowInputs:         { flexDirection: "row", gap: 10 },

  label:             { fontSize: 11, fontWeight: "600", color: "rgba(255,255,255,0.4)", textTransform: "uppercase", letterSpacing: 0.8, marginTop: 4, ...B.kicker },

  inputWrap:         { flexDirection: "row", alignItems: "center", gap: 10, backgroundColor: "rgba(255,255,255,0.04)", borderWidth: 1, borderColor: BORDER, borderRadius: 10, paddingHorizontal: 12, paddingVertical: 10, marginTop: 4 },
  input:             { flex: 1, color: B.ink, fontSize: 14 },

  countryPickerDrop: { backgroundColor: "#0D1117", borderWidth: 1, borderColor: BORDER, borderRadius: 12, marginTop: 4, overflow: "hidden" },
  countrySearchRow:  { flexDirection: "row", alignItems: "center", gap: 8, paddingHorizontal: 12, paddingVertical: 10, borderBottomWidth: 1, borderBottomColor: BORDER },
  countrySearchInput:{ flex: 1, color: B.ink, fontSize: 13 },
  countryGroupLabel: { fontSize: 10, color: "rgba(255,255,255,0.25)", fontWeight: "700", textTransform: "uppercase", letterSpacing: 1, paddingHorizontal: 14, paddingVertical: 6 },
  countryOption:     { flexDirection: "row", alignItems: "center", gap: 10, paddingHorizontal: 14, paddingVertical: 10 },
  countryOptionText: { flex: 1, fontSize: 13, color: "rgba(255,255,255,0.7)" },
  countryCode:       { fontSize: 11, color: "rgba(255,255,255,0.25)", ...B.mono },

  intlHint:          { flexDirection: "row", alignItems: "flex-start", gap: 8, backgroundColor: B.intlA(0.06), borderWidth: 1, borderColor: B.intlA(0.2), borderRadius: 10, padding: 12 },
  intlHintText:      { flex: 1, fontSize: 12, color: "rgba(255,255,255,0.5)", lineHeight: 18 },

  cardTitle:         { fontSize: 16, fontWeight: "700", color: B.ink, marginBottom: 4, ...B.heading },
  fieldNote:         { fontSize: 11, color: "rgba(255,255,255,0.3)", lineHeight: 16, marginTop: -4 },

  toggleRow:         { flexDirection: "row", alignItems: "center", backgroundColor: "rgba(255,255,255,0.02)", borderWidth: 1, borderColor: BORDER, borderRadius: 10, padding: 12, marginTop: 4 },
  toggleLabel:       { fontSize: 13, fontWeight: "600", color: B.ink },
  toggleSub:         { fontSize: 11, color: "rgba(255,255,255,0.35)", marginTop: 2 },

  freightOption:     { flex: 1, alignItems: "center", gap: 4, backgroundColor: "rgba(255,255,255,0.02)", borderWidth: 1, borderColor: BORDER, borderRadius: 12, padding: 14 },
  freightLabel:      { fontSize: 13, fontWeight: "600" },
  freightSub:        { fontSize: 11, color: "rgba(255,255,255,0.35)" },
  freightNote:       { fontSize: 10, marginTop: 2 },

  passportInfoBox:   { flexDirection: "row", alignItems: "flex-start", gap: 10, backgroundColor: B.intlA(0.06), borderWidth: 1, borderColor: B.intlA(0.2), borderRadius: 10, padding: 12 },
  passportInfoText:  { flex: 1, fontSize: 12, color: "rgba(255,255,255,0.55)", lineHeight: 18 },
  reqBox:            { backgroundColor: "rgba(255,255,255,0.02)", borderWidth: 1, borderColor: BORDER, borderRadius: 10, padding: 12, gap: 8 },
  reqRow:            { flexDirection: "row", alignItems: "flex-start", gap: 8 },
  reqText:           { flex: 1, fontSize: 12, color: "rgba(255,255,255,0.5)", lineHeight: 18 },
  passportPreview:   { width: "100%", height: 180, borderRadius: 12, backgroundColor: B.intlA(0.1) },
  passportPreviewRow:{ flexDirection: "row", alignItems: "center", gap: 8, paddingTop: 10 },
  passportError:     { fontSize: 12, color: AMBER, lineHeight: 17 },
  passportPreviewText:{ flex: 1, fontSize: 13, color: GREEN },
  retakeText:        { fontSize: 12, color: PURPLE, textDecorationLine: "underline" },
  uploadZone:        { alignItems: "center", gap: 8, backgroundColor: B.intlA(0.04), borderWidth: 1, borderColor: B.intlA(0.15), borderRadius: 14, borderStyle: "dashed", paddingVertical: 28 },
  uploadTitle:       { fontSize: 14, fontWeight: "600", color: "rgba(255,255,255,0.6)" },
  uploadSub:         { fontSize: 11, color: "rgba(255,255,255,0.25)" },
  uploadBtns:        { flexDirection: "row", gap: 12, marginTop: 8 },
  uploadBtn:         { flexDirection: "row", alignItems: "center", gap: 6, paddingHorizontal: 16, paddingVertical: 8, borderWidth: 1, borderRadius: 8 },
  uploadBtnText:     { fontSize: 12, fontWeight: "600" },

  serviceTypeBadge:  { flexDirection: "row", alignItems: "center", gap: 8, borderRadius: 10, paddingHorizontal: 12, paddingVertical: 8, borderWidth: 1, marginBottom: 4 },
  badgeLocal:        { backgroundColor: B.localA(0.06), borderColor: B.localA(0.2) },
  badgeIntl:         { backgroundColor: B.intlA(0.06), borderColor: B.intlA(0.2) },
  serviceTypeText:   { fontSize: 12, fontWeight: "600", flex: 1, flexWrap: "wrap" },

  reviewBlock:       { backgroundColor: "rgba(255,255,255,0.02)", borderWidth: 1, borderColor: B.accentA(0.2), borderRadius: 10, padding: 12, gap: 3 },
  reviewBlockTitle:  { fontSize: 10, fontWeight: "700", textTransform: "uppercase", letterSpacing: 1, marginBottom: 4 },
  reviewBlockName:   { fontSize: 14, fontWeight: "600", color: B.ink },
  reviewBlockAddr:   { fontSize: 12, color: "rgba(255,255,255,0.5)" },
  reviewRow:         { flexDirection: "row", justifyContent: "space-between", alignItems: "center", paddingVertical: 6, borderBottomWidth: 1, borderBottomColor: BORDER },
  reviewLabel:       { fontSize: 12, color: "rgba(255,255,255,0.4)" },
  reviewValue:       { fontSize: 12, color: B.ink, fontWeight: "600", textAlign: "right", flex: 1, marginLeft: 12 },
  totalRow:          { borderBottomWidth: 0, paddingVertical: 10, marginTop: 4 },
  totalLabel:        { fontSize: 15, fontWeight: "700", color: B.ink },
  totalValue:        { fontSize: 20, fontWeight: "700" },

  priceChanged:      { fontSize: 12, lineHeight: 17, color: AMBER, paddingVertical: 4 },
  loyaltyRedeemRow:  { flexDirection: "row", alignItems: "center", backgroundColor: B.localA(0.04), borderWidth: 1, borderColor: B.localA(0.15), borderRadius: 10, padding: 12, gap: 12 },
  loyaltyRedeemTitle:{ fontSize: 13, fontWeight: "600", color: B.ink },
  loyaltyRedeemSub:  { fontSize: 11, color: "rgba(255,255,255,0.35)", marginTop: 2 },

  earnPtsRow:        { flexDirection: "row", alignItems: "center", gap: 8, paddingVertical: 8 },
  earnPtsText:       { fontSize: 12 },
  transitNote:       { flexDirection: "row", alignItems: "flex-start", gap: 8, backgroundColor: B.intlA(0.04), borderRadius: 8, padding: 10 },
  transitNoteText:   { flex: 1, fontSize: 11, color: B.intlA(0.7), lineHeight: 16 },
  feeSummaryRow:     { flexDirection: "row", alignItems: "center", gap: 8, backgroundColor: B.intlA(0.06), borderWidth: 1, borderColor: B.intlA(0.25), borderRadius: 10, padding: 10 },
  feeSummaryText:    { flex: 1, fontSize: 12, color: PURPLE, lineHeight: 18 },
  pieceCard:         { backgroundColor: B.intlA(0.04), borderWidth: 1, borderColor: B.intlA(0.2), borderRadius: 12, padding: 14, gap: 8 },
  pieceCardHeader:   { flexDirection: "row", alignItems: "center", justifyContent: "space-between", marginBottom: 2 },
  pieceCardTitle:    { fontSize: 12, fontWeight: "700", color: PURPLE, textTransform: "uppercase", letterSpacing: 0.8 },
  addPieceBtn:       { flexDirection: "row", alignItems: "center", gap: 8, justifyContent: "center", paddingVertical: 13, borderWidth: 1, borderColor: B.intlA(0.35), borderRadius: 12 },
  addPieceBtnText:   { fontSize: 13, fontWeight: "600", color: PURPLE },

  btn:               { overflow: "hidden", borderRadius: B.button.borderRadius },
  btnGradient:       { flexDirection: "row", gap: 8, alignItems: "center", justifyContent: "center", ...B.button },
  btnText:           { fontSize: 14, fontWeight: "700", color: B.onAccent, ...B.buttonText },
  btnSecondary:      { paddingVertical: 13, alignItems: "center", justifyContent: "center", borderRadius: 12, borderWidth: 1, borderColor: "rgba(255,255,255,0.12)", backgroundColor: "rgba(255,255,255,0.04)", marginTop: 8 },
  btnSecondaryText:  { fontSize: 14, fontWeight: "600", color: "rgba(255,255,255,0.55)" },

  successCard:       { margin: 16 },
  successGradient:   { borderRadius: 20, padding: 24, alignItems: "center", gap: 12, borderWidth: 1, borderColor: BORDER },
  successIcon:       { width: 80, height: 80, borderRadius: 40, alignItems: "center", justifyContent: "center" },
  successTitle:      { fontSize: 22, fontWeight: "700", color: B.ink, ...B.heading },
  successSub:        { fontSize: 13, color: "rgba(255,255,255,0.4)", textAlign: "center" },
  awbBox:            { backgroundColor: "rgba(255,255,255,0.04)", borderWidth: 1, borderColor: BORDER, borderRadius: 12, paddingHorizontal: 20, paddingVertical: 12, alignItems: "center", width: "100%" },
  awbBoxLabel:       { fontSize: 10, color: "rgba(255,255,255,0.35)", textTransform: "uppercase", letterSpacing: 1 },
  awbBoxValue:       { fontSize: 20, fontWeight: "700", ...B.mono, marginTop: 4 },
  successRows:       { width: "100%", gap: 2 },
  successRow:        { flexDirection: "row", alignItems: "center", gap: 10, paddingVertical: 6, borderBottomWidth: 1, borderBottomColor: BORDER },
  successRowLabel:   { fontSize: 12, color: "rgba(255,255,255,0.35)", flex: 1 },
  successRowValue:   { fontSize: 12, color: B.ink, fontWeight: "600" },
});
