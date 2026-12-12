package com.github.tvbox.osc.player;

import com.google.android.exoplayer2.C;
import com.google.android.exoplayer2.audio.AudioProcessor;
import com.google.android.exoplayer2.audio.BaseAudioProcessor;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;

import xyz.doikki.videoplayer.player.NativePcmAudio;

/** Converts decoded mono or multichannel PCM to stereo PCM16 for optical/ARC output. */
final class StereoPcmAudioProcessor extends BaseAudioProcessor {
    private short[] inputFrame = new short[0];
    private final short[] outputFrame = new short[2];

    @Override
    protected AudioFormat onConfigure(AudioFormat inputAudioFormat)
            throws AudioProcessor.UnhandledAudioFormatException {
        if (!isSupportedPcmEncoding(inputAudioFormat.encoding)) {
            throw new AudioProcessor.UnhandledAudioFormatException(inputAudioFormat);
        }
        if (inputAudioFormat.channelCount == 2
                && inputAudioFormat.encoding == C.ENCODING_PCM_16BIT) {
            return AudioFormat.NOT_SET;
        }
        inputFrame = new short[Math.max(1, inputAudioFormat.channelCount)];
        return new AudioFormat(inputAudioFormat.sampleRate, 2, C.ENCODING_PCM_16BIT);
    }

    @Override
    public void queueInput(ByteBuffer inputBuffer) {
        int channelCount = inputAudioFormat.channelCount;
        int bytesPerInputFrame = inputAudioFormat.bytesPerFrame;
        int frameCount = bytesPerInputFrame <= 0 ? 0 : inputBuffer.remaining() / bytesPerInputFrame;
        if (frameCount <= 0) {
            // AudioProcessor callers require forward progress. A malformed partial PCM frame must
            // not be returned forever to DefaultAudioSink, where it would stall the whole clock.
            inputBuffer.position(inputBuffer.limit());
            return;
        }

        inputBuffer.order(ByteOrder.nativeOrder());
        ByteBuffer outputBuffer = replaceOutputBuffer(frameCount * 2 * 2);
        outputBuffer.order(ByteOrder.nativeOrder());
        if (NativePcmAudio.downmix(inputBuffer, outputBuffer, channelCount,
                inputAudioFormat.encoding, frameCount)) {
            outputBuffer.flip();
            return;
        }
        for (int frame = 0; frame < frameCount; frame++) {
            for (int channel = 0; channel < channelCount; channel++) {
                inputFrame[channel] = readPcm16Sample(inputBuffer, inputAudioFormat.encoding);
            }
            StereoPcmDownmix.downmixFrame(inputFrame, channelCount, outputFrame);
            outputBuffer.putShort(outputFrame[0]);
            outputBuffer.putShort(outputFrame[1]);
        }
        // Decoded PCM is normally frame aligned. Drop only an invalid trailing partial frame so
        // the sink can continue instead of repeatedly submitting the same bytes.
        inputBuffer.position(inputBuffer.limit());
        outputBuffer.flip();
    }

    private static boolean isSupportedPcmEncoding(int encoding) {
        return encoding == C.ENCODING_PCM_8BIT
                || encoding == C.ENCODING_PCM_16BIT
                || encoding == C.ENCODING_PCM_24BIT
                || encoding == C.ENCODING_PCM_32BIT
                || encoding == C.ENCODING_PCM_FLOAT;
    }

    private static short readPcm16Sample(ByteBuffer input, int encoding) {
        switch (encoding) {
            case C.ENCODING_PCM_8BIT:
                return (short) (((input.get() & 0xff) - 128) << 8);
            case C.ENCODING_PCM_16BIT:
                return input.getShort();
            case C.ENCODING_PCM_24BIT:
                int b0 = input.get() & 0xff;
                int b1 = input.get() & 0xff;
                int b2 = input.get() & 0xff;
                int sample24 = input.order() == ByteOrder.BIG_ENDIAN
                        ? (b0 << 16) | (b1 << 8) | b2
                        : b0 | (b1 << 8) | (b2 << 16);
                if ((sample24 & 0x00800000) != 0) {
                    sample24 |= 0xff000000;
                }
                return (short) (sample24 >> 8);
            case C.ENCODING_PCM_32BIT:
                return (short) (input.getInt() >> 16);
            case C.ENCODING_PCM_FLOAT:
                float sampleFloat = input.getFloat();
                if (sampleFloat >= 1f) {
                    return Short.MAX_VALUE;
                }
                if (sampleFloat <= -1f) {
                    return Short.MIN_VALUE;
                }
                return (short) Math.round(sampleFloat * Short.MAX_VALUE);
            default:
                throw new IllegalArgumentException("Unsupported PCM encoding: " + encoding);
        }
    }
}
