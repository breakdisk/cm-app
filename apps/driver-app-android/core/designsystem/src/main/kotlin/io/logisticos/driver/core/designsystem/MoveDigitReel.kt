package io.logisticos.driver.core.designsystem

import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.LineHeightStyle
import androidx.compose.ui.unit.TextUnit

private val ReelEasing = CubicBezierEasing(0.22f, 1f, 0.36f, 1f)
private const val LINE_HEIGHT_FACTOR = 1.15f

/**
 * Money/count text whose digits roll to their new value. Non-digits render flat.
 * Columns are keyed from the right so units stay put when the length changes.
 */
@Composable
fun MoveDigitReel(
    text: String,
    fontSize: TextUnit,
    modifier: Modifier = Modifier,
    color: Color = LocalMoveColors.current.ink,
    fontWeight: FontWeight = FontWeight.Bold,
) {
    val lineHeight = fontSize * LINE_HEIGHT_FACTOR
    val style = TextStyle(
        fontFamily = Condensed,
        fontWeight = fontWeight,
        fontSize = fontSize,
        color = color,
        lineHeight = lineHeight,
        lineHeightStyle = LineHeightStyle(LineHeightStyle.Alignment.Center, LineHeightStyle.Trim.None),
        fontFeatureSettings = "tnum",
    )
    val density = LocalDensity.current
    val lineDp = with(density) { lineHeight.toDp() }
    val linePx = with(density) { lineHeight.toPx() }
    val chars = text.toList()

    Row(
        modifier.clearAndSetSemantics { contentDescription = text },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        chars.forEachIndexed { index, ch ->
            key(chars.size - 1 - index) {
                if (ch in '0'..'9') {
                    val shift by animateFloatAsState(
                        targetValue = (ch - '0').toFloat(),
                        animationSpec = tween(900, easing = ReelEasing),
                        label = "reel",
                    )
                    Box(Modifier.height(lineDp).clipToBounds()) {
                        Column(
                            Modifier
                                .wrapContentHeight(align = Alignment.Top, unbounded = true)
                                .graphicsLayer { translationY = -shift * linePx },
                        ) {
                            for (d in 0..9) Text(d.toString(), style = style)
                        }
                    }
                } else {
                    Text(ch.toString(), style = style)
                }
            }
        }
    }
}
