package xyz.doikki.videoplayer.player;

import java.nio.ByteBuffer;

/**
 * Bounded native storage for large verified Range windows. The Java segmented path remains
 * available for unit tests and devices where the optional library cannot be loaded.
 */
public final class NativeRangeBuffer implements AutoCloseable {
    private static final int MAX_ALLOCATION = 256 * 1024 * 1024;
    private static final boolean AVAILABLE;

    static {
        boolean available = false;
        try {
            System.loadLibrary("tvbox_range_cache");
            available = true;
        } catch (Throwable ignored) {
            // The Java cache is the compatibility path for unsupported ABIs/installations.
        }
        AVAILABLE = available;
    }

    private ByteBuffer buffer;
    private int mappedBytes;

    static boolean isAvailable() {
        return AVAILABLE;
    }

    public static NativeRangeBuffer allocate(int capacity) {
        if (!AVAILABLE || capacity <= 0 || capacity > MAX_ALLOCATION) {
            return null;
        }
        try {
            NativeRangeBuffer storage = new NativeRangeBuffer();
            storage.buffer = nativeAllocate(capacity);
            storage.mappedBytes = capacity;
            return storage.buffer == null ? null : storage;
        } catch (Throwable ignored) {
            return null;
        }
    }

    public ByteBuffer writableBuffer() {
        return buffer;
    }

    int seal(int length) {
        if (length < mappedBytes) {
            mappedBytes = nativeTrim(buffer, length);
        }
        return mappedBytes;
    }

    synchronized void copyTo(int sourceOffset, byte[] target, int targetOffset, int length) {
        ByteBuffer source = buffer;
        if (source == null || target == null) {
            throw new IllegalStateException("Native Range buffer is closed");
        }
        if (sourceOffset < 0 || length < 0 || sourceOffset > mappedBytes - length) {
            throw new IndexOutOfBoundsException("Invalid native Range read");
        }
        if (targetOffset < 0 || targetOffset > target.length - length) {
            throw new IndexOutOfBoundsException("Invalid native Range target");
        }
        // MediaDataSource.readAt exposes a byte[] at the Android boundary. Keep the native
        // cache itself DirectByteBuffer-backed and perform the unavoidable boundary copy in
        // Java. This avoids passing a byte[] through JNI and avoids SetByteArrayRegion from
        // the native cache implementation.
        source.limit(mappedBytes);
        source.position(sourceOffset);
        source.get(target, targetOffset, length);
    }

    @Override
    public synchronized void close() {
        ByteBuffer mapped = buffer;
        if (mapped != null) {
            buffer = null;
            nativeRelease(mapped, mappedBytes);
        }
    }

    private static native ByteBuffer nativeAllocate(int capacity);
    private static native int nativeTrim(ByteBuffer buffer, int length);
    private static native void nativeRelease(ByteBuffer buffer, int mappedBytes);
}
