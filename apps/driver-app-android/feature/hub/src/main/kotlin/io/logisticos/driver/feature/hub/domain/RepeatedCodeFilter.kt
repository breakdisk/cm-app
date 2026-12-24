package io.logisticos.driver.feature.hub.domain

/**
 * The camera reports a label on every frame while it is in view. This lets it
 * through once, and again only after it has been out of view for [goneAfterMillis].
 */
class RepeatedCodeFilter(private val goneAfterMillis: Long = 1_500) {
    private var last: String? = null
    private var lastSeenMillis = 0L

    fun isNew(code: String, nowMillis: Long): Boolean {
        val isNew = code != last || nowMillis - lastSeenMillis > goneAfterMillis
        last = code
        lastSeenMillis = nowMillis
        return isNew
    }
}
