package io.logisticos.driver.core.designsystem

import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp

/**
 * The next size to try when a single line overflows, or null when the current
 * size is final: the line fits, or it is already at the floor (where it
 * ellipsizes rather than shrink past legibility). Sizes are in sp.
 */
internal fun nextFitSize(currentSp: Float, minSp: Float, overflowed: Boolean): Float? =
    if (!overflowed || currentSp <= minSp) null
    else (currentSp - 1f).coerceAtLeast(minSp)

/**
 * One line of text that steps its size down from [maxSp] towards [minSp] until
 * it fits its width, then ellipsizes only if even [minSp] overflows. Nothing is
 * drawn until a size is settled, so the first frame never flashes an ellipsis.
 *
 * For driver labels that must stay whole on a 360 dp phone or at a raised
 * system font scale ("SWIPE TO THE NEXT STOP", "COMPLIANCE", screen titles).
 * Letter spacing is in em so it shrinks with the glyphs.
 */
@Composable
fun MoveFitText(
    text: String,
    maxSp: Float,
    minSp: Float,
    modifier: Modifier = Modifier,
    color: Color = LocalMoveColors.current.ink,
    fontWeight: FontWeight? = null,
    fontFamily: FontFamily? = null,
    letterSpacingEm: Float = 0f,
    textAlign: TextAlign? = null,
) {
    var sizeSp by remember(text, maxSp) { mutableFloatStateOf(maxSp) }
    var settled by remember(text, maxSp) { mutableStateOf(false) }
    Text(
        text,
        color = color,
        fontSize = sizeSp.sp,
        fontWeight = fontWeight,
        fontFamily = fontFamily,
        letterSpacing = letterSpacingEm.em,
        textAlign = textAlign,
        maxLines = 1,
        softWrap = false,
        overflow = if (sizeSp <= minSp) TextOverflow.Ellipsis else TextOverflow.Clip,
        onTextLayout = { result ->
            val next = nextFitSize(sizeSp, minSp, result.hasVisualOverflow)
            if (next == null) settled = true else sizeSp = next
        },
        modifier = modifier.drawWithContent { if (settled) drawContent() },
    )
}
