package io.logisticos.driver.core.designsystem

import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Long edge the preview is decoded to: enough for a full-width card, far below the 1280px file. */
private const val PREVIEW_EDGE_PX = 720

/**
 * The photo at [path], decoded off the main thread and downsampled.
 *
 * [version] must change on every capture: a retake writes the same file
 * name, so the path alone never changes and the old picture would stay.
 */
@Composable
fun rememberPhotoBitmap(path: String?, version: Int): ImageBitmap? {
    val bitmap by produceState<ImageBitmap?>(null, path, version) {
        value = path?.let { p ->
            withContext(Dispatchers.IO) {
                runCatching {
                    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                    BitmapFactory.decodeFile(p, bounds)
                    var sample = 1
                    while (maxOf(bounds.outWidth, bounds.outHeight) / (sample * 2) >= PREVIEW_EDGE_PX) sample *= 2
                    BitmapFactory.decodeFile(p, BitmapFactory.Options().apply { inSampleSize = sample })?.asImageBitmap()
                }.getOrNull()
            }
        }
    }
    return bitmap
}

/**
 * Fills a [MoveViewfinder] with the captured photo and a "tap to retake"
 * strip, so the driver sees what was actually shot before handing over
 * custody. Draws nothing until the photo is decoded.
 */
@Composable
fun BoxScope.MovePhotoFill(photo: ImageBitmap?, caption: String, contentDescription: String) {
    if (photo == null) return
    Image(
        bitmap = photo,
        contentDescription = contentDescription,
        contentScale = ContentScale.Crop,
        modifier = Modifier.matchParentSize(),
    )
    Box(
        Modifier
            .align(Alignment.BottomCenter)
            .fillMaxWidth()
            .background(Brush.verticalGradient(listOf(Color.Transparent, Color.Black.copy(alpha = 0.7f))))
            .padding(top = 28.dp, bottom = 14.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(caption, color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
    }
}
