package xyz.doikki.videoplayer.player;

/** Native Aho-Corasick byte-marker scanner for container/HDR/Dolby Vision probing. */
public final class NativeStreamMarkers {
    private NativeStreamMarkers() {
    }

    public static boolean isAvailable() {
        return NativeRangeBuffer.isAvailable();
    }

    public static boolean contains(byte[] data, int length, int marker) {
        return nativeContains(data, length, marker);
    }

    /** Returns packed (flags << 32) | (profile & 0xffffffffL). */
    public static long scanPacked(byte[] data, int length) {
        return nativeScan(data, length);
    }

    private static native boolean nativeContains(byte[] data, int length, int marker);
    private static native long nativeScan(byte[] data, int length);
}
