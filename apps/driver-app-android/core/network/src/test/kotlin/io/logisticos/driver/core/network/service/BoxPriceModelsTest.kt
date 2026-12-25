package io.logisticos.driver.core.network.service

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonPrimitive
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Test

class BoxPriceModelsTest {
    // As NetworkModule builds it, for the parts that matter here.
    private val json = Json { ignoreUnknownKeys = true; isLenient = true; encodeDefaults = true }

    @Test
    fun `sizes and a price parse as pod answers them`() {
        val sizes = json.decodeFromString<BoxSizesResponse>(
            """{"data":{"sizes":[{"id":"xl","name":"XL","dimensions":"61×46×46 cm","max_weight_kg":25.0}],
               "boxes":2,"currency":"AED","total_cents":50000}}"""
        ).data
        assertEquals(2, sizes.boxes)
        assertEquals("61×46×46 cm", sizes.sizes.single().dimensions!!.jsonPrimitive.content)

        val price = json.decodeFromString<BoxPriceResponse>(
            """{"data":{"total_cents":70000,"currency":"AED","changed":true,
               "rows":[{"label":"XL box","note":null,"amount_cents":70000}]}}"""
        ).data
        assertEquals(70_000L, price.rows.single().amountCents)
    }

    @Test
    fun `asking for a price agrees to no total`() {
        assertEquals("""{"size_ids":["xl"],"agreed_total_cents":null}""", json.encodeToString(BoxPriceRequest.serializer(), BoxPriceRequest(listOf("xl"))))
        assertEquals(
            """{"size_ids":["xl"],"agreed_total_cents":7}""",
            json.encodeToString(BoxPriceRequest.serializer(), BoxPriceRequest(listOf("xl"), 7)),
        )
    }
}
