package io.logisticos.driver.core.database.dao

import androidx.room.*
import io.logisticos.driver.core.database.entity.SyncAction
import io.logisticos.driver.core.database.entity.SyncQueueEntity
import kotlinx.coroutines.flow.Flow

@Dao
interface SyncQueueDao {
    @Insert
    suspend fun enqueue(item: SyncQueueEntity): Long

    @Query("SELECT * FROM sync_queue WHERE nextRetryAt <= :now ORDER BY createdAt ASC LIMIT 50")
    suspend fun getPendingItems(now: Long): List<SyncQueueEntity>

    @Query("SELECT payloadJson FROM sync_queue WHERE action = :action")
    suspend fun payloadsFor(action: SyncAction): List<String>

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
