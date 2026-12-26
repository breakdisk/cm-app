/**
 * A photo of an ID or passport.
 *
 * The phone's document scanner (ML Kit on Android, VisionKit on iOS) finds the
 * edges of the document, cuts it out and straightens it. On Android it also
 * takes a saved photo, through the gallery button inside the scanner.
 *
 * The photo pickers find no edges. Where they are used, the crop has no fixed
 * shape: a 4:3 frame cannot hold an ID card without cutting it. iOS only crops
 * to a square, so there the photo is kept whole.
 */
import { Alert, Platform } from 'react-native';
import * as ImagePicker from 'expo-image-picker';
import { keepScan } from '../services/passport';

const WHOLE = { quality: 1, allowsEditing: Platform.OS === 'android', base64: false };

/** Under the buttons, where the scanner can also take a saved photo. */
export const SAVED_PHOTO_HINT = Platform.OS === 'android'
  ? 'Scan finds the edges for you. For a saved photo, tap Scan, then the gallery button.'
  : 'Scan finds the edges for you.';

const firstUri = (result: ImagePicker.ImagePickerResult) =>
  (!result.canceled && result.assets?.[0]?.uri) || null;

/** Null: the customer closed it, or was told why it cannot open. */
export async function scanDocument(): Promise<string | null> {
  try {
    // Loaded here: a phone without the scanner fails on loading it.
    const DocumentScanner = require('react-native-document-scanner-plugin').default as typeof import('react-native-document-scanner-plugin').default;
    const { scannedImages, status } = await DocumentScanner.scanDocument({
      maxNumDocuments: 1,
      croppedImageQuality: 90,
    });
    const scan = status === 'cancel' ? null : scannedImages?.[0];
    return scan ? keepScan(scan) : null;
  } catch {
    // No scanner on this phone (no Play Services, too little memory): the camera.
  }
  try {
    const perm = await ImagePicker.requestCameraPermissionsAsync();
    if (!perm.granted) {
      Alert.alert('Permission needed', 'Go to Settings and allow camera access.');
      return null;
    }
    return firstUri(await ImagePicker.launchCameraAsync(WHOLE));
  } catch {
    Alert.alert('Error', 'Could not open the camera. Please try again.');
    return null;
  }
}

/** A saved photo, cropped by hand. Null as above. */
export async function pickDocument(): Promise<string | null> {
  try {
    const perm = await ImagePicker.requestMediaLibraryPermissionsAsync();
    if (!perm.granted) {
      Alert.alert('Permission needed', 'Go to Settings and allow photo library access.');
      return null;
    }
    return firstUri(await ImagePicker.launchImageLibraryAsync({ mediaTypes: ['images'] as any, ...WHOLE }));
  } catch {
    Alert.alert('Error', 'Could not open the photo library. Please try again.');
    return null;
  }
}
