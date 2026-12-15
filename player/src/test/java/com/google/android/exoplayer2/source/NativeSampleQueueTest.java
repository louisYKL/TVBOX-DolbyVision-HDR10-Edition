package com.google.android.exoplayer2.source;

import com.google.android.exoplayer2.decoder.DecoderInputBuffer;
import com.google.android.exoplayer2.upstream.DefaultAllocator;
import com.google.android.exoplayer2.util.ParsableByteArray;
import org.junit.Test;
import java.util.Arrays;
import static org.junit.Assert.*;

public class NativeSampleQueueTest {
    @Test public void samplesCrossBlocksAndResetReturnsAllocatorOwnership() {
        DefaultAllocator allocator = new DefaultAllocator(true, 16);
        SampleDataQueue queue = new SampleDataQueue(allocator);
        byte[] bytes = new byte[79];
        for (int i = 0; i < bytes.length; i++) bytes[i] = (byte) i;
        queue.sampleData(new ParsableByteArray(bytes), bytes.length);
        assertEquals(80, allocator.getTotalBytesAllocated());
        assertArrayEquals(Arrays.copyOfRange(bytes, 11, 70), read(queue, 11, 59));
        queue.reset();
        assertEquals(0, allocator.getTotalBytesAllocated());
        queue.sampleData(new ParsableByteArray(new byte[]{8, 9}), 2);
        assertArrayEquals(new byte[]{8, 9}, read(queue, 0, 2));
        queue.reset();
    }

    @Test public void discardAndRewritePreserveRetainedBytes() {
        DefaultAllocator allocator = new DefaultAllocator(true, 16);
        SampleDataQueue queue = new SampleDataQueue(allocator);
        byte[] bytes = new byte[50];
        for (int i = 0; i < bytes.length; i++) bytes[i] = (byte) i;
        queue.sampleData(new ParsableByteArray(bytes), bytes.length);
        queue.discardUpstreamSampleBytes(19);
        queue.sampleData(new ParsableByteArray(new byte[]{91, 92, 93}), 3);
        assertArrayEquals(new byte[]{17, 18, 91, 92, 93}, read(queue, 17, 5));
        queue.discardDownstreamTo(16);
        queue.rewind();
        assertArrayEquals(new byte[]{16, 17, 18}, read(queue, 16, 3));
        queue.reset();
    }

    @Test public void dataReaderShortReadsAndEofUseActualByteCount() throws Exception {
        SampleDataQueue queue = new SampleDataQueue(new DefaultAllocator(true, 16));
        assertEquals(3, queue.sampleData((target, offset, length) -> {
            Arrays.fill(target, offset, offset + 3, (byte) 7);
            return 3;
        }, 9, false));
        assertEquals(3, queue.getTotalBytesWritten());
        assertEquals(-1, queue.sampleData((target, offset, length) -> -1, 5, true));
        assertArrayEquals(new byte[]{7, 7, 7}, read(queue, 0, 3));
        queue.reset();
    }

    private static byte[] read(SampleDataQueue queue, long offset, int size) {
        SampleQueue.SampleExtrasHolder extras = new SampleQueue.SampleExtrasHolder();
        extras.offset = offset;
        extras.size = size;
        DecoderInputBuffer buffer = new DecoderInputBuffer(DecoderInputBuffer.BUFFER_REPLACEMENT_MODE_DIRECT);
        queue.readToBuffer(buffer, extras);
        buffer.flip();
        byte[] result = new byte[size];
        buffer.data.get(result);
        return result;
    }
}
