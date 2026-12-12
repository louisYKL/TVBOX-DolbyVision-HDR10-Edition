package com.github.tvbox.osc.player;

import org.junit.Test;

import java.nio.ByteBuffer;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

public class DolbyVisionRpuStripperTest {
    @Test
    public void removesRpuAndEnhancementUnitsWithMixedStartCodes() {
        ByteBuffer data = ByteBuffer.allocateDirect(64);
        put(data, 0x00, 0x00, 0x01, 0x40, 0x11,
                0x00, 0x00, 0x00, 0x01, 0x7c, 0x22, 0x23,
                0x00, 0x00, 0x01, 0x7e, 0x33,
                0x00, 0x00, 0x01, 0x42, 0x44);
        data.flip();

        DolbyVisionRpuStripper stripper = new DolbyVisionRpuStripper();
        int removed = stripper.stripInPlace(data);

        assertEquals(2, removed);
        assertArrayEquals(new byte[]{0, 0, 1, 0x40, 0x11, 0, 0, 1, 0x42, 0x44},
                remainingBytes(data));
        assertEquals(10, stripper.lastOutputBytes());
    }

    @Test
    public void preservesPrefixAndPositionWhenCompacting() {
        ByteBuffer data = ByteBuffer.allocate(64);
        data.position(3);
        put(data, 0x00, 0x00, 0x01, 0x40, 0x01,
                0x00, 0x00, 0x01, 0x7c, 0x02,
                0x00, 0x00, 0x01, 0x42, 0x03);
        data.flip();
        data.position(3);

        int removed = new DolbyVisionRpuStripper().stripInPlace(data);

        assertEquals(1, removed);
        assertEquals(3, data.position());
        assertEquals(10, data.remaining());
        assertEquals(0, data.get(3) & 0xFF);
        assertEquals(0x42, data.get(11) & 0xFF);
    }

    @Test
    public void leavesAccessUnitWithoutDolbyNalUntouched() {
        ByteBuffer data = ByteBuffer.wrap(new byte[]{0, 0, 1, 0x40, 1, 2, 3});
        int oldLimit = data.limit();

        int removed = new DolbyVisionRpuStripper().stripInPlace(data);

        assertEquals(0, removed);
        assertEquals(0, data.position());
        assertEquals(oldLimit, data.limit());
        assertArrayEquals(new byte[]{0, 0, 1, 0x40, 1, 2, 3}, remainingBytes(data));
    }

    @Test
    public void removesRpuAndEnhancementUnitsFromLengthPrefixedSamples() {
        ByteBuffer data = ByteBuffer.allocate(32);
        put(data, 0, 0, 0, 3, 0x40, 0x11, 0x12,
                0, 0, 0, 4, 0x7c, 0x22, 0x23, 0x24,
                0, 0, 0, 3, 0x42, 0x31, 0x32);
        data.flip();

        int removed = new DolbyVisionRpuStripper().stripInPlace(data);

        assertEquals(1, removed);
        assertArrayEquals(new byte[]{0, 0, 0, 3, 0x40, 0x11, 0x12,
                0, 0, 0, 3, 0x42, 0x31, 0x32}, remainingBytes(data));
    }

    @Test
    public void reusesScratchForSuccessiveLargeAccessUnits() {
        DolbyVisionRpuStripper stripper = new DolbyVisionRpuStripper();
        ByteBuffer first = sampleWithRpu(1024);
        ByteBuffer second = sampleWithRpu(512);

        assertTrue(stripper.stripInPlace(first) > 0);
        int scratchCapacity = stripper.scratchCapacity();
        assertTrue(stripper.stripInPlace(second) > 0);

        assertEquals(scratchCapacity, stripper.scratchCapacity());
        assertEquals(512 + 12, stripper.lastInputBytes());
        assertEquals(512 + 5, stripper.lastOutputBytes());
    }

    private static ByteBuffer sampleWithRpu(int payloadSize) {
        ByteBuffer data = ByteBuffer.allocateDirect(payloadSize + 16);
        put(data, 0, 0, 1, 0x40, 1);
        for (int i = 0; i < payloadSize; i++) {
            data.put((byte) ((i % 251) + 1));
        }
        put(data, 0, 0, 1, 0x7c, 2, 3, 4);
        data.flip();
        return data;
    }

    @Test
    public void lengthPrefixContainingStartCodeIsNotMisparsedAsAnnexB() {
        ByteBuffer data = ByteBuffer.allocate(300);
        data.putInt(256).put((byte) 0x40).put((byte) 1);
        for (int i = 2; i < 256; i++) data.put((byte) 9);
        data.putInt(2).put((byte) 0x7c).put((byte) 1);
        data.flip();
        assertEquals(1, new DolbyVisionRpuStripper().stripInPlace(data));
        assertEquals(260, data.remaining());
        assertEquals(256, data.getInt());
        assertEquals(0x40, data.get() & 255);
    }

    @Test
    public void malformedLengthOverflowAndAnnexBTailStayByteExact() {
        for (byte[] bytes : new byte[][]{
                {(byte) 0x80, 0, 0, 1, 0x7c, 1},
                {0, 0, 1, 0x7c, 1, 0, 0, 1},
                {0, 0, 1, 0, 0x7c, 1, 0, 0, 0, 2, 0x40, 1}}) {
            ByteBuffer data = ByteBuffer.wrap(bytes.clone());
            assertEquals(0, new DolbyVisionRpuStripper().stripInPlace(data));
            assertArrayEquals(bytes, remainingBytes(data));
        }
    }

    private static byte[] remainingBytes(ByteBuffer buffer) {
        byte[] bytes = new byte[buffer.remaining()];
        buffer.get(bytes);
        return bytes;
    }

    private static void put(ByteBuffer buffer, int... values) {
        for (int value : values) {
            buffer.put((byte) value);
        }
    }
}
