import { addDays, dayKey, dayLabel, formatDay } from '../localDate';

test('a day key is the local day, not the UTC one', () => {
  expect(dayKey(new Date(2026, 11, 25, 0, 5))).toBe('2026-12-25');
  expect(dayKey(new Date(2026, 11, 25, 23, 55))).toBe('2026-12-25');
});

test.each([['2026-03-01'], ['2026-10-01'], ['2026-12-25']])('61 days from %s never repeat or skip across clock changes', (from) => {
  const days = Array.from({ length: 61 }, (_, i) => addDays(from, i));
  expect(new Set(days).size).toBe(61);
  days.slice(1).forEach((d, i) => {
    expect((Date.parse(d) - Date.parse(days[i])) / 86_400_000).toBe(1);
  });
});

test('months and years roll over', () => {
  expect(addDays('2026-12-25', 60)).toBe('2027-02-23');
  expect(addDays('2028-02-28', 1)).toBe('2028-02-29');
});

test('labels', () => {
  expect(dayLabel('2026-12-29')).toBe('Tue 29 Dec');
  expect(formatDay('2027-01-24')).toBe('Sun 24 Jan');
});
