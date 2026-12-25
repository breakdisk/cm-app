/** Documents go through the scanner; the pickers never force a frame shape. */
import * as ImagePicker from 'expo-image-picker';
import DocumentScanner from 'react-native-document-scanner-plugin';
import { pickDocument, scanDocument } from '../documentPhoto';

jest.mock('../../services/passport', () => ({ keepScan: (uri: string) => `kept:${uri}` }));
jest.mock('react-native-document-scanner-plugin', () => ({ __esModule: true, default: { scanDocument: jest.fn() } }));
jest.mock('expo-image-picker', () => ({
  launchCameraAsync: jest.fn(), launchImageLibraryAsync: jest.fn(),
  requestCameraPermissionsAsync: jest.fn(async () => ({ granted: true })),
  requestMediaLibraryPermissionsAsync: jest.fn(async () => ({ granted: true })),
}));

const scan = DocumentScanner.scanDocument as jest.Mock;
const camera = ImagePicker.launchCameraAsync as jest.Mock;
const library = ImagePicker.launchImageLibraryAsync as jest.Mock;
const photo = (uri: string) => ({ canceled: false, assets: [{ uri }] });

beforeEach(() => jest.clearAllMocks());

test('the scanned page is used, and closing the scanner opens nothing else', async () => {
  scan.mockResolvedValueOnce({ status: 'success', scannedImages: ['file:///scan.jpg'] });
  await expect(scanDocument()).resolves.toBe('kept:file:///scan.jpg');
  scan.mockResolvedValueOnce({ status: 'cancel' });
  await expect(scanDocument()).resolves.toBeNull();
  expect(camera).not.toHaveBeenCalled();
});

test('a phone without the scanner uses the camera', async () => {
  scan.mockRejectedValueOnce(new Error('unavailable'));
  camera.mockResolvedValueOnce(photo('file:///cam.jpg'));
  await expect(scanDocument()).resolves.toBe('file:///cam.jpg');
  expect(camera.mock.calls[0][0]).not.toHaveProperty('aspect');
});

test('a saved photo keeps its shape', async () => {
  library.mockResolvedValueOnce(photo('file:///saved.jpg'));
  await expect(pickDocument()).resolves.toBe('file:///saved.jpg');
  expect(library.mock.calls[0][0]).not.toHaveProperty('aspect');
  library.mockResolvedValueOnce({ canceled: true, assets: null });
  await expect(pickDocument()).resolves.toBeNull();
});
