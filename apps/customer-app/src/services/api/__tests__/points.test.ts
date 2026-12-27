import { pointValue, type MyPoints } from '../points';

const POINTS: MyPoints = {
  enabled: true, balance: 300, earned_total: 300, tier: 'Silver', percent: 5, next_tier: null,
};

test('a point is worth what the server says, in that currency', () => {
  const points = { ...POINTS, cents_per_point: { AED: 1, PHP: 20 } };
  expect(pointValue(points, 'AED')).toBe(1);
  expect(pointValue(points, 'PHP')).toBe(20);
  expect(pointValue(points, 'USD')).toBe(0);
});

test('a server without values keeps the peso one, and no other', () => {
  expect(pointValue(POINTS, 'PHP')).toBe(10);
  expect(pointValue(POINTS, 'AED')).toBe(0);
});
