package io.logisticos.driver.core.database

import androidx.room.migration.Migration
import androidx.sqlite.db.SupportSQLiteDatabase
import io.mockk.every
import io.mockk.mockk
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Test
import java.io.File

/** The migration must add exactly what the exported schema gained. */
class PickupMigrationTest {
    private fun columns(version: Int, table: String): Map<String, String> {
        val file = File("schemas/io.logisticos.driver.core.database.DriverDatabase/$version.json")
        val db = Json.parseToJsonElement(file.readText()).jsonObject.getValue("database").jsonObject
        val tasks = db.getValue("entities").jsonArray.map { it.jsonObject }
            .single { it.getValue("tableName").jsonPrimitive.content == table }
        return tasks.getValue("fields").jsonArray.map { it.jsonObject }.associate { f ->
            val notNull = if (f["notNull"]?.jsonPrimitive?.content == "true") " NOT NULL" else ""
            f.getValue("columnName").jsonPrimitive.content to
                f.getValue("affinity").jsonPrimitive.content + notNull
        }
    }

    private fun added(migration: Migration, table: String): Map<String, String> {
        val sql = mutableListOf<String>()
        val db = mockk<SupportSQLiteDatabase>()
        every { db.execSQL(capture(sql)) } returns Unit
        migration.migrate(db)

        return sql.associate {
            val (name, type) = Regex("ALTER TABLE $table ADD COLUMN (\\w+) (.+?)( DEFAULT \\S+)?")
                .matchEntire(it)!!.destructured
            name to type
        }
    }

    @Test
    fun `9 to 10 adds the new task columns`() {
        assertEquals(columns(10, "tasks") - columns(9, "tasks").keys, added(MIGRATION_9_10, "tasks"))
    }

    @Test
    fun `10 to 11 adds the confirmed cash to pod`() {
        val gained = columns(11, "pod") - columns(10, "pod").keys
        assertEquals(mapOf("cod_collected_cents" to "INTEGER"), gained)
        assertEquals(gained, added(MIGRATION_10_11, "pod"))
    }
}
