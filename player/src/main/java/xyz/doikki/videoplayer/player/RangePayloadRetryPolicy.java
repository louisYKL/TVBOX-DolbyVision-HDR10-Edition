package xyz.doikki.videoplayer.player;

final class RangePayloadRetryPolicy {
    private static final long BASE_DELAY_MS = 250L;
    private static final long MAX_DELAY_MS = 1_000L;
    static final long RECOVERY_DEADLINE_MS = 30_000L;
    private static final int MAX_OPEN_ATTEMPTS = 6;
    private static final int MAX_PAYLOAD_ATTEMPTS = 8;

    private RangePayloadRetryPolicy() {
    }

    static boolean shouldRetry(int completedAttempts, long elapsedMs, boolean prefetch) {
        // A short Range body is not EOF when the source advertised more bytes. Reopen that exact
        // range for a bounded recovery window, then let the player rebuild the data source.
        return completedAttempts > 0
                && elapsedMs >= 0L
                && elapsedMs < RECOVERY_DEADLINE_MS
                && completedAttempts < (prefetch ? MAX_PAYLOAD_ATTEMPTS / 2 : MAX_PAYLOAD_ATTEMPTS);
    }

    static boolean shouldRetryOpen(int failedAttempts, long elapsedMs, boolean prefetch) {
        // A failed call has no response body to drain, so it is safe to retry quickly. The
        // deadline prevents a dead proxy from keeping ExoPlayer's loader blocked forever.
        return failedAttempts > 0
                && elapsedMs >= 0L
                && elapsedMs < RECOVERY_DEADLINE_MS
                && failedAttempts < (prefetch ? MAX_OPEN_ATTEMPTS / 2 : MAX_OPEN_ATTEMPTS);
    }

    static long retryDelayMs(int completedAttempts) {
        long safeAttempts = Math.max(1, completedAttempts);
        return Math.min(MAX_DELAY_MS, BASE_DELAY_MS * safeAttempts);
    }
}
