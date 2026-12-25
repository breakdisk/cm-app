/**
 * The sender's passport, needed for the customs papers of a box.
 *
 * It is stored by the compliance service on the signed-in sender's own profile,
 * the same place the profile's identity check uses. Nothing here logs the number
 * or puts it in a shipment or in Redux.
 */
import { Directory, File, Paths } from 'expo-file-system';
import * as SecureStore from 'expo-secure-store';
import { Platform } from 'react-native';
import { complianceApi } from './api/compliance';
import { processKycImage, type KycContentType } from '../utils/imageProcessing';

/** A photo kept for an offline booking. Its number is in the secure store. */
export interface KeptPassport { uri: string; contentType: KycContentType }

export interface PassportOnFile { status: string; reason?: string | null }

const HELD = ['submitted', 'under_review', 'approved'];
/** On file and usable as it is: waiting for review, or approved. */
export const isHeld = (p: PassportOnFile | null) => !!p && HELD.includes(p.status);

/** The number as it is filed, or null when it is not one. */
export function passportNumber(typed: string): string | null {
  const n = typed.replace(/\s/g, '').toUpperCase();
  return /^[A-Z0-9]{6,12}$/.test(n) && /\d/.test(n) ? n : null;
}

/** A server that does not name document types reads as nothing on file. */
export async function passportOnFile(): Promise<PassportOnFile | null> {
  const { documents } = await complianceApi.getProfile();
  const newest = documents
    .filter(d => d.document_type_code === 'passport' && d.status !== 'superseded')
    .sort((a, b) => b.submitted_at.localeCompare(a.submitted_at))[0];
  return newest ? { status: newest.status, reason: newest.rejection_reason } : null;
}

function remove(entry: () => File | Directory): void {
  try {
    const found = entry();
    if (found.exists) found.delete();
  } catch {
    // Already gone, or no file system here (web).
  }
}

/** A temporary copy the camera or the library left in the cache. */
export function discardPhoto(uri: string): void {
  remove(() => new File(uri));
}

const SCANS = 'DocumentScans';

/**
 * A scan, moved from where the scanner left it (on iOS a folder that is backed
 * up) to a cache folder that sign-out empties. Where it cannot be moved, it
 * stays usable where it is.
 */
export function keepScan(uri: string): string {
  try {
    const own = new Directory(Paths.cache, SCANS);
    own.create({ intermediates: true, idempotent: true });
    const file = new File(uri);
    file.move(new File(own, `${Date.now()}.jpg`));
    return file.uri;
  } catch {
    return uri;
  }
}

async function compress(uri: string) {
  const image = await processKycImage(uri);
  discardPhoto(image.uri);
  return image;
}

async function send(number: string, base64: string, contentType: KycContentType): Promise<void> {
  await complianceApi.uploadDocument({
    document_type_code: 'passport',
    document_number: number,
    file_base64: base64,
    content_type: contentType,
  });
}

/** Resolves only once the server has accepted it. */
export async function uploadPassport(uri: string, number: string): Promise<void> {
  const image = await compress(uri);
  await send(number, image.base64, image.contentType);
  discardPhoto(uri);
}

// Neither goes into a backup. Android's is off for the whole app (app.json); on
// iOS only the cache is left out, and a photo the system clears from it reads
// as gone. The number stays readable for the background sync.
const folder = () => new Directory(Platform.OS === 'ios' ? Paths.cache : Paths.document, 'passports');
const THIS_PHONE_ONLY = { keychainAccessible: SecureStore.AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY };
const numberKey = (bookingId: string) => `passport_no_${bookingId}`;

/** Into the app's private storage, to go with a queued booking. */
export async function keepPassport(bookingId: string, uri: string, number: string): Promise<KeptPassport> {
  const image = await compress(uri);
  folder().create({ intermediates: true, idempotent: true });
  const file = new File(folder(), bookingId);
  file.write(image.base64, { encoding: 'base64' });
  await SecureStore.setItemAsync(numberKey(bookingId), number, THIS_PHONE_ONLY);
  discardPhoto(uri);
  return { uri: file.uri, contentType: image.contentType };
}

/**
 * False when the copy is gone; throws when the upload fails, keeping it.
 * The photo was only asked for because the app was offline and could not see
 * one on file: when there is, it stays, and is not sent back to review.
 * `checkSession` throws once the customer who queued it has signed out.
 */
export async function uploadKeptPassport(
  bookingId: string, kept: KeptPassport, checkSession: () => void,
): Promise<boolean> {
  if (isHeld(await passportOnFile())) return true;
  const file = new File(kept.uri);
  const number = await SecureStore.getItemAsync(numberKey(bookingId));
  if (!number || !file.exists) return false;
  const base64 = await file.base64();
  checkSession();
  await send(number, base64, kept.contentType);
  return true;
}

export async function deletePassportCopy(bookingId: string, kept?: KeptPassport): Promise<void> {
  if (kept) remove(() => new File(kept.uri));
  await SecureStore.deleteItemAsync(numberKey(bookingId)).catch(() => {});
}

/** Sign-out: every copy on the phone, the picker's temporary ones included. */
export async function deleteAllPassportCopies(bookingIds: string[]): Promise<void> {
  remove(folder);
  remove(() => new Directory(Paths.cache, 'ImagePicker'));
  remove(() => new Directory(Paths.cache, 'ImageManipulator'));
  remove(() => new Directory(Paths.cache, SCANS));
  await Promise.all(bookingIds.map(id => deletePassportCopy(id)));
}
