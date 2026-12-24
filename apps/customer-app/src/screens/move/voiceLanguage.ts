/** The language the phone listens for, and the names it should expect to hear. */
import * as SecureStore from 'expo-secure-store';

export type VoiceLanguage = 'en-PH' | 'fil-PH';

export const VOICE_LANGUAGES: Record<VoiceLanguage, string> = { 'en-PH': 'English', 'fil-PH': 'Filipino' };

/** What a phone without the chosen language gets. */
const FALLBACK = 'en-US';
const KEY = 'voice_language';

let chosen: VoiceLanguage = 'en-PH';
const refused = new Set<VoiceLanguage>();

/** The customer's last choice, kept between launches. */
export async function loadVoiceLanguage(): Promise<VoiceLanguage> {
  try {
    const saved = await SecureStore.getItemAsync(KEY);
    if (saved && saved in VOICE_LANGUAGES) chosen = saved as VoiceLanguage;
  } catch {
    // The default works too.
  }
  return chosen;
}

export function chooseVoiceLanguage(next: VoiceLanguage): void {
  chosen = next;
  SecureStore.setItemAsync(KEY, next).catch(() => {});
}

/** The code to hand the recogniser. */
export function listeningLanguage(): string {
  return refused.has(chosen) ? FALLBACK : chosen;
}

/** True when the phone turned the chosen language down and should listen again in US English. */
export function fallBackLanguage(errorCode: string | null | undefined): boolean {
  if (errorCode !== 'language-not-supported' || refused.has(chosen)) return false;
  refused.add(chosen);
  return true;
}

/**
 * Hints for Android 13+ and iOS: names a general recogniser hears as ordinary
 * words. A phone may ignore them.
 */
export const PLACE_HINTS: string[] = [
  'balikbayan box', 'barangay', 'subdivision', 'Block', 'Lot', 'Phase', 'Villa',
  // Metro Manila
  'Las Piñas City', 'Muntinlupa City', 'Parañaque City', 'Makati City', 'Taguig City', 'Pasay City', 'Pasig City',
  'Mandaluyong City', 'Marikina City', 'Quezon City', 'Caloocan City', 'Malabon City', 'Navotas City',
  'Valenzuela City', 'San Juan City', 'Manila', 'Pateros', 'BF Homes', 'BF Martinville', 'Alabang',
  // Provinces and cities
  'Antipolo City', 'Rizal', 'Cainta', 'Taytay', 'Cavite', 'Bacoor', 'Imus', 'Dasmariñas', 'General Trias', 'Laguna',
  'Santa Rosa', 'Calamba', 'Biñan', 'San Pedro', 'Batangas', 'Lipa City', 'Bulacan', 'Malolos', 'Meycauayan',
  'Pampanga', 'Angeles City', 'San Fernando', 'Tarlac', 'Pangasinan', 'Dagupan', 'Baguio City', 'Ilocos', 'Laoag',
  'Vigan', 'Cagayan', 'Tuguegarao', 'Isabela', 'Nueva Ecija', 'Cabanatuan', 'Quezon Province', 'Lucena City', 'Bicol',
  'Naga City', 'Legazpi City', 'Iloilo City', 'Bacolod City', 'Cebu City', 'Mandaue City', 'Lapu-Lapu City',
  'Tacloban City', 'Dumaguete', 'Bohol', 'Tagbilaran', 'Davao City', 'Cagayan de Oro', 'General Santos City',
  'Zamboanga City', 'Butuan City', 'Iligan City',
  // UAE
  'Dubai', 'Deira', 'Al Rigga', 'Muraqqabat', 'Bur Dubai', 'Karama', 'Satwa', 'Al Quoz', 'Al Barsha', 'Jumeirah',
  'Sharjah', 'Ajman', 'Abu Dhabi', 'Mussafah', 'Al Ain', 'Ras Al Khaimah', 'Fujairah',
];
