package xyz.doikki.videoplayer.player;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;

/** Batch PCM conversion using the same stereo matrix as the Java audio processor. */
public final class NativePcmAudio {
    private NativePcmAudio() {
    }

    public static boolean downmix(ByteBuffer input, ByteBuffer output,
                                  int channels, int encoding, int frames) {
        if (!NativeRangeBuffer.isAvailable() || !input.isDirect() || !output.isDirect()
                || output.isReadOnly() || input.order() != ByteOrder.nativeOrder()
                || output.order() != ByteOrder.nativeOrder() || channels <= 0 || frames <= 0) {
            return false;
        }
        int written = nativeDownmix(input, input.position(), input.remaining(),
                output, output.position(), output.remaining(), channels, encoding, frames);
        if (written <= 0) {
            return false;
        }
        output.position(output.position() + written);
        // The decoder owns complete PCM frames. The processor consumes any malformed tail.
        input.position(input.limit());
        return true;
    }

    private static native int nativeDownmix(ByteBuffer input, int inputOffset, int inputLength,
                                            ByteBuffer output, int outputOffset, int outputLength,
                                            int channels, int encoding, int frames);
}
