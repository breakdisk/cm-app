import type { ItemDims } from './scan';

/**
 * Reads a move request out of the Home prompt.
 *
 * Client-side and deliberately modest. The part-2 handoff wants intent and
 * parsing on the server ("Classification belongs on the server"); until that
 * exists, this only pre-fills the plan screen. Every value it produces is shown
 * back as an editable field, and nothing is priced from it — the quote is the
 * server's, from what the customer confirms.
 */

/**
 * Exactly the handoff's pattern. Narrow on purpose: "help", "driver" and
 * "broken" are ordinary move vocabulary and must not route to support.
 */
export const SUPPORT_HINTS =
  /damaged|my claim|refund|invoice|receipt|where is my (box|move|delivery|driver|stuff)|reschedul|running late|never arrived|didn't arrive|missing (box|item|carton|piece)|complain|wrong address|overcharg/i;

export type Intent = 'support' | 'book';

/** Support only when the words match and there is a job to ask about. With no
 *  active job the same words are a booking request. */
export function classifyIntent(text: string, hasActiveJob: boolean): Intent {
  return hasActiveJob && SUPPORT_HINTS.test(text) ? 'support' : 'book';
}

export interface ParsedItem {
  name: string;
  qty: number;
  /** Set by an item scan on the plan screen; the prompt parser never sets it. */
  dims?: ItemDims;
}

export interface ParsedMove {
  items: ParsedItem[];
  from: string;
  to: string;
  when: string;
  /** A stated total weight ("1 kg", "500 g"). Absent when none was said. */
  weightKg?: number;
}

// A time needs am/pm or minutes: "at 12 Elm St" is an address, not noon.
const WHEN =
  /\b(today|tonight|tomorrow|this (?:morning|afternoon|evening|weekend)|next week|(?:on )?(?:mon|tues|wednes|thurs|fri|satur|sun)day|at \d{1,2}(?::\d{2}\s*(?:am|pm)?|\s*(?:am|pm)))\b|\b\d{1,2}(?::\d{2})?\s*(?:am|pm)\b/gi;

const LEADING_VERB = /^(?:please\s+)?(?:(?:i|we)\s+(?:want|need|would like|'d like)\s+to\s+)?(?:move|moving|haul|deliver|send|ship|take|bring|pick up|get)\s+/i;

/** "1 kg", "1.5kg", "2 kilos", "500 g". Grams only with a space-free unit
 *  word, so "2 g" reads but "2 glasses" does not. */
const WEIGHT = /\b(\d+(?:[.,]\d+)?)\s*(kgs?|kilos?|kilograms?|grams?|g)\b/i;

/** Words that announce a direction and would otherwise end an item's name. */
const DIRECTION_TAIL = /\s+(?:going|heading|headed|bound|that goes|which goes)$/i;

export function readWeightKg(text: string): number | undefined {
  const m = text.match(WEIGHT);
  if (!m) return undefined;
  const n = Number(m[1].replace(',', '.'));
  if (!Number.isFinite(n) || n <= 0) return undefined;
  return /^g|^gram/i.test(m[2]) ? n / 1000 : n;
}
const ARTICLE = /^(?:my|the|our|a|an|some)\s+/i;
const NUMBER_WORDS: Record<string, number> = {
  one: 1, two: 2, three: 3, four: 4, five: 5, six: 6, seven: 7, eight: 8, nine: 9, ten: 10,
};

function tidy(s: string): string {
  return s.replace(/\s+/g, ' ').replace(/^[\s,.;:-]+|[\s,.;:-]+$/g, '');
}

function toItem(raw: string): ParsedItem | null {
  const text = tidy(raw.replace(LEADING_VERB, '').replace(ARTICLE, ''));
  if (!text) return null;
  const digits = text.match(/^(\d+)\s+(.+)$/);
  if (digits) return { qty: Number(digits[1]), name: digits[2] };
  // "two pallets", not "one-bedroom apartment": the number word must stand alone.
  const word = text.match(/^([a-z]+)\s+(.+)$/i);
  if (word && NUMBER_WORDS[word[1].toLowerCase()] !== undefined) {
    return { qty: NUMBER_WORDS[word[1].toLowerCase()], name: word[2] };
  }
  return { qty: 1, name: text };
}

export function parsePrompt(input: string): ParsedMove {
  let text = input.trim();

  const when = tidy((text.match(WHEN) ?? []).map(tidy).join(' '));
  text = tidy(text.replace(WHEN, ' '));

  const weightKg = readWeightKg(text);
  text = tidy(text.replace(WEIGHT, ' '));

  // The request phrase first: the "to" in "I want to send" is not a
  // destination.
  text = text.replace(LEADING_VERB, '');

  let from = '';
  let to = '';
  const fromTo = text.match(/\bfrom\s+(.+?)\s+to\s+(.+)$/i);
  // "… going to Dubai from Abu Dhabi": the destination named first. The
  // destination is after the LAST "to", so a request phrase the verb strip
  // missed ("pls i want to send …", a stray keystroke) never becomes it.
  const toFrom = text.match(/\s+to\s+((?:(?!\s+to\s).)+?)\s+from\s+(.+)$/i);
  const toOnly = text.match(/\s+to\s+((?:(?!\s+to\s).)+)$/i);
  if (fromTo && fromTo.index !== undefined) {
    from = tidy(fromTo[1]);
    to = tidy(fromTo[2]);
    text = text.slice(0, fromTo.index);
  } else if (toFrom && toFrom.index !== undefined) {
    to = tidy(toFrom[1]);
    from = tidy(toFrom[2]);
    text = text.slice(0, toFrom.index);
  } else if (toOnly && toOnly.index !== undefined) {
    to = tidy(toOnly[1]);
    text = text.slice(0, toOnly.index);
  }

  const items = tidy(text)
    .replace(DIRECTION_TAIL, '')
    .split(/,|\band\b|\+|&/i)
    .map(toItem)
    .filter((i): i is ParsedItem => i !== null);

  return weightKg !== undefined ? { items, from, to, when, weightKg } : { items, from, to, when };
}

/** "3 items · 1 pickup · 1 drop-off · tomorrow at 2 PM" — the thinking screen's
 *  first line, from what was actually read, never invented. */
export function describeParse(p: ParsedMove): string {
  const count = p.items.reduce((n, i) => n + i.qty, 0);
  const parts = [`${count} item${count === 1 ? '' : 's'}`];
  if (p.from) parts.push('1 pickup');
  if (p.to) parts.push('1 drop-off');
  if (p.when) parts.push(p.when);
  return parts.join(' · ');
}
