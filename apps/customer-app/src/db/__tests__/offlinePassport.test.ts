/** An offline box: the passport goes first, then the booking; sign-out drops both. */
import { savePendingShipment, syncShipments, discardQueuedPassports } from '../sync';
import { createShipment } from '../../services/api/shipments';
import { noteSignOut } from '../../services/api/client';
import * as passport from '../../services/passport';

const mockOrder: string[] = [];
jest.mock('../../services/api/shipments', () => ({
  createShipment: jest.fn(async () => { mockOrder.push('book'); return { awb: 'LS-1' }; }),
  listShipments: jest.fn(async () => ({ shipments: [], total: 0 })),
}));
jest.mock('../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => 'jwt'),
  getStoredCustomerId: jest.fn(async () => 'c1'),
}));
jest.mock('../../services/passport', () => ({
  keepPassport: jest.fn(async () => ({ uri: 'doc/passports/p', contentType: 'image/webp' })),
  uploadKeptPassport: jest.fn(),
  deletePassportCopy: jest.fn(async () => { mockOrder.push('delete'); }),
  deleteAllPassportCopies: jest.fn(async () => {}),
}));

let mockRows: any[] = [];
jest.mock('../sqlite', () => ({
  getDatabase: async () => ({
    getAllAsync: async (sql: string) =>
      mockRows.filter(r => (sql.includes('passportJson IS NOT NULL') ? r.passportJson : r.isPending === 1))
        .map(r => ({ ...r })),
    runAsync: async (sql: string, args: any[] = []) => {
      const insert = sql.match(/INSERT INTO shipments\s*\(([^)]+)\)/);
      if (insert) {
        const row: any = { isPending: 1 };
        insert[1].split(',').forEach((col, i) => { if (i < args.length) row[col.trim()] = args[i]; });
        mockRows.push(row);
        return;
      }
      if (!sql.includes('UPDATE')) return;
      const set = sql.slice(sql.indexOf(' SET '), sql.indexOf('WHERE'));
      const rows = mockRows.filter(r => (sql.includes('id = ?') ? r.id === args[args.length - 1] : r.passportJson));
      rows.forEach(r => {
        if (set.includes('requestJson = NULL')) r.requestJson = null;
        if (set.includes('passportJson = NULL')) r.passportJson = null;
        if (set.includes('isPending = 0')) r.isPending = 0;
      });
    },
  }),
}));

const upload = passport.uploadKeptPassport as jest.Mock;
const queue = () => savePendingShipment(
  'c1', { origin: 'a', destination: 'b' }, { idempotency_key: 'bk_abc' } as never,
  { uri: 'cache/p.jpg', number: 'P1234567A' },
);

beforeEach(() => {
  jest.clearAllMocks();
  mockRows = [];
  mockOrder.length = 0;
  upload.mockImplementation(async () => { mockOrder.push('upload'); return true; });
  jest.spyOn(console, 'log').mockImplementation(() => {});
  jest.spyOn(console, 'error').mockImplementation(() => {});
});

test('the number is not written to the local database', async () => {
  await queue();
  expect(JSON.stringify(mockRows)).not.toContain('P1234567A');
});

test('the passport is uploaded, its copy deleted, then the booking replayed', async () => {
  await queue();
  await syncShipments();
  expect(mockOrder).toEqual(['upload', 'delete', 'book']);
  expect(mockRows[0]).toMatchObject({ isPending: 0, passportJson: null });
});

test('a failed upload keeps the booking and the copy queued', async () => {
  await queue();
  upload.mockRejectedValueOnce(new Error('Network Error'));
  await syncShipments();
  expect(createShipment).not.toHaveBeenCalled();
  expect(passport.deletePassportCopy).not.toHaveBeenCalled();
  await syncShipments();
  expect(mockOrder).toEqual(['upload', 'delete', 'book']);
});

test('a booking that fails after the upload does not upload again', async () => {
  await queue();
  (createShipment as jest.Mock).mockRejectedValueOnce(new Error('500'));
  await syncShipments();
  await syncShipments();
  expect(upload).toHaveBeenCalledTimes(1);
  expect(mockRows[0].isPending).toBe(0);
});

test('two syncs at once upload and book once', async () => {
  await queue();
  await Promise.all([syncShipments(), syncShipments()]);
  expect(mockOrder).toEqual(['upload', 'delete', 'book']);
});

test('a lost copy is never booked without it: the sender is asked to book again', async () => {
  await queue();
  upload.mockResolvedValue(false);
  await syncShipments();
  expect(createShipment).not.toHaveBeenCalled();
  expect(mockRows[0]).toMatchObject({ requestJson: null, passportJson: null });
});

test('sign-out deletes the copies and leaves those bookings to be made again', async () => {
  await queue();
  const id = mockRows[0].id;
  await discardQueuedPassports();
  expect(passport.deleteAllPassportCopies).toHaveBeenCalledWith([id]);
  expect(mockRows[0]).toMatchObject({ requestJson: null, passportJson: null });
});

test('a sign-out during the upload stops the sync before the booking', async () => {
  await queue();
  await queue();
  upload.mockImplementation(async () => { noteSignOut(); return true; });
  await syncShipments().catch(() => {});
  expect(upload).toHaveBeenCalledTimes(1);
  expect(createShipment).not.toHaveBeenCalled();
});
