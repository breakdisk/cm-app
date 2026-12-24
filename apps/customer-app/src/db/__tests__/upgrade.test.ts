/** A store made by an older app version gains the new columns, once. */
const mockColumns: string[] = [];
const mockExec = jest.fn(async (sql: string) => {
  if (sql.startsWith('ALTER TABLE')) {
    const column = sql.split('ADD COLUMN ')[1].split(' ')[0];
    if (mockColumns.includes(column)) throw new Error(`duplicate column name: ${column}`);
    mockColumns.push(column);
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

test('adds each column once, however many callers open the store together', async () => {
  const { getDatabase, initializeDatabase } = require('../sqlite');
  await Promise.all([initializeDatabase(), getDatabase(), getDatabase()]);
  expect(altered()).toBe(2);
});

test('leaves a store that already has them alone', async () => {
  mockColumns.push('requestJson', 'passportJson');
  await require('../sqlite').initializeDatabase();
  expect(altered()).toBe(0);
});
