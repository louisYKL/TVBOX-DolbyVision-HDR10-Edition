package com.github.tvbox.osc.subtitle;

import com.github.tvbox.osc.subtitle.model.Style;
import com.github.tvbox.osc.subtitle.model.Subtitle;
import com.github.tvbox.osc.subtitle.model.Time;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.AbstractList;
import java.util.Locale;
import xyz.doikki.videoplayer.player.NativeAssTrack;

/** Lazily materializes the current cue, keeping the full timeline in a native arena. */
final class NativeAssSubtitleList extends AbstractList<Subtitle> implements AutoCloseable {
    private final NativeAssTrack track;
    private long delay;
    private boolean closed;
    private int cachedIndex = -1;
    private Subtitle cached;

    private NativeAssSubtitleList(NativeAssTrack track) { this.track = track; }

    static NativeAssSubtitleList parse(String content) {
        return wrap(NativeAssTrack.parse(content));
    }

    static NativeAssSubtitleList parseSrt(String content) {
        return wrap(NativeAssTrack.parseSrt(content));
    }

    static NativeAssSubtitleList parseVtt(String content) {
        return wrap(NativeAssTrack.parseVtt(content));
    }

    private static NativeAssSubtitleList wrap(NativeAssTrack track) {
        if (track == null) return null;
        try {
            return new NativeAssSubtitleList(track);
        } catch (OutOfMemoryError error) {
            track.close();
            return null;
        }
    }

    @Override public synchronized int size() { return closed ? 0 : track.size(); }

    synchronized Subtitle find(long position) {
        int index = track.find(position, delay);
        return index < 0 ? null : get(index);
    }

    synchronized void addDelay(int milliseconds) {
        delay = Math.max(-Integer.MAX_VALUE, Math.min(Integer.MAX_VALUE, delay + milliseconds));
        cachedIndex = -1;
        cached = null;
    }

    @Override public synchronized Subtitle get(int index) {
        if (closed || index < 0 || index >= track.size()) throw new IndexOutOfBoundsException();
        if (cachedIndex == index) return cached;
        ByteBuffer buffer = track.read(index, delay);
        if (buffer == null) throw new IllegalStateException("ASS track is closed");
        Subtitle subtitle = new Subtitle();
        subtitle.start = new Time("", "");
        subtitle.start.mseconds = buffer.getInt(0);
        subtitle.end = new Time("", "");
        subtitle.end.mseconds = buffer.getInt(4);
        int flags = buffer.getInt(8), alignment = buffer.getInt(12);
        int color = buffer.getInt(16), background = buffer.getInt(20);
        int textLength = buffer.getInt(24), fontLength = buffer.getInt(28), sizeLength = buffer.getInt(32);
        boolean plainText = buffer.getInt(36) != 0;
        buffer.position(64);
        subtitle.content = readText(buffer, textLength);
        if (!plainText) {
            Style style = new Style("native-ass");
            style.font = readText(buffer, fontLength);
            style.fontSize = readText(buffer, sizeLength);
            style.color = String.format(Locale.ROOT, "%08x", color);
            style.backgroundColor = String.format(Locale.ROOT, "%08x", background);
            style.bold = (flags & 1) != 0;
            style.italic = (flags & 2) != 0;
            style.underline = (flags & 4) != 0;
            String[] alignments = {"", "bottom-left", "bottom-center", "bottom-right",
                    "mid-left", "mid-center", "mid-right", "top-left", "top-center", "top-right"};
            style.textAlign = alignment > 0 && alignment < alignments.length ? alignments[alignment] : "";
            subtitle.style = style;
        }
        cachedIndex = index;
        cached = subtitle;
        return subtitle;
    }

    private static String readText(ByteBuffer buffer, int bytes) {
        int end = buffer.position() + bytes;
        buffer.limit(end);
        String result = StandardCharsets.UTF_8.decode(buffer).toString();
        buffer.limit(buffer.capacity());
        return result;
    }

    @Override public synchronized void close() {
        if (!closed) {
            closed = true;
            cached = null;
            track.close();
        }
    }
}
