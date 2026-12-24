package net.cargomarket.omnideliv.courier.data

import javax.inject.Inject
import javax.inject.Singleton

/**
 * Called-off jobs the courier has left.
 *
 * field-ops keeps the claim while goods were collected, so without this the
 * shift screen would send them straight back to the screen they just left. In
 * memory only: after a restart they are told once more, which is right.
 */
@Singleton
class DismissedJobs @Inject constructor() {
    private val ids = mutableSetOf<String>()

    fun add(assignmentId: String) {
        ids += assignmentId
    }

    operator fun contains(assignmentId: String): Boolean = assignmentId in ids
}
