/**
 * What a photo from the prompt box turns into: the parcel booking with the
 * sender and receiver filled in, or the vehicle plan for a load.
 *
 * Pure, so the routing is the same whatever answered: the AI layer's reading,
 * or no reading at all (AI down, no signal, a blurry shot) — then the typed
 * note decides, and the form opens with nothing guessed.
 */
import type { PhotoParty, PhotoReading } from '../../services/api/photoRead';
import { KIND_LABEL, parcelKind, type ParcelKind, type ParcelPrefill } from './parcelIntent';
import { parsePrompt, type ParsedMove } from './parsePrompt';

/** Handed from the composer to the thinking screen without going through navigation state. */
export interface PhotoHandoff {
  uri: string;
  base64: string;
  mediaType: string;
}

let pending: PhotoHandoff | null = null;
export function handOffPhoto(p: PhotoHandoff): void { pending = p; }
/** Read once: the base64 is large, and it is not kept after it is sent. */
export function takePhoto(): PhotoHandoff | null { const p = pending; pending = null; return p; }

export type PhotoRoute =
  | { to: 'booking'; prefill: ParcelPrefill; read: boolean }
  | { to: 'plan'; parsed: ParsedMove };

function partyFields(p: PhotoParty | undefined, side: 'from' | 'to'): Partial<ParcelPrefill> {
  if (!p) return {};
  const out: Partial<ParcelPrefill> = {};
  if (p.name) out[`${side}_name`] = p.name;
  if (p.phone) out[`${side}_phone`] = p.phone;
  if (p.address) out[`${side}_line`] = p.address;
  if (p.city) out[`${side}_city`] = p.city;
  if (p.country) out[`${side}_country`] = p.country;
  return out;
}

/**
 * `reading` is null when the photo could not be read. The typed note still
 * counts: "balikbayan to Cebu" with an unreadable photo is a balikbayan box.
 */
export function routePhoto(reading: PhotoReading | null, note: string): PhotoRoute {
  const typed = parsePrompt(note);
  const typedKind = note.trim() ? parcelKind(note, typed.items.map((i) => i.name), typed.weightKg) : null;

  if (reading && reading.kind === 'load') {
    const items = reading.items.length ? reading.items : typed.items;
    return {
      to: 'plan',
      parsed: {
        ...typed,
        items,
        from: typed.from || [reading.sender.address, reading.sender.city].filter(Boolean).join(', '),
        to: typed.to || [reading.receiver.address, reading.receiver.city].filter(Boolean).join(', '),
      },
    };
  }

  const readKind = reading?.kind;
  const kind: ParcelKind =
    readKind === 'parcel' || readKind === 'document' || readKind === 'balikbayan' ? readKind : typedKind ?? 'parcel';
  const prefill: ParcelPrefill = { kind };
  if (reading) {
    Object.assign(prefill, partyFields(reading.sender, 'from'), partyFields(reading.receiver, 'to'));
    if (reading.pieces > 1) prefill.pieces = reading.pieces;
    if (reading.weight_kg) prefill.weight_kg = reading.weight_kg;
    const desc = reading.description || reading.items.map((i) => (i.qty > 1 ? `${i.qty} ${i.name}` : i.name)).join(', ');
    if (desc) prefill.description = desc;
  }
  // What was typed fills what the photo left empty — it never overwrites a label.
  if (!prefill.from_city && !prefill.from_line && typed.from) prefill.from_city = typed.from;
  if (!prefill.to_city && !prefill.to_line && typed.to) prefill.to_city = typed.to;
  if (prefill.weight_kg === undefined && typed.weightKg !== undefined) prefill.weight_kg = typed.weightKg;
  if (!prefill.description && kind !== 'parcel') prefill.description = KIND_LABEL[kind];
  return { to: 'booking', prefill, read: !!reading && reading.kind !== 'unclear' };
}

/** "Parcel · 3 pieces" — the first line of what was read. */
export function describePhotoKind(r: PhotoReading): string {
  if (r.kind === 'unclear') return 'Could not make out a shipment';
  const label = r.kind === 'load' ? 'Goods to move' : KIND_LABEL[r.kind];
  return r.pieces > 1 ? `${label} · ${r.pieces} pieces` : `${label} · 1 piece`;
}

/** "Ana Cruz · Abu Dhabi", or why it is blank. */
export function describeParty(p: PhotoParty): string {
  const parts = [p.name, p.city || p.address].filter(Boolean);
  return parts.length ? parts.join(' · ') : 'Not on the photo — you add it next';
}
