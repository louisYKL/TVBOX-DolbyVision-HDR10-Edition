package com.google.android.exoplayer2.upstream;

import java.nio.ByteBuffer;
import org.junit.Test;
import static org.junit.Assert.*;
import static org.junit.Assume.assumeTrue;

public class NativeAllocationTest {
    @Test public void pooledPayloadHasIndependentReaderWriterAndIsReusedBeforeTrim() {
        DefaultAllocator allocator = new DefaultAllocator(true, 64 * 1024);
        Allocation block = allocator.allocate();
        try {
            assumeTrue(block.isNative());
            block.write(9, new byte[]{1, 2, 3}, 0, 3);
            ByteBuffer output = ByteBuffer.allocateDirect(2);
            block.read(9, output, 2);
            assertEquals(1, output.get(0));
            block.write(11, new byte[]{4, 5}, 0, 2);
            byte[] bytes = new byte[4];
            block.read(9, bytes, 0, 4);
            assertArrayEquals(new byte[]{1, 2, 4, 5}, bytes);
        } finally { allocator.release(block); }
        assertSame(block, allocator.allocate());
        allocator.release(block);
        allocator.reset();
        assertFalse(block.isNative());
        assertEquals(0, allocator.getTotalBytesAllocated());
    }

    @Test public void preallocatedJavaBlocksKeepOffsetSemantics() {
        DefaultAllocator allocator = new DefaultAllocator(true, 16, 2);
        Allocation first = allocator.allocate(), second = allocator.allocate();
        first.write(first.offset, new byte[]{1}, 0, 1);
        second.write(second.offset, new byte[]{2}, 0, 1);
        byte[] out = new byte[1];
        first.read(first.offset, out, 0, 1); assertEquals(1, out[0]);
        second.read(second.offset, out, 0, 1); assertEquals(2, out[0]);
        allocator.release(first); allocator.release(second); allocator.reset();
    }
}
