/**
 * Take or choose a photo for the agent. Shared by the home composer and the
 * chat's input row.
 */
import { Alert } from 'react-native';
import * as ImagePicker from 'expo-image-picker';
import { processKycImage } from '../../utils/imageProcessing';
import type { PhotoHandoff } from './photoIntent';

async function pick(source: 'camera' | 'library', onPhoto: (p: PhotoHandoff) => void, onBusy?: (busy: boolean) => void) {
  try {
    const perm = source === 'camera'
      ? await ImagePicker.requestCameraPermissionsAsync()
      : await ImagePicker.requestMediaLibraryPermissionsAsync();
    if (!perm.granted) {
      Alert.alert('Permission needed', `Allow ${source === 'camera' ? 'camera' : 'photo'} access in Settings, or type it instead.`);
      return;
    }
    const result = source === 'camera'
      ? await ImagePicker.launchCameraAsync({ quality: 1, base64: false })
      : await ImagePicker.launchImageLibraryAsync({ mediaTypes: ['images'] as any, quality: 1, base64: false });
    if (result.canceled || !result.assets?.length) return;
    onBusy?.(true);
    const uri = result.assets[0]!.uri;
    // Down to 1280px: a label stays legible and the upload stays small.
    const { base64, contentType } = await processKycImage(uri);
    onPhoto({ uri, base64, mediaType: contentType });
  } catch {
    Alert.alert('Photo', "Couldn't open that photo. Try again, or type it instead.");
  } finally {
    onBusy?.(false);
  }
}

export function choosePhoto(onPhoto: (p: PhotoHandoff) => void, onBusy?: (busy: boolean) => void) {
  Alert.alert('Add a photo', 'The parcel, its label, or a note with both addresses.', [
    { text: 'Take a photo', onPress: () => pick('camera', onPhoto, onBusy) },
    { text: 'Choose from photos', onPress: () => pick('library', onPhoto, onBusy) },
    { text: 'Cancel', style: 'cancel' },
  ]);
}
