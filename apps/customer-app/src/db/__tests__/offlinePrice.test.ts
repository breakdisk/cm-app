/** A queued booking whose price went up waits for the customer. */
import {
  savePendingShipment, syncShipments, getShipmentsAwaitingPrice, confirmQueuedPrice, removeQueuedPrice,
} from '../sync';
import { createShipment } from '../../services/api/shipments';

jest.mock('../../services/api/shipments', () => ({
  createShipment: jest.fn(),
  listShipments: jest.fn(async () => ({ shipments: [], total: 0 })),
}));
jest.mock('../../services/passport', () => ({}));
jest.mock('../../services/api/auth', () => ({
  getStoredToken: jest.fn(async () => 'jwt'),
  getStoredCustomerId: jest.fn(async () => 'c1'),
}));

/** Just enough of the shipments table: `SET a = ?, b = 1 WHERE id = ?`. */
let mockRows: any[] = [];
jest.mock('../sqlite', () => ({
  getDatabase: async () => ({
    getAllAsync: async (sql: string, [customerId]: any[]) =>
      mockRows.filter(r => r.customerId === customerId && r.isPending === 1
        && (!sql.includes("status = 'price_changed'") || r.status === 'price_changed')).map(r => ({ ...r })),
    getFirstAsync: async (_sql: string, [id]: any[]) => mockRows.find(r => r.id === id) ?? null,
    runAsync: async (sql: string, args: any[]) => {
      const insert = sql.match(/INSERT INTO shipments\s*\(([^)]+)\)/);
      if (insert) {
        const row: any = { isPending: 1 };
        insert[1].split(',').forEach((col, i) => { if (i < args.length) row[col.trim()] = args[i]; });
        mockRows.push(row);
        return;
      }
      if (sql.startsWith('DELETE')) {
        if (sql.includes('price_changed')) mockRows = mockRows.filter(r => r.id !== args[0]);
        return;
      }
      const update = sql.match(/UPDATE (?:OR REPLACE )?shipments SET (.+) WHERE id = \?/);
      if (!update) return;
      const row = mockRows.find(r => r.id === args[args.length - 1]);
      let i = 0;
      for (const set of update[1].split(',')) {
        const [col, value] = set.split('=').map(s => s.trim());
        row[col] = value === '?' ? args[i++] : value.startsWith("'") ? value.slice(1, -1) : Number(value);
      }
    },
  }),
}));

const REQUEST: any = { service_type: 'standard', expected_fee_cents: 8_500, idempotency_key: 'bk_abc' };
const SUMMARY = { origin: 'a', destination: 'Cebu', recipientName: 'Ben', recipientPhone: '1', fee: 85 };
const REFUSAL = { status: 409, data: { error: { code: 'PRICE_CHANGED' }, price: { amount_cents: 9_500, currency: 'PHP' } } };
const create = createShipment as jest.Mock;

beforeEach(() => {
  jest.clearAllMocks();
  create.mockReset();
  mockRows = [];
  jest.spyOn(console, 'log').mockImplementation(() => {});
  jest.spyOn(console, 'error').mockImplementation(() => {});
});

async function refused() {
  await savePendingShipment('c1', SUMMARY, REQUEST);
  create.mockRejectedValueOnce(REFUSAL).mockResolvedValue({ awb: 'LS-1' });
  await syncShipments();
  return (await getShipmentsAwaitingPrice('c1'))[0];
}

test('it is kept with the new price and not sent again by itself', async () => {
  const row = await refused();
  expect(row).toMatchObject({ isPending: 1, status: 'price_changed', fee: 95, currency: 'PHP' });
  await syncShipments();
  expect(create).toHaveBeenCalledTimes(1);
});

test('confirmed, it goes with the new price as a new attempt', async () => {
  const row = await refused();
  await confirmQueuedPrice(row.id, 'c1');
  expect(create.mock.calls[1][0]).toMatchObject({ expected_fee_cents: 9_500 });
  expect(create.mock.calls[1][0].idempotency_key).not.toBe('bk_abc');
  expect(mockRows[0]).toMatchObject({ isPending: 0, awb: 'LS-1' });
});

test('declined, it is removed', async () => {
  const row = await refused();
  await removeQueuedPrice(row.id, 'c1');
  expect(mockRows).toEqual([]);
});

test('a row queued by the previous version carries the price it showed', async () => {
  const { expected_fee_cents: _none, ...old } = REQUEST;
  await savePendingShipment('c1', SUMMARY, old);
  create.mockResolvedValue({ awb: 'LS-1' });
  await syncShipments();
  expect(create.mock.calls[0][0]).toEqual({ ...old, expected_fee_cents: 8_500 });
});
