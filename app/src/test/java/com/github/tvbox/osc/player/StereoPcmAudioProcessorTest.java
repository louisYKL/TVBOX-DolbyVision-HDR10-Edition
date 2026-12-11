package com.github.tvbox.osc.player;

import com.google.android.exoplayer2.C;
import com.google.android.exoplayer2.audio.AudioProcessor;

import org.junit.Test;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;

public class StereoPcmAudioProcessorTest {
    @Test
    public void multichannelInputIsConsumedAndConvertedToStereo() throws Exception {
        StereoPcmAudioProcessor processor = configuredProcessor(6);
        ByteBuffer input = ByteBuffer.allocateDirect(13).order(ByteOrder.nativeOrder());
        input.putShort((short) 1000);
        input.putShort((short) 2000);
        input.putShort((short) 1000);
        input.putShort((short) 400);
        input.putShort((short) 600);
        input.putShort((short) 800);
        input.put((byte) 0x7f);
        input.flip();

        processor.queueInput(input);

        assertFalse(input.hasRemaining());
        ByteBuffer output = processor.getOutput().order(ByteOrder.nativeOrder());
        assertEquals(4, output.remaining());
        assertEquals(2107, output.getShort());
        assertEquals(3207, output.getShort());
    }

    @Test
    public void partialFrameIsConsumedWithoutStallingTheSink() throws Exception {
        StereoPcmAudioProcessor processor = configuredProcessor(6);
        ByteBuffer input = ByteBuffer.allocateDirect(1);
        input.put((byte) 0x7f).flip();

        processor.queueInput(input);

        assertFalse(input.hasRemaining());
        assertEquals(0, processor.getOutput().remaining());
    }

    @Test
    public void floatMultichannelInputIsConvertedToStereoPcm16() throws Exception {
        StereoPcmAudioProcessor processor = configuredProcessor(3, C.ENCODING_PCM_FLOAT);
        ByteBuffer input = ByteBuffer.allocateDirect(3 * 4).order(ByteOrder.nativeOrder());
        input.putFloat(1.0f).putFloat(-1.0f).putFloat(0.5f).flip();

        processor.queueInput(input);

        ByteBuffer output = processor.getOutput().order(ByteOrder.nativeOrder());
        assertEquals(4, output.remaining());
        assertEquals(Short.MAX_VALUE, output.getShort());
        assertEquals((short) -21183, output.getShort());
    }

    private StereoPcmAudioProcessor configuredProcessor(int channels)
            throws AudioProcessor.UnhandledAudioFormatException {
        return configuredProcessor(channels, C.ENCODING_PCM_16BIT);
    }

    private StereoPcmAudioProcessor configuredProcessor(int channels, int encoding)
            throws AudioProcessor.UnhandledAudioFormatException {
        StereoPcmAudioProcessor processor = new StereoPcmAudioProcessor();
        AudioProcessor.AudioFormat output = processor.configure(
                new AudioProcessor.AudioFormat(48_000, channels, encoding));
        assertEquals(2, output.channelCount);
        processor.flush();
        return processor;
    }
}
