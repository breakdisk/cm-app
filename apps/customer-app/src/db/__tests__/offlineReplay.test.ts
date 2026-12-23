/**
 * A booking made offline is replayed as it was made. Rows from older app
 * versions hold only a summary and are never sent.
 */
import { savePendingShipment, syncShipments, getShipmentsToRebook } from '../sync';
import { createShipment, listShipments } from '../../services/api/shipments';

jest.mock('../../services/api/shipments', () => ({
  createShipment: jest.fn(),
  listShipments: jest.fn(async () => ({ shipments: [], total: 0 })),
  parseAddress: jest.fn((flat: string) => ({ line1: flat, country_code: 'PH' })),
}));
jest.mock('../../services/passport', () => ({}));
jest.mock('../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => 'jwt'),
  getStoredCustomerId: jest.fn(async () => 'c1'),
}));

/** Just enough of the shipments table for the statements sync runs. */
let mockRows: any[] = [];
jest.mock('../sqlite', () => ({
  getDatabase: async () => ({
    getAllAsync: async (sql: string, [customerId]: any[]) =>
      mockRows.filter(r => r.customerId === customerId && r.isPending === 1
        && (!sql.includes('requestJson IS NULL') || r.requestJson == null)).map(r => ({ ...r })),
    runAsync: async (sql: string, args: any[]) => {
      const insert = sql.match(/INSERT INTO shipments\s*\(([^)]+)\)/);
      if (insert) {
        const row: any = { isPending: 1 };
        insert[1].split(',').forEach((col, i) => { if (i < args.length) row[col.trim()] = args[i]; });
        mockRows.push(row);
      } else if (/UPDATE (OR REPLACE )?shipments/.test(sql)) {
        const [syncedAt, awb, id] = args;
        Object.assign(mockRows.find(r => r.id === id), { isPending: 0, syncedAt, awb });
      }
    },
  }),
}));

const REQUEST = {
  customer_name: 'Ben Receiver', customer_phone: '+639171234567',
  origin: { line1: '12 Marina Walk', city: 'Dubai', province: 'Dubai', postal_code: '00000', country_code: 'AE' },
  destination: { line1: '45 Rizal Street', city: 'Cebu', province: 'Cebu', postal_code: '6000', country_code: 'PH' },
  service_type: 'balikbayan' as const,
  weight_grams: 45_000,
  pieces: [{ weight_grams: 20_000 }, { weight_grams: 25_000 }],
  declared_value_cents: 1_500_000,
  idempotency_key: 'bk_abc',
};
const SUMMARY = { origin: 'a', destination: 'b', recipientName: 'Ben', recipientPhone: '1', type: 'international' };

beforeEach(() => {
  jest.clearAllMocks();
  mockRows = [];
  jest.spyOn(console, 'log').mockImplementation(() => {});
  jest.spyOn(console, 'error').mockImplementation(() => {});
});

test('the stored request is replayed unchanged', async () => {
  await savePendingShipment('c1', SUMMARY, REQUEST);
  (createShipment as jest.Mock).mockResolvedValue({ awb: 'LS-1' });
  await syncShipments();
  expect((createShipment as jest.Mock).mock.calls).toEqual([[REQUEST]]);
  expect(mockRows[0]).toMatchObject({ isPending: 0, awb: 'LS-1' });
});

test('a replay whose answer was lost goes again with the same key', async () => {
  await savePendingShipment('c1', SUMMARY, REQUEST);
  (createShipment as jest.Mock)
    .mockRejectedValueOnce(new Error('Network Error'))
    .mockResolvedValue({ awb: 'LS-1' });
  await syncShipments();
  expect(mockRows[0].isPending).toBe(1);
  await syncShipments();
  await syncShipments();
  const keys = (createShipment as jest.Mock).mock.calls.map(c => c[0].idempotency_key);
  expect(keys).toEqual(['bk_abc', 'bk_abc']);
});

test('a row without a request is not sent, and is listed to book again', async () => {
  mockRows = [{ id: 'old', customerId: 'c1', isPending: 1, requestJson: null, ...SUMMARY }];
  await syncShipments();
  expect(createShipment).not.toHaveBeenCalled();
  expect(listShipments).toHaveBeenCalled();
  expect((await getShipmentsToRebook('c1')).map(r => r.id)).toEqual(['old']);
});
