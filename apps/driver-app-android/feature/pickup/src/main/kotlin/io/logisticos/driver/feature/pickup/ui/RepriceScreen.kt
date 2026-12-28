package io.logisticos.driver.feature.pickup.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.logisticos.driver.core.common.formatMoney
import io.logisticos.driver.core.designsystem.Condensed
import io.logisticos.driver.core.designsystem.LocalMoveColors
import io.logisticos.driver.core.designsystem.MoveBigButton
import io.logisticos.driver.core.designsystem.MoveDivider
import io.logisticos.driver.core.designsystem.MovePanel
import io.logisticos.driver.core.designsystem.MoveScreenHeader
import io.logisticos.driver.core.designsystem.MoveTone
import io.logisticos.driver.core.network.service.BoxPriceData
import io.logisticos.driver.core.network.service.BoxSize
import io.logisticos.driver.feature.pickup.presentation.RepriceState
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive

/**
 * Another box size at the door: the driver picks the real size of each box, then
 * the customer is shown the old and new price and says yes or no.
 */
@Composable
internal fun RepriceScreen(
    state: RepriceState,
    busy: Boolean,
    onSelect: (box: Int, sizeId: String) -> Unit,
    onShowPrice: () -> Unit,
    onAgree: () -> Unit,
    onDecline: () -> Unit,
    onBack: () -> Unit,
) {
    val c = LocalMoveColors.current
    val quote = state.quote
    Column(Modifier.fillMaxSize().background(c.ground)) {
        MoveScreenHeader(
            label = if (quote == null) "Box is a different size" else "For the customer",
            title = if (quote == null) "Pick the real size" else "New price",
            onBack = onBack,
        )
        Column(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            if (quote == null) {
                state.selected.forEachIndexed { box, chosen ->
                    MovePanel(padding = 12.dp) {
                        Text("BOX ${box + 1} OF ${state.selected.size}", color = c.muted, fontSize = 12.sp, letterSpacing = 2.sp)
                        Column(Modifier.selectableGroup()) {
                            state.choices.sizes.forEach { size ->
                                SizeRow(size, chosen == size.id) { onSelect(box, size.id) }
                            }
                        }
                    }
                }
            } else {
                MovePanel(padding = 16.dp) {
                    PriceRow("Booked price", formatMoney(state.choices.totalCents, state.choices.currency), muted = true)
                    MoveDivider(Modifier.padding(vertical = 8.dp))
                    quote.rows.forEach { row ->
                        PriceRow(row.label, formatMoney(row.amountCents, quote.currency).signed(row.amountCents), note = row.note)
                    }
                    MoveDivider(Modifier.padding(vertical = 8.dp))
                    Text("NEW PRICE", color = c.amber, fontSize = 12.sp, letterSpacing = 2.4.sp)
                    Text(
                        formatMoney(quote.totalCents, quote.currency),
                        color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 40.sp, lineHeight = 44.sp,
                    )
                    priceLine(quote)?.let {
                        Text(it, color = c.ink, fontSize = 16.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(top = 8.dp))
                    }
                }
            }
        }
        Column(
            modifier = Modifier.padding(16.dp).navigationBarsPadding(),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            state.error?.let {
                Text(
                    it, color = c.penalty, fontSize = 15.sp,
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                )
            }
            if (quote == null) {
                MoveBigButton(
                    label = if (busy) "CHECKING…" else "SHOW NEW PRICE",
                    onClick = onShowPrice,
                    enabled = !busy && state.sizeIds != null,
                )
            } else {
                MoveBigButton(label = if (busy) "SAVING…" else "CUSTOMER AGREES", onClick = onAgree, enabled = !busy)
                MoveBigButton(
                    label = "CUSTOMER DOES NOT AGREE",
                    onClick = onDecline,
                    enabled = !busy,
                    filled = false,
                    tone = MoveTone.Penalty,
                    height = 56.dp,
                )
            }
        }
    }
}

@Composable
private fun SizeRow(size: BoxSize, selected: Boolean, onSelect: () -> Unit) {
    val c = LocalMoveColors.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 56.dp)
            .selectable(selected = selected, role = Role.RadioButton, onClick = onSelect),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        RadioButton(selected, onClick = null, colors = RadioButtonDefaults.colors(selectedColor = c.accent, unselectedColor = c.muted))
        Column(Modifier.weight(1f)) {
            Text(size.name, color = c.ink, fontSize = 17.sp, fontWeight = FontWeight.SemiBold)
            sizeText(size)?.let { Text(it, color = c.muted, fontSize = 14.sp) }
        }
    }
}

@Composable
private fun PriceRow(label: String, amount: String, note: String? = null, muted: Boolean = false) {
    val c = LocalMoveColors.current
    Row(
        Modifier.fillMaxWidth().padding(vertical = 4.dp).semantics(mergeDescendants = true) {},
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text(label, color = if (muted) c.muted else c.ink, fontSize = 16.sp)
            note?.takeIf { it.isNotBlank() }?.let { Text(it, color = c.muted, fontSize = 13.sp) }
        }
        Text(amount, color = if (muted) c.muted else c.ink, fontSize = 16.sp, textAlign = TextAlign.End)
    }
}

/** What the new price means for the money. Null when the server does not say. */
internal fun priceLine(quote: BoxPriceData): String? {
    val due = quote.dueCents ?: return null
    val paid = quote.paidCents ?: 0
    fun money(cents: Long) = formatMoney(cents, quote.currency)
    if (paid > quote.totalCents) return "${money(paid - quote.totalCents)} goes back to the customer's card"
    val collect = if (due > 0) "collect ${money(due)}" else if (paid > 0) "collect nothing" else "nothing to collect"
    val card = if (paid > 0) "paid by card ${money(paid)} · " else ""
    return "New price ${money(quote.totalCents)} · $card$collect"
}

/** A discount reads "-AED 5.00", not a sign lost inside the figure. */
private fun String.signed(cents: Long): String =
    if (cents < 0) "-" + replace("-", "") else this

/** "61×46×46 cm", with the weight limit where the card names one. */
internal fun sizeText(size: BoxSize): String? {
    val dimensions = (size.dimensions as? JsonPrimitive)?.takeIf { it !is JsonNull }?.content
    val weight = size.maxWeightKg?.takeIf { it > 0 }?.let { "up to ${it.toBigDecimal().stripTrailingZeros().toPlainString()} kg" }
    return listOfNotNull(dimensions, weight).joinToString(" · ").ifBlank { null }
}
