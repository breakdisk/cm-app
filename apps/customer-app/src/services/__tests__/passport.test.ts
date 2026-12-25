/** The sender's passport: what is on file, what is uploaded, what stays on the phone. */
import {
  passportNumber, passportOnFile, uploadPassport,
  keepPassport, keepScan, uploadKeptPassport, deleteAllPassportCopies,
} from '../passport';
import { complianceApi } from '../api/compliance';
import * as SecureStore from 'expo-secure-store';

/** An in-memory phone: path -> base64. */
const mockFiles = new Map<string, string>();
jest.mock('expo-file-system', () => {
  const join = (parts: any[]) => parts.map(p => (typeof p === 'string' ? p : p.uri)).join('/');
  class Entry {
    uri: string;
    constructor(...parts: any[]) { this.uri = join(parts); }
  }
  class File extends Entry {
    get exists() { return mockFiles.has(this.uri); }
    write(data: string) { mockFiles.set(this.uri, data); }
    async base64() { return mockFiles.get(this.uri)!; }
    delete() { mockFiles.delete(this.uri); }
    move(to: File) {
      if (!this.exists) throw new Error('no such file');
      to.write(mockFiles.get(this.uri)!);
      this.delete();
      this.uri = to.uri;
    }
  }
  class Directory extends Entry {
    get exists() { return [...mockFiles.keys()].some(k => k.startsWith(`${this.uri}/`)); }
    create() {}
    delete() { [...mockFiles.keys()].filter(k => k.startsWith(`${this.uri}/`)).forEach(k => mockFiles.delete(k)); }
  }
  return { File, Directory, Paths: { document: { uri: 'doc' }, cache: { uri: 'cache' } } };
});
jest.mock('../../utils/imageProcessing', () => ({
  processKycImage: jest.fn(async () => {
    mockFiles.set('cache/ImageManipulator/small.webp', 'SMALL');
    return { base64: 'SMALL', contentType: 'image/webp', uri: 'cache/ImageManipulator/small.webp' };
  }),
}));
jest.mock('../api/compliance', () => ({ complianceApi: { uploadDocument: jest.fn(), getProfile: jest.fn() } }));

const stillIn = () => {};
const upload = complianceApi.uploadDocument as jest.Mock;
const profile = (...documents: object[]) =>
  (complianceApi.getProfile as jest.Mock).mockResolvedValue({ profile: {}, documents });
const doc = (status: string, submitted_at: string, code = 'passport') =>
  ({ status, submitted_at, document_type_code: code, rejection_reason: status === 'rejected' ? 'Blurred' : null });

beforeEach(() => { jest.clearAllMocks(); mockFiles.clear(); profile(); });

test.each([
  ['p1234567a', 'P1234567A'],
  [' P 1234567 A ', 'P1234567A'],
  ['AB12', null], ['ABCDEFGH', null], ['P1234-567', null], ['1234567890123', null],
])('the number %s reads as %s', (typed, expected) => {
  expect(passportNumber(typed)).toBe(expected);
});

test('uploads the compressed photo as a passport and leaves no temporary copy', async () => {
  upload.mockResolvedValue({});
  await uploadPassport('cache/ImagePicker/p.jpg', 'P1234567A');
  expect(upload).toHaveBeenCalledWith({
    document_type_code: 'passport', document_number: 'P1234567A',
    file_base64: 'SMALL', content_type: 'image/webp',
  });
  expect(mockFiles.size).toBe(0);
});

test('the newest passport on file is the one that counts', async () => {
  profile(doc('approved', '2026-01-01'), doc('rejected', '2026-02-01'), doc('approved', '2026-03-01', 'emirates_id'));
  expect(await passportOnFile()).toEqual({ status: 'rejected', reason: 'Blurred' });
});

test('a superseded passport, or a server that names no types, is nothing on file', async () => {
  profile(doc('superseded', '2026-01-01'), { status: 'approved', submitted_at: '2026-02-01' });
  expect(await passportOnFile()).toBeNull();
});

test('a kept copy holds no number outside the secure store, and uploads later', async () => {
  const copy = await keepPassport('pending-1', 'cache/ImagePicker/p.jpg', 'P1234567A');
  expect(JSON.stringify(copy)).not.toContain('P1234567A');
  expect(SecureStore.setItemAsync).toHaveBeenCalledWith('passport_no_pending-1', 'P1234567A', expect.anything());
  expect([...mockFiles.keys()]).toEqual([copy.uri]);

  (SecureStore.getItemAsync as jest.Mock).mockResolvedValueOnce('P1234567A');
  upload.mockResolvedValue({});
  expect(await uploadKeptPassport('pending-1', copy, stillIn)).toBe(true);
  expect(upload.mock.calls[0][0]).toMatchObject({ document_number: 'P1234567A', file_base64: 'SMALL' });
});

test('a copy that is gone is reported, not uploaded', async () => {
  (SecureStore.getItemAsync as jest.Mock).mockResolvedValueOnce('P1234567A');
  expect(await uploadKeptPassport('pending-1', { uri: 'doc/passports/x', contentType: 'image/webp' }, stillIn)).toBe(false);
  expect(upload).not.toHaveBeenCalled();
});

test('clearing removes kept copies, numbers and the picker caches', async () => {
  await keepPassport('pending-1', 'cache/ImagePicker/p.jpg', 'P1234567A');
  mockFiles.set('cache/ImagePicker/abandoned.jpg', 'X');
  await deleteAllPassportCopies(['pending-1']);
  expect(mockFiles.size).toBe(0);
  expect(SecureStore.deleteItemAsync).toHaveBeenCalledWith('passport_no_pending-1');
});

test('a scan leaves the scanner\'s folder, and clearing removes it', async () => {
  mockFiles.set('doc/DOCUMENT_SCAN_0.jpg', 'X');
  const kept = keepScan('doc/DOCUMENT_SCAN_0.jpg');
  expect([...mockFiles.keys()]).toEqual([kept]);
  expect(kept).toMatch(/^cache\/DocumentScans\//);
  await deleteAllPassportCopies([]);
  expect(mockFiles.size).toBe(0);
  expect(keepScan('elsewhere.jpg')).toBe('elsewhere.jpg');
});

test('a queued photo does not replace a passport already on file', async () => {
  profile(doc('approved', '2026-01-01'));
  expect(await uploadKeptPassport('pending-1', { uri: 'doc/passports/x', contentType: 'image/webp' }, stillIn)).toBe(true);
  expect(upload).not.toHaveBeenCalled();
});

test('a queued photo is sent when the one on file was rejected', async () => {
  profile(doc('rejected', '2026-01-01'));
  const copy = await keepPassport('pending-1', 'cache/ImagePicker/p.jpg', 'P1234567A');
  (SecureStore.getItemAsync as jest.Mock).mockResolvedValueOnce('P1234567A');
  upload.mockResolvedValue({});
  expect(await uploadKeptPassport('pending-1', copy, stillIn)).toBe(true);
  expect(upload).toHaveBeenCalledTimes(1);
});

test('when the server cannot say what is on file, nothing is sent and the copy stays', async () => {
  (complianceApi.getProfile as jest.Mock).mockRejectedValue(new Error('Network Error'));
  const copy = await keepPassport('pending-1', 'cache/ImagePicker/p.jpg', 'P1234567A');
  await expect(uploadKeptPassport('pending-1', copy, stillIn)).rejects.toThrow('Network Error');
  expect([...mockFiles.keys()]).toEqual([copy.uri]);
});

test('after a sign-out the photo is not sent', async () => {
  const copy = await keepPassport('pending-1', 'cache/ImagePicker/p.jpg', 'P1234567A');
  (SecureStore.getItemAsync as jest.Mock).mockResolvedValueOnce('P1234567A');
  const signedOut = () => { throw new Error('Signed out during sync'); };
  await expect(uploadKeptPassport('pending-1', copy, signedOut)).rejects.toThrow('Signed out');
  expect(upload).not.toHaveBeenCalled();
});
