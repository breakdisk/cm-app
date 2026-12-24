import { getDatabase } from './sqlite';
import * as shipmentsService from '../services/api/shipments';
import { changedPrice } from '../services/api/price';
import { makeIdempotencyKey } from '../utils/idempotency';
import {
  keepPassport, uploadKeptPassport, deletePassportCopy, deleteAllPassportCopies,
} from '../services/passport';
import { getStoredCustomerId, getStoredToken } from '../services/api/auth';
import { signOutsSoFar } from '../services/api/client';

/**
 * Sync pending shipments with the server
 * - Upload locally created shipments (isPending=1)
 * - Download latest shipments from API
 * - Update sync metadata
 */
export function syncShipments(): Promise<void> {
  // Reconnect and the background task can both ask: one run sends each booking.
  running ??= runSync().finally(() => { running = null; });
  return running;
}

let running: Promise<void> | null = null;

const listeners = new Set<() => void>();

/** Told when a queued booking starts waiting for the customer. */
export function onQueueChanged(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

async function runSync(): Promise<void> {
  // Everything below is one customer's. After a sign-out the stored token may
  // already be somebody else's.
  const signOuts = signOutsSoFar();
  const checkSession = () => {
    if (signOutsSoFar() !== signOuts) throw new Error('Signed out during sync');
  };

  const customerId = await getStoredCustomerId();
  const token = await getStoredToken();

  if (!customerId || !token) {
    return;
  }

  const db = await getDatabase();

  try {
    // 1. Upload pending shipments created offline
    const pending = await db.getAllAsync<any>(
      `SELECT * FROM shipments WHERE customerId = ? AND isPending = 1`,
      [customerId]
    );

    for (const shipment of pending) {
      // Saved by an older app version, which kept only a summary. A request
      // rebuilt from it would be a different shipment: see getShipmentsToRebook.
      if (!shipment.requestJson) continue;
      // Refused for its price: not sent again until the customer confirms.
      if (shipment.status === 'price_changed') continue;
      checkSession();
      try {
        // The passport goes first: a box is not booked without it.
        if (shipment.passportJson) {
          const kept = JSON.parse(shipment.passportJson);
          if (!(await uploadKeptPassport(shipment.id, kept, checkSession))) {
            await db.runAsync(
              `UPDATE shipments SET requestJson = NULL, passportJson = NULL WHERE id = ?`,
              [shipment.id]
            );
            continue;
          }
          // Forget the copy before deleting it, so a crash cannot strand the row.
          await db.runAsync(`UPDATE shipments SET passportJson = NULL WHERE id = ?`, [shipment.id]);
          await deletePassportCopy(shipment.id, kept);
        }

        checkSession();
        // Unchanged, idempotency key included, so a replay whose answer was
        // lost returns the first booking instead of making a second.
        const request = JSON.parse(shipment.requestJson);
        // Queued by the previous version: `fee` is what the customer was shown.
        if (request.expected_fee_cents === undefined && !request.quote_token && shipment.fee > 0) {
          request.expected_fee_cents = Math.round(shipment.fee * 100);
        }
        const result = await shipmentsService.createShipment(request);

        // Mark as synced with server-generated AWB. OR REPLACE: after a lost
        // answer the download below may already hold a row with this AWB.
        await db.runAsync(
          `UPDATE OR REPLACE shipments SET isPending = 0, syncedAt = ?, awb = ? WHERE id = ?`,
          [new Date().toISOString(), result.awb ?? result.tracking_number, shipment.id]
        );

        console.log(`Synced pending shipment: ${shipment.id}`);
      } catch (error) {
        const price = changedPrice(error);
        if (price) {
          await db.runAsync(
            `UPDATE shipments SET status = 'price_changed', fee = ?, currency = ? WHERE id = ?`,
            [price.amount_cents / 100, price.currency, shipment.id]
          );
          listeners.forEach(listener => listener());
          continue;
        }
        console.error(`Failed to sync pending shipment ${shipment.awb}:`, error);
      }
    }

    // 2. Download latest shipments from API
    checkSession();
    const response = await shipmentsService.listShipments({ limit: 100 });
    checkSession();

    // Clear synced shipments and re-populate (keep pending ones)
    await db.runAsync(
      `DELETE FROM shipments WHERE customerId = ? AND isPending = 0`,
      [customerId]
    );

    for (const shipment of response.shipments) {
      const awb = shipment.awb ?? shipment.tracking_number ?? '';
      const originStr = typeof shipment.origin === 'object'
        ? `${shipment.origin.line1}, ${shipment.origin.city}`
        : String(shipment.origin ?? '');
      const destStr = typeof shipment.destination === 'object'
        ? `${shipment.destination.line1}, ${shipment.destination.city}`
        : String(shipment.destination ?? '');
      const fee = shipment.cod_amount_cents != null ? shipment.cod_amount_cents / 100 : 0;

      await db.runAsync(
        `INSERT OR REPLACE INTO shipments
         (id, awb, customerId, origin, destination, status, fee, currency, type, recipientName, recipientPhone, createdAt, syncedAt, isPending)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0)`,
        [
          `${awb}-${Date.now()}`,
          awb,
          customerId,
          originStr,
          destStr,
          shipment.status ?? 'pending',
          fee,
          'PHP',
          'local',
          shipment.customer_name ?? '',
          shipment.customer_phone ?? '',
          shipment.created_at ?? new Date().toISOString(),
          new Date().toISOString(),
        ]
      );
    }

    // 3. Update sync metadata
    await db.runAsync(
      `INSERT OR REPLACE INTO synced_metadata (resource, lastSyncedAt, syncStatus)
       VALUES (?, ?, ?)`,
      ['shipments', new Date().toISOString(), 'success']
    );

    console.log('Shipments sync completed successfully');
  } catch (error: any) {
    const status = error?.status ?? error?.response?.status;
    if (status !== 401 && status !== 403) {
      console.error('Sync failed:', error);
    }

    await db.runAsync(
      `INSERT OR REPLACE INTO synced_metadata (resource, lastSyncedAt, syncStatus)
       VALUES (?, ?, ?)`,
      ['shipments', new Date().toISOString(), 'failed']
    );

    if (status !== 401 && status !== 403) {
      throw error;
    }
  }
}

/**
 * Save a shipment that was created while offline
 */
export async function savePendingShipment(
  customerId: string,
  shipmentData: any,
  request: shipmentsService.CreateShipmentRequest,
  passport?: { uri: string; number: string },
): Promise<string> {
  const db = await getDatabase();

  const shipmentId = `pending-${Date.now()}-${Math.random().toString(36).substring(2, 9)}`;
  const temporaryAwb = `PENDING-${Math.random().toString(36).substring(2, 8).toUpperCase()}`;

  const kept = passport && await keepPassport(shipmentId, passport.uri, passport.number);

  await db.runAsync(
    `INSERT INTO shipments
     (id, awb, customerId, origin, destination, status, fee, currency, type, recipientName, recipientPhone, createdAt, requestJson, passportJson, isPending)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1)`,
    [
      shipmentId,
      temporaryAwb,
      customerId,
      shipmentData.origin,
      shipmentData.destination,
      'pending',
      shipmentData.fee || 0,
      shipmentData.currency || 'PHP',
      shipmentData.type || 'local',
      shipmentData.recipientName,
      shipmentData.recipientPhone,
      new Date().toISOString(),
      JSON.stringify(request),
      kept ? JSON.stringify(kept) : null,
    ]
  ).catch(async (error) => {
    if (kept) await deletePassportCopy(shipmentId, kept);
    throw error;
  });

  return shipmentId;
}

/**
 * Sign-out: delete the passport copies on this phone. A booking still waiting
 * for one cannot be sent without it, so it is left to be booked again.
 */
export async function discardQueuedPassports(): Promise<void> {
  let ids: string[] = [];
  try {
    const db = await getDatabase();
    const rows = await db.getAllAsync<{ id: string }>(
      `SELECT id FROM shipments WHERE passportJson IS NOT NULL`
    );
    ids = rows.map(r => r.id);
    await db.runAsync(
      `UPDATE shipments SET requestJson = NULL, passportJson = NULL WHERE passportJson IS NOT NULL`
    );
  } finally {
    await deleteAllPassportCopies(ids);
  }
}

/** Offline bookings that can no longer be sent: the customer has to book again. */
export async function getShipmentsToRebook(customerId: string): Promise<any[]> {
  const db = await getDatabase();
  return db.getAllAsync(
    `SELECT * FROM shipments WHERE customerId = ? AND isPending = 1 AND requestJson IS NULL`,
    [customerId]
  );
}

export async function removeShipmentToRebook(id: string, customerId: string): Promise<void> {
  const db = await getDatabase();
  await db.runAsync(
    `DELETE FROM shipments WHERE id = ? AND customerId = ? AND requestJson IS NULL`,
    [id, customerId]
  );
}

/** Queued bookings the server refused because the price is now higher. */
export async function getShipmentsAwaitingPrice(customerId: string): Promise<any[]> {
  const db = await getDatabase();
  return db.getAllAsync(
    `SELECT * FROM shipments WHERE customerId = ? AND isPending = 1 AND status = 'price_changed'`,
    [customerId]
  );
}

/** The customer accepts the new price: send it, as a new attempt. */
export async function confirmQueuedPrice(id: string, customerId: string): Promise<void> {
  // A run already going has read the row as still refused.
  await running?.catch(() => {});
  const db = await getDatabase();
  const row = await db.getFirstAsync<any>(
    `SELECT * FROM shipments WHERE id = ? AND customerId = ?`, [id, customerId]
  );
  if (row?.status !== 'price_changed') return;
  const request = {
    ...JSON.parse(row.requestJson),
    expected_fee_cents: Math.round(row.fee * 100),
    idempotency_key: makeIdempotencyKey(),
  };
  await db.runAsync(
    `UPDATE shipments SET requestJson = ?, status = 'pending' WHERE id = ?`,
    [JSON.stringify(request), id]
  );
  await syncShipments();
}

export async function removeQueuedPrice(id: string, customerId: string): Promise<void> {
  const db = await getDatabase();
  await db.runAsync(
    `DELETE FROM shipments WHERE id = ? AND customerId = ? AND status = 'price_changed'`,
    [id, customerId]
  );
}

/**
 * Get all offline shipments (both pending and synced) for a customer
 */
export async function getOfflineShipments(customerId: string): Promise<any[]> {
  const db = await getDatabase();

  try {
    const shipments = await db.getAllAsync(
      `SELECT * FROM shipments WHERE customerId = ? ORDER BY createdAt DESC`,
      [customerId]
    );
    return shipments || [];
  } catch (error) {
    console.error('Failed to fetch offline shipments:', error);
    return [];
  }
}

/**
 * Get a specific shipment by AWB
 */
export async function getShipmentByAwb(awb: string, customerId: string): Promise<any | null> {
  const db = await getDatabase();

  try {
    const result = await db.getFirstAsync(
      `SELECT * FROM shipments WHERE awb = ? AND customerId = ?`,
      [awb, customerId]
    );
    return result || null;
  } catch (error) {
    console.error(`Failed to fetch shipment ${awb}:`, error);
    return null;
  }
}

/**
 * Get sync metadata for a resource
 */
export async function getSyncMetadata(resource: string): Promise<any | null> {
  const db = await getDatabase();

  try {
    const result = await db.getFirstAsync(
      `SELECT * FROM synced_metadata WHERE resource = ?`,
      [resource]
    );
    return result || null;
  } catch (error) {
    console.error(`Failed to fetch sync metadata for ${resource}:`, error);
    return null;
  }
}
