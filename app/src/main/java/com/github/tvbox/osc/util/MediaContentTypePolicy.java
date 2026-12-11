package com.github.tvbox.osc.util;

import java.util.Locale;

/** Keeps misleading file names and generic server headers from selecting one extractor too early. */
public final class MediaContentTypePolicy {
    private MediaContentTypePolicy() {
    }

    /**
     * Returns a content type that lets ExoPlayer sniff the bytes when the URL suffix is known to
     * be unreliable. A real MP3 still reaches Mp3Extractor after sniffing; a video named .mp3 is
     * allowed to reach MP4/Matroska/TS extractors as well.
     */
    public static String normalizePassthroughContentType(String url, String upstreamContentType) {
        String lowerUrl = url == null ? "" : url.toLowerCase(Locale.US);
        boolean ambiguousSuffix = hasPathSuffix(lowerUrl, ".mp3")
                || hasPathSuffix(lowerUrl, ".iso");
        String normalized = upstreamContentType == null
                ? ""
                : upstreamContentType.trim().toLowerCase(Locale.US);

        if (ambiguousSuffix && (normalized.isEmpty()
                || normalized.startsWith("audio/")
                || normalized.contains("iso")
                || isGenericBinaryType(normalized))) {
            return "video/*";
        }
        if (!normalized.isEmpty() && !isGenericBinaryType(normalized)
                && !"video/*".equals(normalized)) {
            return upstreamContentType.trim();
        }
        if (hasPathSuffix(lowerUrl, ".mp4") || hasPathSuffix(lowerUrl, ".m4v")) {
            return "video/mp4";
        }
        if (hasPathSuffix(lowerUrl, ".mkv") || hasPathSuffix(lowerUrl, ".webm")) {
            return hasPathSuffix(lowerUrl, ".webm") ? "video/webm" : "video/x-matroska";
        }
        if (hasPathSuffix(lowerUrl, ".ts") || hasPathSuffix(lowerUrl, ".m2ts")) {
            return "video/mp2t";
        }
        if (hasPathSuffix(lowerUrl, ".m3u8")) {
            return "application/vnd.apple.mpegurl";
        }
        if (hasPathSuffix(lowerUrl, ".aac")) {
            return "audio/aac";
        }
        return "video/*";
    }

    private static boolean hasPathSuffix(String value, String suffix) {
        if (value == null || value.isEmpty()) {
            return false;
        }
        int query = value.indexOf('?');
        int fragment = value.indexOf('#');
        int end = value.length();
        if (query >= 0) {
            end = Math.min(end, query);
        }
        if (fragment >= 0) {
            end = Math.min(end, fragment);
        }
        return value.substring(0, end).endsWith(suffix);
    }

    private static boolean isGenericBinaryType(String value) {
        return "application/octet-stream".equals(value)
                || "application/oct-stream".equals(value)
                || "binary/octet-stream".equals(value)
                || "video/*".equals(value);
    }
}
