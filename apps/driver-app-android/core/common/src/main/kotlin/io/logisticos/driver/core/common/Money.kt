package io.logisticos.driver.core.common

import java.util.Locale

/**
 * Integer cents in the currency they are owed in: pesos with their sign, any
 * other by its code. A null currency (the session does not say) shows the
 * figure alone rather than a guess.
 */
fun formatMoney(cents: Long, currency: String?, trimWhole: Boolean = false): String {
    val amount = if (trimWhole && cents % 100 == 0L) String.format(Locale.US, "%,d", cents / 100)
    else String.format(Locale.US, "%,d.%02d", cents / 100, Math.abs(cents % 100))
    return when {
        currency.isNullOrBlank() -> amount
        currency.equals("PHP", ignoreCase = true) -> "\u20b1$amount"
        else -> "${currency.uppercase(Locale.US)} $amount"
    }
}
