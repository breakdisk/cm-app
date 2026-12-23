import * as SQLite from 'expo-sqlite';
import { schema } from './schema';

type DatabaseType = Awaited<ReturnType<typeof SQLite.openDatabaseAsync>>;

let db: DatabaseType | null = null;
let opening: Promise<DatabaseType> | null = null;

/**
 * Initialize the SQLite database and create all required tables
 */
export async function initializeDatabase(): Promise<DatabaseType> {
  if (db) return db;

  // One open for all callers, and nobody gets the handle before the upgrade.
  opening ??= open().finally(() => {
    opening = null;
  });
  return opening;
}

async function open(): Promise<DatabaseType> {
  try {
    const handle = await SQLite.openDatabaseAsync('logisticos_offline.db');

    // Create tables from schema
    for (const tableSql of schema) {
      await handle.execAsync(tableSql);
    }
    await upgrade(handle);

    db = handle;
    return handle;
  } catch (error) {
    console.error('Failed to initialize database:', error);
    throw error;
  }
}

/** CREATE TABLE IF NOT EXISTS leaves an older install's table as it was. */
async function upgrade(handle: DatabaseType): Promise<void> {
  const columns = await handle.getAllAsync<{ name: string }>('PRAGMA table_info(shipments)');
  for (const column of ['requestJson', 'passportJson']) {
    if (!columns.some(c => c.name === column)) {
      await handle.execAsync(`ALTER TABLE shipments ADD COLUMN ${column} TEXT`);
    }
  }
}

/**
 * Get the database instance, initializing if necessary
 */
export async function getDatabase(): Promise<DatabaseType> {
  if (!db) {
    return initializeDatabase();
  }
  return db;
}

/**
 * Close the database connection
 */
export async function closeDatabase(): Promise<void> {
  if (db) {
    try {
      await db.closeAsync();
    } catch (error) {
      console.error('Error closing database:', error);
    } finally {
      db = null;
    }
  }
}
