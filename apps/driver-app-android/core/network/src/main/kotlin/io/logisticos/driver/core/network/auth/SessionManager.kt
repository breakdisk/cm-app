package io.logisticos.driver.core.network.auth

import java.util.Base64
import javax.inject.Inject
import javax.inject.Singleton
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject

@Singleton
class SessionManager @Inject constructor(
    private val tokenStorage: TokenStorage
) {
    // In-memory cache to avoid repeated EncryptedSharedPreferences decryption on
    // hot paths. Read once here, then kept write-through by saveTokens/clearSession.
    // Note this means storage is never re-read for the lifetime of the singleton.
    @Volatile private var cachedJwt: String? = tokenStorage.getJwt()?.takeIf { it.isNotBlank() }

    /**
     * A blank token is treated as no session, not as a credential.
     *
     * A `!= null` check would report a live session for an empty string, which a
     * corrupted preference write can produce. That would let OutboundSyncWorker
     * fire unauthenticated requests past its logged-in guard and would suppress
     * offline-mode detection, since [isOfflineModeActive] keys off the same value.
     */
    fun isLoggedIn(): Boolean = !cachedJwt.isNullOrBlank()

    fun isOfflineModeActive(): Boolean =
        cachedJwt.isNullOrBlank() && tokenStorage.getRefreshToken() != null

    // Synchronized with the two compare-and-write functions below, so a sign-in
    // cannot land between their comparison and their write.
    @Synchronized
    fun saveTokens(jwt: String, refreshToken: String) {
        tokenStorage.saveJwt(jwt)
        tokenStorage.saveRefreshToken(refreshToken)
        cachedJwt = jwt.takeIf { it.isNotBlank() }
    }

    /**
     * Stores the outcome of a refresh, but only if the session still holds the
     * token that was spent. A sign-out while the refresh was in flight must not
     * be undone by its answer.
     */
    @Synchronized
    fun saveRefreshedTokens(spent: String, jwt: String, refreshToken: String): Boolean {
        if (tokenStorage.getRefreshToken() != spent) return false
        saveTokens(jwt, refreshToken)
        return true
    }

    fun getJwt(): String? = cachedJwt

    /** The company's billing currency, from the token; null when it names none. */
    fun getCurrency(): String? = currencyOf(cachedJwt)
    fun getRefreshToken(): String? = tokenStorage.getRefreshToken()
    fun getTenantId(): String? = tokenStorage.getTenantId()
    fun saveTenantId(tenantId: String) = tokenStorage.saveTenantId(tenantId)
    fun getDriverId(): String? = tokenStorage.getDriverId()
    fun saveDriverId(driverId: String) = tokenStorage.saveDriverId(driverId)

    /** Runtime tenant slug — resolved from invite link or company code, persisted after login. */
    fun getTenantSlug(): String? = tokenStorage.getTenantSlug()
    fun saveTenantSlug(slug: String) = tokenStorage.saveTenantSlug(slug)

    /**
     * Stores the invite payload after the driver taps the deep link.
     * MainActivity calls this; PhoneScreen reads it once and calls clearPendingInvite().
     */
    fun savePendingInvite(slug: String, phone: String, sig: String) =
        tokenStorage.savePendingInvite(slug, phone, sig)

    /** Returns Triple(slug, phone, sig) or null if no deep link was tapped. */
    fun getPendingInvite(): Triple<String, String, String>? = tokenStorage.getPendingInvite()

    fun clearPendingInvite() = tokenStorage.clearPendingInvite()

    // Hub scanner profile — populated after OTP login and refreshed on foreground.
    fun getHubId(): String? = tokenStorage.getHubId()
    fun saveHubId(hubId: String?) = tokenStorage.saveHubId(hubId)
    fun isHubScanner(): Boolean = tokenStorage.isHubScanner()
    fun saveIsHubScanner(isHub: Boolean) = tokenStorage.saveIsHubScanner(isHub)

    @Synchronized
    fun clearSession() {
        tokenStorage.clearAll()
        cachedJwt = null
    }

    /**
     * Ends the session after a failed refresh, but only if it still holds the
     * token that was spent. A driver who signed out and in again meanwhile has a
     * new session, which that failure says nothing about.
     */
    @Synchronized
    fun clearSessionIfUnchanged(spent: String): Boolean {
        if (tokenStorage.getRefreshToken() != spent) return false
        clearSession()
        return true
    }
}

/** Reads the `currency` claim. Display only: the signature is the server's to check. */
internal fun currencyOf(jwt: String?): String? = runCatching {
    val payload = String(Base64.getUrlDecoder().decode(jwt!!.split('.')[1]), Charsets.UTF_8)
    (Json.parseToJsonElement(payload).jsonObject["currency"] as? JsonPrimitive)
        ?.takeIf { it.isString && it.content.isNotBlank() }?.content
}.getOrNull()
