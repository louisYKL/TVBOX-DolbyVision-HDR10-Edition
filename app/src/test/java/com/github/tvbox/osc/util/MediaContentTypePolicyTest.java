package com.github.tvbox.osc.util;

import org.junit.Test;

import static org.junit.Assert.assertEquals;

public class MediaContentTypePolicyTest {
    @Test
    public void misleadingMp3AndIsoSuffixesAreSniffedAsMedia() {
        assertEquals("video/*", MediaContentTypePolicy.normalizePassthroughContentType(
                "https://dav.example/movie.mp3?download=1", "audio/mpeg"));
        assertEquals("video/*", MediaContentTypePolicy.normalizePassthroughContentType(
                "https://dav.example/movie.iso", "application/x-iso9660-image"));
    }

    @Test
    public void knownTypesAndGenericBinaryUseSafeFallbacks() {
        assertEquals("video/mp4", MediaContentTypePolicy.normalizePassthroughContentType(
                "https://dav.example/movie.bin", "video/mp4"));
        assertEquals("video/*", MediaContentTypePolicy.normalizePassthroughContentType(
                "https://dav.example/movie.iso", "application/octet-stream"));
        assertEquals("audio/aac", MediaContentTypePolicy.normalizePassthroughContentType(
                "https://dav.example/audio.aac", "application/octet-stream"));
    }
}
