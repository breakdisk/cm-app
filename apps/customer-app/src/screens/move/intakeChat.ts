/**
 * What the agent says between readings, and what it tells the reader it asked.
 * Built on the device from the card, so no second model call. Pure.
 */
import type { ReadContext } from '../../services/api/photoRead';
import { KIND_LABEL } from './parcelIntent';
import {
  fieldLabel, missingDetails, type DetailField, type PartyDetails, type ShipmentDetails,
} from './intakeDetails';

export interface Question {
  text: string;
  /** What it asks for, so a short answer can be placed. */
  asked: DetailField[];
}

function list(parts: string[]): string {
  if (parts.length < 2) return parts.join('');
  return `${parts.slice(0, -1).join(', ')} and ${parts[parts.length - 1]}`;
}

const keyOf = (f: DetailField) => f.split('.')[1] as keyof PartyDetails;

/** Two or three things at a time: the receiver, then the sender, then the parcel. */
export function missingQuestion(d: ShipmentDetails): Question {
  const missing = missingDetails(d).map((m) => m.field);
  for (const side of ['receiver', 'sender'] as const) {
    const mine = missing.filter((f) => f.startsWith(`${side}.`));
    if (!mine.length) continue;
    const contact = mine.filter((f) => keyOf(f) === 'name' || keyOf(f) === 'phone');
    const place = mine.filter((f) => !contact.includes(f));
    // Who, then where, when there is too much of both for one breath.
    const asked = contact.length === 2 && place.length ? contact : [...contact, ...place].slice(0, 3);
    const names = asked.map((f) => fieldLabel(f).slice(side.length + 1));
    return { asked, text: `What is the ${side}'s ${list(names)}?` };
  }
  const weight = missing.includes('weightKg');
  const size = missing.includes('dimensions');
  const sizeAsk = 'what size is it in centimetres (length, width and height)?';
  if (weight && size) return { asked: ['weightKg', 'dimensions'], text: `What does it weigh, and ${sizeAsk}` };
  if (weight) return { asked: ['weightKg'], text: 'What does it weigh?' };
  if (size) return { asked: ['dimensions'], text: `W${sizeAsk.slice(1)}` };
  return { asked: [], text: 'That is everything I need. Check the card, then tap “Yes, this is correct”.' };
}

function partySummary(d: ShipmentDetails, side: 'sender' | 'receiver'): string | null {
  const p = d[side];
  const mine = (key: keyof PartyDetails) => (d.fromProfile.includes(`${side}.${key}`) ? '' : p[key].trim());
  const name = mine('name');
  const city = mine('city');
  const role = side === 'sender' ? 'sender' : 'receiver';
  if (name) return `${name}${city ? ` in ${city}` : ''} as the ${role}`;
  if (city) return `${city} as the ${side === 'sender' ? 'pickup city' : 'destination'}`;
  return mine('phone') || mine('address') || mine('zip') ? `some of the ${role}'s details` : null;
}

function firstLine(d: ShipmentDetails): string {
  const parts = [partySummary(d, 'receiver'), partySummary(d, 'sender')].filter((x): x is string => !!x);
  if (d.description && d.description !== KIND_LABEL[d.kind]) parts.push(d.description);
  else if (d.kind !== 'parcel') parts.push(KIND_LABEL[d.kind].toLowerCase());
  if (d.weightKg) parts.push(`a weight of ${d.weightKg} kg`);
  return parts.length ? `I have ${list(parts)}.` : '';
}

/** What the reading gave (first) or added (later). */
export function understoodLine(prev: ShipmentDetails | null, next: ShipmentDetails): string {
  if (!prev) return firstLine(next);
  const got: string[] = [];
  for (const side of ['receiver', 'sender'] as const) {
    const changed = (['name', 'phone', 'address', 'city', 'country', 'zip'] as const)
      .filter((key) => next[side][key] !== prev[side][key] && next[side][key].trim())
      // A country read off a city or a number is not worth announcing.
      .filter((key, _i, all) => key !== 'country' || all.length === 1)
      .map((key) => fieldLabel(`${side}.${key}`).slice(side.length + 1));
    if (changed.length) got.push(`the ${side}'s ${list(changed)}`);
  }
  if (next.kind !== prev.kind) got.push('the kind of shipment');
  else if (next.description !== prev.description) got.push('what is being sent');
  if (next.pieces !== prev.pieces) got.push('the number of pieces');
  if (next.weightKg !== prev.weightKg) got.push('the weight');
  if (next.length !== prev.length || next.width !== prev.width || next.height !== prev.height) got.push('the size');
  if (next.freight !== prev.freight) got.push('how it travels');
  return got.length ? `Got ${list(got)}.` : "I didn't catch a new detail in that.";
}

export function replyText(prev: ShipmentDetails | null, next: ShipmentDetails): Question {
  const q = missingQuestion(next);
  return { asked: q.asked, text: [understoodLine(prev, next), q.text].filter(Boolean).join(' ') };
}

/** The reader's names for the card's fields. */
function wireName(f: DetailField): string {
  if (f === 'weightKg') return 'weight_kg';
  if (f === 'dimensions') return 'dimensions_cm';
  return f.replace(/\.zip$/, '.postal_code');
}

const MAX_VALUE = 200;

/** What was just asked and what the card holds, for reading a short answer. */
export function readContext(d: ShipmentDetails, asked: DetailField[]): ReadContext {
  const current: Record<string, string> = {};
  const put = (key: string, value: string) => {
    const v = value.trim().slice(0, MAX_VALUE);
    if (v) current[key] = v;
  };
  for (const side of ['sender', 'receiver'] as const) {
    for (const key of ['name', 'phone', 'address', 'city', 'country', 'zip'] as const) {
      put(wireName(`${side}.${key}`), d[side][key]);
    }
  }
  put('weight_kg', d.weightKg);
  if (d.length && d.width && d.height) put('dimensions_cm', `${d.length}x${d.width}x${d.height}`);
  if (d.pieces > 1) put('pieces', String(d.pieces));
  put('description', d.description);
  return { asked: asked.map(wireName), current };
}
