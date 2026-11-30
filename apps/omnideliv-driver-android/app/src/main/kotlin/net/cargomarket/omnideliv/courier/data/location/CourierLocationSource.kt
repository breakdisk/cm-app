package net.cargomarket.omnideliv.courier.data.location

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import androidx.core.content.ContextCompat
import com.google.android.gms.location.LocationServices
import com.google.android.gms.location.Priority
import com.google.android.gms.tasks.CancellationTokenSource
import dagger.hilt.android.qualifiers.ApplicationContext
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.tasks.await
import kotlinx.coroutines.withTimeoutOrNull
import javax.inject.Inject
import javax.inject.Singleton

/** One-shot "where is the courier right now", as (lat, lng). */
interface CourierLocationSource {
    /**
     * A best-effort fix, or null. Never throws (other than cancellation) and
     * never takes longer than [FIX_TIMEOUT_MS] for the fresh fix plus the
     * same again for the last-known fallback.
     */
    suspend fun currentFix(): Pair<Double, Double>?

    companion object {
        const val FIX_TIMEOUT_MS = 5_000L
    }
}

/** [CourierLocationSource] over the fused provider the shift service already uses. */
@Singleton
class FusedCourierLocationSource @Inject constructor(
    @ApplicationContext private val context: Context,
) : CourierLocationSource {

    private val client by lazy { LocationServices.getFusedLocationProviderClient(context) }

    @SuppressLint("MissingPermission") // checked in hasPermission() before every call
    override suspend fun currentFix(): Pair<Double, Double>? {
        if (!hasPermission()) return null
        return try {
            val cts = CancellationTokenSource()
            val fresh = try {
                withTimeoutOrNull(CourierLocationSource.FIX_TIMEOUT_MS) {
                    client.getCurrentLocation(Priority.PRIORITY_HIGH_ACCURACY, cts.token).await()
                }
            } finally {
                cts.cancel()
            }
            // lastLocation is a cached read and returns near-instantly; the
            // timeout is only a guard against a wedged Play Services call.
            val loc = fresh ?: withTimeoutOrNull(CourierLocationSource.FIX_TIMEOUT_MS) {
                client.lastLocation.await()
            }
            loc?.let { it.latitude to it.longitude }
        } catch (e: CancellationException) {
            throw e
        } catch (e: SecurityException) {
            null
        } catch (e: Exception) {
            null
        }
    }

    private fun hasPermission() =
        ContextCompat.checkSelfPermission(context, Manifest.permission.ACCESS_FINE_LOCATION) ==
            PackageManager.PERMISSION_GRANTED
}
