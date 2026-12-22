/**
 * Is this a parcel, documents or a balikbayan box, rather than a load that
 * needs a hired vehicle?
 *
 * Deterministic and on-device, so it gives the same answer with the AI layer
 * down, slow or unsure: the keyword is in the sentence or it is not. The
 * server's reading only adds item names to look at, never replaces this.
 *
 * A parcel goes to the parcel booking (courier, rate card, the sender and
 * receiver form). Sending a 1 kg parcel to the vehicle marketplace asks for
 * a vehicle that may not exist and refuses the quote.
 */
import type { ParsedMove } from './parsePrompt';

export type ParcelKind = 'parcel' | 'document' | 'balikbayan';

const BALIKBAYAN = /\bbalikbayan\b/i;
const DOCUMENT = /\b(?:documents?|docs|papers?|envelopes?|letters?|contracts?|certificates?)\b/i;
const PARCEL = /\b(?:parcels?|packages?|pouch(?:es)?|courier)\b/i;

/** Above this, a "parcel" is a load: the vehicle planner sizes it instead. */
export const PARCEL_MAX_KG = 30;

export function parcelKind(text: string, itemNames: string[] = [], weightKg?: number): ParcelKind | null {
  const said = [text, ...itemNames].join(' ');
  // A balikbayan box is always the box service, whatever it weighs.
  if (BALIKBAYAN.test(said)) return 'balikbayan';
  if (weightKg !== undefined && weightKg > PARCEL_MAX_KG) return null;
  if (DOCUMENT.test(said)) return 'document';
  if (PARCEL.test(said)) return 'parcel';
  return null;
}

/** What the booking form is opened with. Only what was said — nothing guessed. */
export interface ParcelPrefill {
  kind: ParcelKind;
  from_line?: string;
  from_city?: string;
  to_line?: string;
  to_city?: string;
  weight_kg?: number;
  description?: string;
  /** From a photo of a label or note: only what it shows. */
  from_name?: string;
  from_phone?: string;
  from_country?: string;
  to_name?: string;
  to_phone?: string;
  to_country?: string;
  /** More than one piece in the photo. */
  pieces?: number;
  /** ZIP or postal code, from a label or what was said. */
  from_zip?: string;
  to_zip?: string;
  /** For a box going abroad. */
  freight_mode?: 'sea' | 'air';
  /** One piece's outer size, when stated. */
  length_cm?: number;
  width_cm?: number;
  height_cm?: number;
}

/**
 * "Abu Dhabi" is a city; "12 Elm St" is a street. A place with a digit in it
 * is read as the street line, anything else as the city. The form shows both
 * fields, so a wrong guess is one tap to move.
 */
function place(text: string): { line?: string; city?: string } {
  const t = text.trim();
  if (!t) return {};
  return /\d/.test(t) ? { line: t } : { city: t };
}

export const KIND_LABEL: Record<ParcelKind, string> = {
  parcel: 'Parcel',
  document: 'Documents',
  balikbayan: 'Balikbayan box',
};

export function parcelPrefill(kind: ParcelKind, parsed: Pick<ParsedMove, 'from' | 'to' | 'weightKg'>): ParcelPrefill {
  const from = place(parsed.from);
  const to = place(parsed.to);
  const out: ParcelPrefill = { kind };
  if (from.line) out.from_line = from.line;
  if (from.city) out.from_city = from.city;
  if (to.line) out.to_line = to.line;
  if (to.city) out.to_city = to.city;
  if (parsed.weightKg !== undefined) out.weight_kg = parsed.weightKg;
  if (kind !== 'parcel') out.description = KIND_LABEL[kind];
  return out;
}

/** "Parcel · 1 kg · Abu Dhabi → Dubai" — what was read, and only that. */
export function describeParcel(p: ParcelPrefill): string {
  const from = p.from_city ?? p.from_line;
  const to = p.to_city ?? p.to_line;
  const parts: string[] = [KIND_LABEL[p.kind]];
  if (p.pieces && p.pieces > 1) parts.push(`${p.pieces} pieces`);
  if (p.weight_kg !== undefined) parts.push(`${p.weight_kg} kg`);
  if (from && to) parts.push(`${from} → ${to}`);
  else if (to) parts.push(`to ${to}`);
  else if (from) parts.push(`from ${from}`);
  return parts.join(' · ');
}

/** What the customer still has to give. The form asks for each of these. */
export function stillNeeded(p: ParcelPrefill): string[] {
  const need: string[] = [];
  if (!p.from_line) need.push('pickup street');
  if (!p.from_city) need.push('pickup city');
  if (!p.to_line) need.push('drop-off street');
  if (!p.to_city) need.push('drop-off city');
  if (p.weight_kg === undefined) need.push('weight');
  if (!p.to_name || !p.to_phone) need.push('who receives it');
  return need;
}

/** "Still needed: weight, pickup city." — or nothing, when nothing is. */
export function stillNeededLine(p: ParcelPrefill): string {
  const need = stillNeeded(p);
  return need.length ? `Still needed: ${need.join(', ')}.` : '';
}
