package xyz.doikki.videoplayer.player;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.CharBuffer;
import java.nio.charset.StandardCharsets;

/** Owns one bounded native ASS arena. Callers serialize read/close through this object. */
public final class NativeAssTrack implements AutoCloseable {
    private long handle;
    private final ByteBuffer output;
    private final int count;

    private NativeAssTrack(long handle, ByteBuffer output, int count) {
        this.handle = handle;
        this.output = output.order(ByteOrder.nativeOrder());
        this.count = count;
    }

    public static NativeAssTrack parse(String content) {
        return parseInternal(content, 0);
    }

    public static NativeAssTrack parseSrt(String content) {
        return parseInternal(content, 1);
    }

    public static NativeAssTrack parseVtt(String content) {
        return parseInternal(content, 2);
    }

    private static NativeAssTrack parseInternal(String content, int format) {
        if (!NativeRangeBuffer.isAvailable() || content == null || content.length() > 8 * 1024 * 1024) return null;
        long handle = 0;
        // A temporary mmap is released immediately after the arena has copied the UTF-8 input.
        try (NativeRangeBuffer input = NativeRangeBuffer.allocate(
                Math.max(1, Math.min(8 * 1024 * 1024, content.length() * 3)))) {
            if (input == null) return null;
            ByteBuffer buffer = input.writableBuffer();
            if (!StandardCharsets.UTF_8.newEncoder().encode(CharBuffer.wrap(content), buffer, true).isUnderflow()) return null;
            handle = format == 1 ? nativeOpenSrt(buffer, buffer.position())
                    : format == 2 ? nativeOpenVtt(buffer, buffer.position())
                    : nativeOpen(buffer, buffer.position());
            if (handle == 0) return null;
            ByteBuffer output = nativeOutput(handle);
            if (output == null) { nativeClose(handle); return null; }
            return new NativeAssTrack(handle, output, nativeCount(handle));
        } catch (LinkageError | RuntimeException | OutOfMemoryError error) {
            if (handle != 0) nativeClose(handle);
            return null;
        }
    }

    public int size() { return count; }

    public synchronized int find(long position, long delay) {
        return handle == 0 ? -1 : nativeFind(handle, position, delay);
    }

    /** The returned view is valid only until the next read or close. */
    public synchronized ByteBuffer read(int index, long delay) {
        if (handle == 0 || !nativeRead(handle, index, delay)) return null;
        output.clear();
        return output;
    }

    @Override public synchronized void close() {
        if (handle != 0) {
            nativeClose(handle);
            handle = 0;
        }
    }

    private static native long nativeOpen(ByteBuffer input, int length);
    private static native long nativeOpenSrt(ByteBuffer input, int length);
    private static native long nativeOpenVtt(ByteBuffer input, int length);
    private static native ByteBuffer nativeOutput(long handle);
    private static native int nativeCount(long handle);
    private static native int nativeFind(long handle, long position, long delay);
    private static native boolean nativeRead(long handle, int index, long delay);
    private static native void nativeClose(long handle);
}
