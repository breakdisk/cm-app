package io.logisticos.driver.core.database.dao

import androidx.room.*
import io.logisticos.driver.core.database.entity.SyncAction
import io.logisticos.driver.core.database.entity.SyncQueueEntity
import kotlinx.coroutines.flow.Flow
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

@Dao
interface SyncQueueDao {
    @Insert
    suspend fun enqueue(item: SyncQueueEntity): Long

    @Query("SELECT * FROM sync_queue WHERE nextRetryAt <= :now ORDER BY createdAt ASC LIMIT 50")
    suspend fun getPendingItems(now: Long): List<SyncQueueEntity>

    @Query("SELECT payloadJson FROM sync_queue WHERE action = :action")
    suspend fun payloadsFor(action: SyncAction): List<String>

    @Query("SELECT * FROM sync_queue WHERE action = :action")
    suspend fun itemsFor(action: SyncAction): List<SyncQueueEntity>

    /** Queues a delivery in place of the one [driverId] confirmed before for the
     *  same task: the server keeps the first amount it gets. Another driver's
     *  entry stays; one from an older app version has no driver and no amount. */
    @Transaction
    suspend fun replaceDelivery(taskId: String, driverId: String, item: SyncQueueEntity): Long {
        itemsFor(SyncAction.POD_SUBMIT).forEach { old ->
            val payload = runCatching { Json.parseToJsonElement(old.payloadJson).jsonObject }.getOrNull()
            val owner = payload?.get("driverId")?.jsonPrimitive?.content.orEmpty()
            if (payload?.get("taskId")?.jsonPrimitive?.content == taskId && (owner.isBlank() || owner == driverId)) {
                remove(old.id)
            }
        }
        return enqueue(item)
    }

    /** Makes a row held back for an inline attempt due now. */
    @Query("UPDATE sync_queue SET nextRetryAt = 0 WHERE id = :id")
    suspend fun release(id: Long)

    /** Looks again later, without counting a failed attempt. */
    @Query("UPDATE sync_queue SET nextRetryAt = :until WHERE id = :id")
    suspend fun defer(id: Long, until: Long)

    @Query("DELETE FROM sync_queue WHERE id = :id")
    suspend fun remove(id: Long)

    @Query("UPDATE sync_queue SET retryCount = retryCount + 1, lastError = :error, nextRetryAt = :nextRetry WHERE id = :id")
    suspend fun markFailed(id: Long, error: String, nextRetry: Long)

    @Query("SELECT COUNT(*) FROM sync_queue")
    fun getPendingCount(): Flow<Int>

    @Query("SELECT * FROM sync_queue ORDER BY createdAt ASC")
    fun observeItems(): Flow<List<SyncQueueEntity>>

    /** Clear all application-level backoff so every queued item is eligible
     *  on the next worker run. Called before a user-initiated retry so that
     *  items at retryCount=8+ (5-min backoff) aren't silently skipped. */
    @Query("UPDATE sync_queue SET nextRetryAt = 0")
    suspend fun resetAllBackoff()
}

/** True while a queued proof holds cash the server has not had. */
suspend fun SyncQueueDao.hasUnsentCash(): Boolean =
    (payloadsFor(SyncAction.POP_SUBMIT) + payloadsFor(SyncAction.POD_SUBMIT)).any { payload ->
        runCatching { Json.parseToJsonElement(payload).jsonObject["cashCollectedCents"]?.jsonPrimitive?.content }
            .getOrNull().isNullOrBlank().not()
    }

