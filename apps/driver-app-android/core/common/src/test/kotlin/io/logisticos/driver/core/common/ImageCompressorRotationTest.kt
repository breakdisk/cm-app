package io.logisticos.driver.core.common

import android.media.ExifInterface
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Test

/** A portrait shot from the camera app must not land on its side. */
class ImageCompressorRotationTest {
    @Test
    fun `the orientation tag turns into a rotation`() {
        assertEquals(0, ImageCompressor.rotationFor(ExifInterface.ORIENTATION_NORMAL))
        assertEquals(90, ImageCompressor.rotationFor(ExifInterface.ORIENTATION_ROTATE_90))
        assertEquals(180, ImageCompressor.rotationFor(ExifInterface.ORIENTATION_ROTATE_180))
        assertEquals(270, ImageCompressor.rotationFor(ExifInterface.ORIENTATION_ROTATE_270))
    }

    @Test
    fun `no tag means no rotation, so compressing twice is safe`() {
        assertEquals(0, ImageCompressor.rotationFor(ExifInterface.ORIENTATION_UNDEFINED))
    }
}
