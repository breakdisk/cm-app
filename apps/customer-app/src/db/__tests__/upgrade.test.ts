/** A store made by an older app version gains the request column, once. */
const mockColumns: string[] = [];
const mockExec = jest.fn(async (sql: string) => {
  if (sql.startsWith('ALTER TABLE')) {
    if (mockColumns.includes('requestJson')) throw new Error('duplicate column name: requestJson');
    mockColumns.push('requestJson');
  }
});
jest.mock('expo-sqlite', () => ({
  openDatabaseAsync: async () => ({
    execAsync: mockExec,
    getAllAsync: async () => mockColumns.map(name => ({ name })),
  }),
}));

const altered = () => mockExec.mock.calls.filter(c => c[0].startsWith('ALTER TABLE')).length;

beforeEach(() => {
  jest.resetModules();
  mockExec.mockClear();
  mockColumns.splice(0, mockColumns.length, 'id', 'awb', 'isPending');
});

test('adds the column once, however many callers open the store together', async () => {
  const { getDatabase, initializeDatabase } = require('../sqlite');
  await Promise.all([initializeDatabase(), getDatabase(), getDatabase()]);
  expect(altered()).toBe(1);
});

test('leaves a store that already has it alone', async () => {
  mockColumns.push('requestJson');
  await require('../sqlite').initializeDatabase();
  expect(altered()).toBe(0);
});
