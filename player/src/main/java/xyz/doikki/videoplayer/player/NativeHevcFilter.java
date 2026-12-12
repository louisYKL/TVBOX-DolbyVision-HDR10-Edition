package xyz.doikki.videoplayer.player;

import java.nio.ByteBuffer;

/** In-place compatible HEVC base filtering without a per-frame Java copy. */
public final class NativeHevcFilter {
    private NativeHevcFilter() {
    }

    /** Packed removed-unit count and output bytes, or -1 when the Java path is required. */
    public static long filter(ByteBuffer data) {
        if (data == null || !data.isDirect() || data.isReadOnly()
                || !NativeRangeBuffer.isAvailable()) return -1L;
        return nativeFilter(data, data.position(), data.remaining());
    }

    private static native long nativeFilter(ByteBuffer data, int offset, int length);
}
