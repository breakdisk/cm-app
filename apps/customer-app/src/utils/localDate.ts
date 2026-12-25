/**
 * Calendar days as "YYYY-MM-DD" in the phone's own time zone. Never
 * `toISOString()`, which gives the UTC day and is a day off for part of it.
 */
const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July',
  'August', 'September', 'October', 'November', 'December'];

const pad = (n: number) => String(n).padStart(2, '0');

export const dayKey = (date: Date) =>
  `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;

/** Noon, so a clock change can never move it to another day. */
function parse(key: string): Date {
  const [y, m, d] = key.split('-').map(Number);
  return new Date(y, m - 1, d, 12);
}

export function addDays(key: string, days: number): string {
  const date = parse(key);
  date.setDate(date.getDate() + days);
  return dayKey(date);
}

/** "Tue 29 Dec". */
export function dayLabel(key: string): string {
  const d = parse(key);
  return `${DAYS[d.getDay()].slice(0, 3)} ${d.getDate()} ${MONTHS[d.getMonth()].slice(0, 3)}`;
}

/** "Tuesday 29 December", for screen readers. */
export function longDayLabel(key: string): string {
  const d = parse(key);
  return `${DAYS[d.getDay()]} ${d.getDate()} ${MONTHS[d.getMonth()]}`;
}

/** A server date or date-time, as a day label. */
export const formatDay = (value: string) => dayLabel(value.length > 10 ? dayKey(new Date(value)) : value);
