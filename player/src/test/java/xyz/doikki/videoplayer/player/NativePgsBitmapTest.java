package xyz.doikki.videoplayer.player;

import org.junit.Test;
import static org.junit.Assert.*;
import static org.junit.Assume.assumeTrue;

public class NativePgsBitmapTest {
    @Test public void fragmentedObjectsAndSmallerReplacementReusePayloadWithoutStaleBytes() {
        try (NativePgsBitmap bitmap = new NativePgsBitmap()) {
            assumeTrue(bitmap.reset(7));
            bitmap.append(new byte[]{99, 1, 2, 3, 99}, 1, 3);
            bitmap.append(new byte[]{4, 5, 6, 7}, 0, 4);
            byte[] payload = new byte[7];
            bitmap.copyTo(payload, payload.length);
            assertArrayEquals(new byte[]{1, 2, 3, 4, 5, 6, 7}, payload);

            assertTrue(bitmap.reset(2));
            bitmap.append(new byte[]{8, 9}, 0, 2);
            byte[] replacement = new byte[2];
            bitmap.copyTo(replacement, replacement.length);
            assertArrayEquals(new byte[]{8, 9}, replacement);
        }
    }

    @Test public void payloadLimitAndReleasePermitDecoderReuse() {
        NativePgsBitmap bitmap = new NativePgsBitmap();
        try {
            assertFalse(bitmap.reset(0));
            assertFalse(bitmap.reset(8 * 1024 * 1024 + 1));
            assumeTrue(bitmap.reset(8 * 1024 * 1024));
            bitmap.close();
            bitmap.close();
            assertTrue(bitmap.reset(1));
            bitmap.append(new byte[]{42}, 0, 1);
            byte[] payload = new byte[1];
            bitmap.copyTo(payload, 1);
            assertEquals(42, payload[0]);
        } finally {
            bitmap.close();
        }
    }
}
