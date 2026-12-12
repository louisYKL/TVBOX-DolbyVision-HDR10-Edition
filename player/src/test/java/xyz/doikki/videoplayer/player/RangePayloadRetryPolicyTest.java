package xyz.doikki.videoplayer.player;

import org.junit.Test;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

public class RangePayloadRetryPolicyTest {
    @Test
    public void foregroundShortPayloadRecoveryIsBounded() {
        assertTrue(RangePayloadRetryPolicy.shouldRetry(1, 100L, false));
        assertTrue(RangePayloadRetryPolicy.shouldRetry(7, 5_000L, false));
        assertFalse(RangePayloadRetryPolicy.shouldRetry(8, 20_000L, false));
        assertFalse(RangePayloadRetryPolicy.shouldRetry(1, RangePayloadRetryPolicy.RECOVERY_DEADLINE_MS, false));
    }

    @Test
    public void prefetchShortPayloadRecoveryUsesShorterAttemptLimit() {
        assertTrue(RangePayloadRetryPolicy.shouldRetry(1, 2_000L, true));
        assertFalse(RangePayloadRetryPolicy.shouldRetry(4, 2_000L, true));
        assertTrue(RangePayloadRetryPolicy.shouldRetry(2, 8_000L, true));
    }

    @Test
    public void failedRangeOpenIsBoundedSeparatelyFromBodyTransfer() {
        assertTrue(RangePayloadRetryPolicy.shouldRetryOpen(1, 100L, false));
        assertFalse(RangePayloadRetryPolicy.shouldRetryOpen(6, 100L, false));
        assertFalse(RangePayloadRetryPolicy.shouldRetryOpen(1,
                RangePayloadRetryPolicy.RECOVERY_DEADLINE_MS, false));
    }

    @Test
    public void retryDelayBacksOffAndIsCapped() {
        assertEquals(250L, RangePayloadRetryPolicy.retryDelayMs(1));
        assertEquals(750L, RangePayloadRetryPolicy.retryDelayMs(3));
        assertEquals(1_000L, RangePayloadRetryPolicy.retryDelayMs(99));
    }
}
