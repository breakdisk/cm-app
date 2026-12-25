/** Where the phone is now: a pin for the driver, and the address it stands at. */
import * as Location from 'expo-location';

export interface Place {
  lat: number;
  lng: number;
  /** What the phone knows of the address; '' where it knows nothing. */
  line1: string;
  city: string;
  zip: string;
  country: string;
}

/** Why there is no pin; `message` is for the customer. */
export class NoPlaceError extends Error {}

/** A pin further off than this sends the driver to the wrong street. */
const PRECISE_M = 200;
const FIX_TIMEOUT_MS = 20_000;

/** Asks for permission unless `quiet`; then `null` when it isn't given yet. */
export async function currentPlace(quiet = false): Promise<Place | null> {
  const { status } = quiet
    ? await Location.getForegroundPermissionsAsync()
    : await Location.requestForegroundPermissionsAsync();
  if (status !== 'granted') {
    if (quiet) return null;
    throw new NoPlaceError('Allow location access in your phone settings, or type the address.');
  }

  const { latitude, longitude, accuracy } = (await position()).coords;
  if (accuracy != null && accuracy > PRECISE_M) {
    throw new NoPlaceError('Your phone gives only a rough location. Turn on precise location, or type the address.');
  }

  // Without the words of the address the pin still stands.
  const found = await Location.reverseGeocodeAsync({ latitude, longitude }).catch(() => []);
  const g = found[0];
  return {
    lat: latitude,
    lng: longitude,
    line1: [g?.streetNumber, g?.street].filter(Boolean).join(' ') || g?.district || '',
    city: g?.city || g?.subregion || g?.region || '',
    zip: g?.postalCode || '',
    country: g?.isoCountryCode || '',
  };
}

async function position() {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<never>((_, reject) => {
    timer = setTimeout(
      () => reject(new NoPlaceError("Your phone couldn't find where you are. Try again near a window, or type the address.")),
      FIX_TIMEOUT_MS,
    );
  });
  try {
    return await Promise.race([Location.getCurrentPositionAsync({ accuracy: Location.Accuracy.High }), late]);
  } finally {
    clearTimeout(timer);
  }
}

const same = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

/**
 * Is the pin still where the typed address is? A floor or a villa number may be
 * added to the street; another street, city or country is another place.
 */
export function pinFits(place: Place, typed: { line1: string; city: string; country: string }): boolean {
  return (!place.line1 || typed.line1.toLowerCase().includes(place.line1.toLowerCase()))
    && (!place.city || same(place.city, typed.city))
    && (!place.country || same(place.country, typed.country));
}
