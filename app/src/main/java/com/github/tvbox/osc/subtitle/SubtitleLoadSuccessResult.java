package com.github.tvbox.osc.subtitle;

import com.github.tvbox.osc.subtitle.model.TimedTextObject;

public class SubtitleLoadSuccessResult {
    public String fileName;
    public String content;
    public TimedTextObject timedTextObject;
    public String subtitlePath;
    NativeAssSubtitleList nativeSubtitles;

    void closeNativeSubtitles() {
        if (nativeSubtitles != null) {
            nativeSubtitles.close();
            nativeSubtitles = null;
        }
    }
}
