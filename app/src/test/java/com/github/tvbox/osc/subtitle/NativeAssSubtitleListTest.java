package com.github.tvbox.osc.subtitle;

import com.github.tvbox.osc.subtitle.model.Subtitle;
import org.junit.Test;
import static org.junit.Assert.*;
import static org.junit.Assume.assumeNotNull;

public class NativeAssSubtitleListTest {
    private static final String ASS = "[V4+ Styles]\n"
            + "Format: Name,Fontname,Fontsize,PrimaryColour,BackColour,Bold,Italic,Underline,Alignment\n"
            + "Style: Main,Arial,30,&H00030201,&H80060504,-1,0,-1,8\n[Events]\n"
            + "Format: Start,End,Style,Text\n"
            + "Dialogue: 0:00:01.00,0:00:10.00,Main,中文\\Nhello,comma\n"
            + "Dialogue: 0:00:02.00,0:00:03.00,Main,second\n";

    @Test public void currentCueIsCachedAndOverlapSeekAndDelayStayInNativeTimeline() {
        NativeAssSubtitleList list = NativeAssSubtitleList.parse(ASS);
        assumeNotNull(list);
        try {
            assertEquals(2, list.size());
            Subtitle cue = SubtitleFinder.find(1500, list);
            assertEquals("中文<br />hello,comma", cue.content);
            assertEquals("010203ff", cue.style.color);
            assertEquals("0405067f", cue.style.backgroundColor);
            assertEquals("top-center", cue.style.textAlign);
            assertTrue(cue.style.bold);
            assertTrue(cue.style.underline);
            assertSame(cue, SubtitleFinder.find(1600, list));
            assertEquals("second", SubtitleFinder.find(2500, list).content);
            assertEquals(cue.content, SubtitleFinder.find(5000, list).content);
            list.addDelay(1000);
            assertNull(SubtitleFinder.find(1500, list));
            assertEquals(2000, SubtitleFinder.find(2200, list).start.mseconds);
        } finally { list.close(); }
        list.close();
        assertNull(SubtitleFinder.find(5000, list));
        assertEquals(0, list.size());
    }

    @Test public void closeCanRaceWithPlaybackLookup() throws Exception {
        NativeAssSubtitleList list = NativeAssSubtitleList.parse(ASS);
        assumeNotNull(list);
        java.util.concurrent.atomic.AtomicReference<Throwable> failure = new java.util.concurrent.atomic.AtomicReference<>();
        Thread reader = new Thread(() -> {
            try {
                for (int i = 0; i < 2000; i++) SubtitleFinder.find(1000 + i, list);
            } catch (Throwable error) { failure.set(error); }
        });
        reader.start();
        list.close();
        reader.join();
        assertNull(failure.get());
    }
}
