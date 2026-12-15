package xyz.doikki.videoplayer.player;

import android.graphics.Bitmap;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.IntBuffer;

/** Reusable palette/RLE arena. Only the final currently rendered Bitmap escapes the decoder. */
public final class NativePgsBitmap implements AutoCloseable {
    private NativeRangeBuffer arena;
    private IntBuffer colors;

    public boolean reset(int bytes) {
        if (!NativeRangeBuffer.isAvailable() || bytes <= 0 || bytes > 8 * 1024 * 1024) return false;
        try {
            if (arena == null) {
                // Reserve once per decoder. mmap touches only the pages actually written.
                arena = NativeRangeBuffer.allocate(1024 + 8 * 1024 * 1024);
                if (arena == null) return false;
                ByteBuffer input = arena.writableBuffer().order(ByteOrder.nativeOrder());
                input.limit(1024);
                colors = input.asIntBuffer();
            }
            ByteBuffer input = arena.writableBuffer();
            input.limit(1024 + bytes);
            input.position(1024);
            return true;
        } catch (LinkageError | RuntimeException | OutOfMemoryError error) {
            close();
            return false;
        }
    }

    public void append(byte[] data, int offset, int bytes) {
        arena.writableBuffer().put(data, offset, bytes);
    }

    public void copyTo(byte[] target, int bytes) {
        ByteBuffer input = arena.writableBuffer();
        input.position(1024);
        input.get(target, 0, bytes);
    }

    public Bitmap decode(int bytes, int[] palette, int width, int height) {
        if (arena == null || palette.length != 256 || width <= 0 || height <= 0
                || (long) width * height > 8 * 1024 * 1024) return null;
        Bitmap bitmap = null;
        try {
            colors.clear();
            colors.put(palette);
            bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
            if (nativeDecode(arena.writableBuffer(), bytes, bitmap)) return bitmap;
        } catch (LinkageError | RuntimeException | OutOfMemoryError error) {
            // The caller retains the bounded Java RLE decoder as its fallback.
        }
        if (bitmap != null) bitmap.recycle();
        return null;
    }

    @Override public void close() {
        if (arena != null) { arena.close(); arena = null; }
        colors = null;
    }

    private static native boolean nativeDecode(ByteBuffer input, int bytes, Bitmap bitmap);
}
