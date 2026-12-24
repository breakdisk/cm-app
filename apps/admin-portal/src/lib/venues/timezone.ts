import { minuteToHhmm } from "@/lib/api/venues";

export interface VenueOffset {
  label: string;
  minutes: number;
}

/**
 * Common offsets, spelled out. Both live markets are DST-free, which is what
 * makes a fixed offset safe here — a venue in a DST country needs an IANA zone
 * on the column first.
 */
export const OFFSETS: VenueOffset[] = [
  { label: "UTC+08:00 — Philippines", minutes: 480 },
  { label: "UTC+04:00 — UAE", minutes: 240 },
  { label: "UTC+07:00 — Thailand, Vietnam", minutes: 420 },
  { label: "UTC+09:00 — Japan, Korea", minutes: 540 },
  { label: "UTC+00:00", minutes: 0 },
];

/** `240` -> `"UTC+04:00"`. */
export function offsetLabel(minutes: number): string {
  return `UTC${minutes >= 0 ? "+" : "\u2212"}${minuteToHhmm(Math.abs(minutes))}`;
}

/**
 * What a new venue starts on: the operator's own offset when it is one we
 * offer. A fixed Philippine default closed a UAE venue four hours early, and
 * the only symptom was a code that refused to scan.
 *
 * `browserOffset` is `Date#getTimezoneOffset`, which is UTC minus local.
 */
export function defaultOffset(browserOffset: number): number {
  const minutes = 0 - browserOffset;
  return OFFSETS.some((o) => o.minutes === minutes) ? minutes : OFFSETS[0].minutes;
}

/**
 * The choices for a venue that already has an offset. One set through the API
 * may not be in the list, and a select with no matching option would show the
 * first one and save it.
 */
export function offsetOptions(current: number): VenueOffset[] {
  return OFFSETS.some((o) => o.minutes === current)
    ? OFFSETS
    : [{ label: offsetLabel(current), minutes: current }, ...OFFSETS];
}

/** The clock on the venue's wall, `"18:30"`. */
export function localTimeAt(offsetMinutes: number, now: Date): string {
  const utc = now.getUTCHours() * 60 + now.getUTCMinutes();
  return minuteToHhmm((((utc + offsetMinutes) % 1440) + 1440) % 1440);
}
