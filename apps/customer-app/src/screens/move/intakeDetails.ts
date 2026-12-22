/**
 * The shipment details the agent shows back for a check, between hearing or
 * seeing the request and filling the booking form.
 *
 * Every value is a string while the customer edits it, and every field starts
 * as only what was said, typed or legible on the photo — nothing is guessed.
 * Pure, so the same reading always gives the same card and the same form.
 */
import type { PhotoParty, PhotoReading } from '../../services/api/photoRead';
import { KIND_LABEL, parcelKind, type ParcelKind, type ParcelPrefill } from './parcelIntent';
import { parsePrompt } from './parsePrompt';

export interface PartyDetails {
  name: string;
  phone: string;
  address: string;
  city: string;
  /** ISO-2. */
  country: string;
  zip: string;
}

export interface ShipmentDetails {
  kind: ParcelKind;
  description: string;
  sender: PartyDetails;
  receiver: PartyDetails;
  pieces: number;
  weightKg: string;
  length: string;
  width: string;
  height: string;
  /** How a box travels abroad; '' until said or chosen. */
  freight: '' | 'sea' | 'air';
  /** False while `kind` is only the default, so a later reading may set it. */
  kindKnown: boolean;
  /** Sender fields filled from the signed-in customer, not from them saying so. */
  fromProfile: DetailField[];
}

export const EMPTY_PARTY: PartyDetails = { name: '', phone: '', address: '', city: '', country: '', zip: '' };

function party(p: PhotoParty | undefined): PartyDetails {
  if (!p) return { ...EMPTY_PARTY };
  return {
    name: p.name ?? '',
    phone: p.phone ?? '',
    address: p.address ?? '',
    city: p.city ?? '',
    country: p.country ?? '',
    zip: p.postal_code ?? '',
  };
}

function num(n: number | null | undefined): string {
  return n === null || n === undefined || !Number.isFinite(n) || n <= 0 ? '' : String(n);
}

/** "Abu Dhabi" is a city; "12 Elm St" is a street. Same rule as the form. */
function place(text: string): { address: string; city: string } {
  const t = text.trim();
  if (!t) return { address: '', city: '' };
  return /\d/.test(t) ? { address: t, city: '' } : { address: '', city: t };
}

/**
 * The card's starting values. `said` is what the customer spoke or typed:
 * it fills what the reading left empty and never overwrites it.
 */
export function detailsFromReading(reading: PhotoReading | null, said: string): ShipmentDetails {
  const typed = parsePrompt(said);
  const typedKind = said.trim() ? parcelKind(said, typed.items.map((i) => i.name), typed.weightKg) : null;
  const readKind = reading?.kind;
  const kind: ParcelKind =
    readKind === 'parcel' || readKind === 'document' || readKind === 'balikbayan' ? readKind : typedKind ?? 'parcel';

  const sender = party(reading?.sender);
  const receiver = party(reading?.receiver);
  if (!sender.address && !sender.city) Object.assign(sender, place(typed.from));
  if (!receiver.address && !receiver.city) Object.assign(receiver, place(typed.to));
  // A balikbayan box goes to the Philippines.
  if (kind === 'balikbayan' && !receiver.country) receiver.country = 'PH';

  const dims = reading?.dimensions_cm ?? null;
  const weight = reading?.weight_kg ?? typed.weightKg;
  const items = reading?.items ?? [];
  const description =
    reading?.description ||
    items.map((i) => (i.qty > 1 ? `${i.qty} ${i.name}` : i.name)).join(', ') ||
    (kind !== 'parcel' ? KIND_LABEL[kind] : '');

  return {
    kind,
    kindKnown: readKind === 'parcel' || readKind === 'document' || readKind === 'balikbayan' || !!typedKind,
    freight: freightSaid(said),
    fromProfile: [],
    description,
    sender,
    receiver,
    pieces: Math.max(1, Math.min(reading?.pieces ?? 1, 20)),
    weightKg: num(weight),
    length: num(dims?.length),
    width: num(dims?.width),
    height: num(dims?.height),
  };
}

export type DetailField = `${'sender' | 'receiver'}.${keyof PartyDetails}` | 'weightKg' | 'dimensions';

const PARTY_KEYS: (keyof PartyDetails)[] = ['name', 'phone', 'address', 'city', 'country', 'zip'];

/** Countries the card meets that have no postal codes: nothing to ask for. */
const NO_POSTAL_CODE = new Set(['AE', 'QA', 'HK']);
const UAE_CITY = /^(?:dubai|abu ?dhabi|sharjah|ajman|al ?ain|fujairah|ras al[- ]?khaimah|umm al[- ]?(?:quwain|qaiwain))$/i;

export function hasPostalCodes(country: string): boolean {
  return !NO_POSTAL_CODE.has(country.trim().toUpperCase());
}

export function needsZip(p: PartyDetails): boolean {
  if (p.country.trim()) return hasPostalCodes(p.country);
  return !UAE_CITY.test(p.city.trim());
}

/** The fields a booking can't go out without, in the order the card shows them.
 *  Country is not one: the form starts from the tenant's own. */
function needed(d: ShipmentDetails): DetailField[] {
  const side = (s: 'sender' | 'receiver'): DetailField[] => [
    `${s}.name`, `${s}.phone`, `${s}.address`, `${s}.city`,
    ...(needsZip(d[s]) ? [`${s}.zip` as DetailField] : []),
  ];
  return [...side('sender'), ...side('receiver'), 'weightKg', ...(d.kind === 'document' ? [] : ['dimensions' as const])];
}

const LABELS: Record<keyof PartyDetails, string> = {
  name: 'name', phone: 'contact number', address: 'address', city: 'city', country: 'country', zip: 'zip code',
};

export function fieldLabel(f: DetailField): string {
  if (f === 'weightKg') return 'weight';
  if (f === 'dimensions') return 'size';
  const [side, key] = f.split('.') as ['sender' | 'receiver', keyof PartyDetails];
  return `${side} ${LABELS[key]}`;
}

function filled(d: ShipmentDetails, f: DetailField): boolean {
  if (f === 'weightKg') return positive(d.weightKg);
  if (f === 'dimensions') return positive(d.length) && positive(d.width) && positive(d.height);
  const [side, key] = f.split('.') as ['sender' | 'receiver', keyof PartyDetails];
  const value = d[side][key].trim();
  // The booking form refuses a number shorter than this.
  if (key === 'phone') return value.replace(/\D/g, '').length >= 7;
  return value.length > 0;
}

function positive(s: string): boolean {
  const n = Number(s.replace(',', '.'));
  return Number.isFinite(n) && n > 0;
}

/** What is still blank and needed. The card marks each one. */
export function missingDetails(d: ShipmentDetails): { field: DetailField; label: string }[] {
  return needed(d).filter((f) => !filled(d, f)).map((field) => ({ field, label: fieldLabel(field) }));
}

export function isMissing(d: ShipmentDetails, f: DetailField): boolean {
  return needed(d).includes(f) && !filled(d, f);
}

function freightSaid(said: string): ShipmentDetails['freight'] {
  if (/\b(?:by air|air ?freight|air cargo)\b/i.test(said)) return 'air';
  if (/\b(?:by sea|sea ?freight|sea cargo)\b/i.test(said)) return 'sea';
  return '';
}

/** Says how many pieces there are, one included — a bare reading of 1 does not. */
const ONE_PIECE = /\b(?:one|single|1)\s+(?:piece|box|parcel|package|envelope|item|bag|carton)\b/i;

const same = (a: string, b: string) =>
  a.replace(/\s+/g, ' ').trim().toLowerCase() === b.replace(/\s+/g, ' ').trim().toLowerCase();

/**
 * Fold a later reading into the card. A non-empty value replaces only the
 * field it names; an empty one never clears anything. `sent` is the card as
 * it went to the reader as context: a value merely repeated from it is not a
 * mention, so it cannot undo what the customer typed while the read ran.
 */
export function mergeReading(
  current: ShipmentDetails,
  reading: PhotoReading | null,
  said: string,
  sent?: ShipmentDetails | null,
): ShipmentDetails {
  if (!reading) return current;
  const next: ShipmentDetails = {
    ...current,
    sender: { ...current.sender },
    receiver: { ...current.receiver },
    fromProfile: [...current.fromProfile],
  };
  const named = (value: string, before: string | undefined) =>
    !!value.trim() && (before === undefined || !same(value, before));

  const sender = party(reading.sender);
  // Someone else is sending: the profile's own details are not theirs.
  if (named(sender.name, sent?.sender.name) && !same(sender.name, current.sender.name)
      && current.fromProfile.includes('sender.name')) {
    for (const f of current.fromProfile) {
      next.sender[f.split('.')[1] as keyof PartyDetails] = '';
    }
    next.fromProfile = [];
  }

  for (const side of ['sender', 'receiver'] as const) {
    const read = party(reading[side]);
    for (const key of PARTY_KEYS) {
      if (!named(read[key], sent?.[side][key]) || same(read[key], next[side][key])) continue;
      next[side][key] = read[key];
      next.fromProfile = next.fromProfile.filter((f) => f !== `${side}.${key}`);
    }
  }

  const weight = num(reading.weight_kg);
  if (named(weight, sent?.weightKg)) next.weightKg = weight;
  const dims = reading.dimensions_cm;
  if (dims) {
    for (const key of ['length', 'width', 'height'] as const) {
      const v = num(dims[key]);
      if (named(v, sent?.[key])) next[key] = v;
    }
  }
  if (reading.pieces > 1 || ONE_PIECE.test(said)) next.pieces = Math.max(1, Math.min(reading.pieces, 20));

  const typedKind = said.trim() ? parcelKind(said) : null;
  const readKind =
    reading.kind === 'parcel' || reading.kind === 'document' || reading.kind === 'balikbayan' ? reading.kind : null;
  // A short answer reads as "parcel" by default; only the words, or a card
  // that never had a kind, change it.
  const kind = typedKind ?? (current.kindKnown ? null : readKind);
  if (kind) {
    next.kind = kind;
    next.kindKnown = true;
    if (kind === 'balikbayan' && !next.receiver.country) next.receiver.country = 'PH';
  }

  const isDefault = !current.description || current.description === KIND_LABEL[current.kind];
  if (reading.description && (isDefault || reading.items.length > 0) && named(reading.description, sent?.description)) {
    next.description = reading.description;
  } else if (isDefault && next.kind !== current.kind) {
    next.description = next.kind === 'parcel' ? '' : KIND_LABEL[next.kind];
  }

  next.freight = freightSaid(said) || current.freight;
  return next;
}

export interface SenderProfile {
  name?: string | null;
  phone?: string | null;
  address?: string | null;
  city?: string | null;
  zip?: string | null;
  country?: string | null;
}

/** When nothing names a sender, it is the signed-in customer — marked as such. */
export function withProfile(d: ShipmentDetails, profile: SenderProfile): ShipmentDetails {
  if (d.sender.name.trim() || d.sender.phone.trim()) return d;
  const keys: (keyof PartyDetails)[] = ['name', 'phone'];
  // A saved address only when no part of a pickup place is known.
  if (!d.sender.address && !d.sender.city && !d.sender.zip) keys.push('address', 'city', 'zip', 'country');
  const sender = { ...d.sender };
  const added: DetailField[] = [];
  for (const key of keys) {
    const value = (profile[key] ?? '').trim();
    if (!value || sender[key].trim()) continue;
    sender[key] = value;
    added.push(`sender.${key}`);
  }
  return added.length ? { ...d, sender, fromProfile: [...d.fromProfile, ...added] } : d;
}

/** The customer typed in the card. */
export function editField(d: ShipmentDetails, field: `${'sender' | 'receiver'}.${keyof PartyDetails}`, value: string): ShipmentDetails {
  const [side, key] = field.split('.') as ['sender' | 'receiver', keyof PartyDetails];
  return { ...d, [side]: { ...d[side], [key]: value }, fromProfile: d.fromProfile.filter((f) => f !== field) };
}

function decimal(s: string): number | undefined {
  const n = Number(s.replace(',', '.'));
  return Number.isFinite(n) && n > 0 ? Math.round(n * 100) / 100 : undefined;
}

/** The booking form, filled with exactly what the customer confirmed. */
export function toPrefill(d: ShipmentDetails): ParcelPrefill {
  const out: ParcelPrefill = { kind: d.kind };
  const side = (p: PartyDetails, k: 'from' | 'to') => {
    if (p.name.trim()) out[`${k}_name`] = p.name.trim();
    if (p.phone.trim()) out[`${k}_phone`] = p.phone.trim();
    if (p.address.trim()) out[`${k}_line`] = p.address.trim();
    if (p.city.trim()) out[`${k}_city`] = p.city.trim();
    if (/^[A-Za-z]{2}$/.test(p.country.trim())) out[`${k}_country`] = p.country.trim().toUpperCase();
    if (p.zip.trim()) out[`${k}_zip`] = p.zip.trim();
  };
  side(d.sender, 'from');
  side(d.receiver, 'to');
  if (d.pieces > 1) out.pieces = d.pieces;
  if (d.freight) out.freight_mode = d.freight;
  const w = decimal(d.weightKg);
  if (w !== undefined) out.weight_kg = w;
  const l = decimal(d.length), wd = decimal(d.width), h = decimal(d.height);
  if (l !== undefined) out.length_cm = l;
  if (wd !== undefined) out.width_cm = wd;
  if (h !== undefined) out.height_cm = h;
  if (d.description.trim()) out.description = d.description.trim();
  return out;
}

/**
 * A spoken request that is not a parcel, documents or a box — furniture, a
 * whole home, a question about a delivery — goes the existing way, through
 * the planner, not this card. A half-heard request ("unclear") that still
 * named a person or a place is a shipment being described: the card shows
 * what was caught and the customer fills the rest.
 */
export function spokenGoesToCard(reading: PhotoReading | null): boolean {
  if (!reading) return false;
  if (reading.kind === 'parcel' || reading.kind === 'document' || reading.kind === 'balikbayan') return true;
  if (reading.kind !== 'unclear') return false;
  const named = (p: PhotoReading['sender']) =>
    [p.name, p.phone, p.address, p.city, p.country, p.postal_code].some((v) => !!v && v.trim().length > 0);
  return named(reading.sender) || named(reading.receiver);
}
