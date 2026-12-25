package io.logisticos.driver.core.database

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
    private fun taskColumns(version: Int): Map<String, String> {
        val file = File("schemas/io.logisticos.driver.core.database.DriverDatabase/$version.json")
        val db = Json.parseToJsonElement(file.readText()).jsonObject.getValue("database").jsonObject
        val tasks = db.getValue("entities").jsonArray.map { it.jsonObject }
            .single { it.getValue("tableName").jsonPrimitive.content == "tasks" }
        return tasks.getValue("fields").jsonArray.map { it.jsonObject }.associate { f ->
            val notNull = if (f["notNull"]?.jsonPrimitive?.content == "true") " NOT NULL" else ""
            f.getValue("columnName").jsonPrimitive.content to
                f.getValue("affinity").jsonPrimitive.content + notNull
        }
    }

    @Test
    fun `9 to 10 adds the new task columns`() {
        val sql = mutableListOf<String>()
        val db = mockk<SupportSQLiteDatabase>()
        every { db.execSQL(capture(sql)) } returns Unit
        MIGRATION_9_10.migrate(db)

        val added = sql.associate {
            val (name, type) = Regex("ALTER TABLE tasks ADD COLUMN (\\w+) (.+?)( DEFAULT \\S+)?")
                .matchEntire(it)!!.destructured
            name to type
        }
        assertEquals(taskColumns(10) - taskColumns(9).keys, added)
    }

    @Test
    fun `10 to 11 adds the delivery category`() {
        val sql = mutableListOf<String>()
        val db = mockk<SupportSQLiteDatabase>()
        every { db.execSQL(capture(sql)) } returns Unit
        MIGRATION_10_11.migrate(db)

        assertEquals(
            listOf("ALTER TABLE tasks ADD COLUMN delivery_category TEXT NOT NULL DEFAULT 'parcel'"),
            sql,
        )
        assertEquals(mapOf("delivery_category" to "TEXT NOT NULL"), taskColumns(11) - taskColumns(10).keys)
    }
}
