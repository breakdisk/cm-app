import * as Location from 'expo-location';
import { NoPlaceError, currentPlace, pinFits } from '../currentPlace';

jest.mock('expo-location', () => ({
  Accuracy: { High: 4 },
  getForegroundPermissionsAsync: jest.fn(), requestForegroundPermissionsAsync: jest.fn(),
  getCurrentPositionAsync: jest.fn(), reverseGeocodeAsync: jest.fn(),
}));
const mocked = Location as jest.Mocked<typeof Location>;
const at = (accuracy: number | null) =>
  mocked.getCurrentPositionAsync.mockResolvedValue({ coords: { latitude: 24.45, longitude: 54.38, accuracy } } as any);
const PLACE = { lat: 24.45, lng: 54.38, line1: '5 Corniche Road', city: 'Abu Dhabi', zip: '', country: 'AE' };

beforeEach(() => {
  jest.resetAllMocks();
  mocked.requestForegroundPermissionsAsync.mockResolvedValue({ status: 'granted' } as any);
  mocked.getForegroundPermissionsAsync.mockResolvedValue({ status: 'granted' } as any);
  mocked.reverseGeocodeAsync.mockResolvedValue([
    { streetNumber: '5', street: 'Corniche Road', city: 'Abu Dhabi', isoCountryCode: 'AE', postalCode: null },
  ] as any);
  at(12);
});

test('a precise position with its address', async () => {
  expect(await currentPlace()).toEqual(PLACE);
});

test('the pin stands without the words of the address', async () => {
  mocked.reverseGeocodeAsync.mockRejectedValue(new Error('no geocoder'));
  expect(await currentPlace()).toEqual({ ...PLACE, line1: '', city: '', country: '' });
});

test('a rough position is no pin', async () => {
  at(1_500);
  await expect(currentPlace()).rejects.toThrow(/precise location/);
});

test('quietly, it never asks for permission', async () => {
  mocked.getForegroundPermissionsAsync.mockResolvedValue({ status: 'undetermined' } as any);
  expect(await currentPlace(true)).toBeNull();
  expect(mocked.requestForegroundPermissionsAsync).not.toHaveBeenCalled();
  mocked.requestForegroundPermissionsAsync.mockResolvedValue({ status: 'denied' } as any);
  await expect(currentPlace()).rejects.toBeInstanceOf(NoPlaceError);
});

test('a phone that never answers gives up', async () => {
  jest.useFakeTimers();
  mocked.getCurrentPositionAsync.mockReturnValue(new Promise(() => {}));
  const gaveUp = expect(currentPlace()).rejects.toThrow(/couldn't find where you are/);
  await jest.advanceTimersByTimeAsync(20_000);
  await gaveUp;
  jest.useRealTimers();
});

test('the pin fits its own address with a floor added, and no other', () => {
  const typed = { line1: '5 Corniche Road', city: 'Abu Dhabi', country: 'AE' };
  expect(pinFits(PLACE, typed)).toBe(true);
  expect(pinFits(PLACE, { ...typed, line1: 'Floor 2, 5 corniche road', city: ' abu dhabi' })).toBe(true);
  expect(pinFits(PLACE, { ...typed, line1: '12 Marina Walk' })).toBe(false);
  expect(pinFits(PLACE, { ...typed, city: 'Dubai' })).toBe(false);
  expect(pinFits(PLACE, { ...typed, country: 'PH' })).toBe(false);
  expect(pinFits({ ...PLACE, line1: '' }, { ...typed, line1: 'Any street' })).toBe(true);
});
