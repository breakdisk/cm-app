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

/** The fields a booking can't go out without, in the order the card shows them. */
const NEEDED: { field: DetailField; label: string }[] = [
  { field: 'sender.name', label: 'sender name' },
  { field: 'sender.address', label: 'sender address' },
  { field: 'sender.city', label: 'sender city' },
  { field: 'sender.country', label: 'sender country' },
  { field: 'sender.zip', label: 'sender zip code' },
  { field: 'receiver.name', label: 'receiver name' },
  { field: 'receiver.address', label: 'receiver address' },
  { field: 'receiver.city', label: 'receiver city' },
  { field: 'receiver.country', label: 'receiver country' },
  { field: 'receiver.zip', label: 'receiver zip code' },
  { field: 'weightKg', label: 'weight' },
  { field: 'dimensions', label: 'dimensions' },
];

function filled(d: ShipmentDetails, f: DetailField): boolean {
  if (f === 'weightKg') return positive(d.weightKg);
  if (f === 'dimensions') return positive(d.length) && positive(d.width) && positive(d.height);
  const [side, key] = f.split('.') as ['sender' | 'receiver', keyof PartyDetails];
  return d[side][key].trim().length > 0;
}

function positive(s: string): boolean {
  const n = Number(s.replace(',', '.'));
  return Number.isFinite(n) && n > 0;
}

/** What is still blank. The card marks each one; the form asks for it again. */
export function missingDetails(d: ShipmentDetails): { field: DetailField; label: string }[] {
  return NEEDED.filter((n) => !filled(d, n.field));
}

export function isMissing(d: ShipmentDetails, f: DetailField): boolean {
  return !filled(d, f);
}

/** "3 of 12 still blank: sender zip code, weight, dimensions." */
export function missingLine(d: ShipmentDetails): string {
  const m = missingDetails(d);
  if (!m.length) return 'Everything the booking needs is here.';
  const shown = m.slice(0, 3).map((x) => x.label).join(', ');
  return `Still blank: ${shown}${m.length > 3 ? ` and ${m.length - 3} more` : ''}.`;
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
