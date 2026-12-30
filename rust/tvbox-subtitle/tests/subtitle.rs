use tvbox_subtitle::{
    parse, parse_ass, parse_srt, parse_srt_with_timeline, parse_vtt, ParseError, SubtitleFormat,
    Timeline, TimelineError, MAX_CUES, MAX_INPUT_BYTES,
};

#[test]
fn srt_handles_lf_and_canonicalizes_payload_lines() {
    let subtitle = parse_srt(b"1\n00:00:00,000 --> 00:00:01,000\nfirst\rsecond\n\n2\n00:00:02,000 --> 00:00:03,000\nsecond")
        .expect("valid SRT");
    assert_eq!(subtitle.cues.len(), 2);
    assert_eq!(subtitle.text(&subtitle.cues[0]), Some("first\nsecond"));
    assert_eq!(subtitle.text(&subtitle.cues[1]), Some("second"));
}

#[test]
fn srt_without_sequence_and_vtt_numbered_identifier_share_cue_dto() {
    let srt = parse_srt(b"00:00:01,000 --> 00:00:02,000\ntext").expect("valid SRT");
    assert_eq!(srt.cues[0].id, None);

    let vtt = parse_vtt(b"WEBVTT\n\n42\n00:01.000 --> 00:02.000\ntext").expect("valid VTT");
    assert_eq!(vtt.cue_id(&vtt.cues[0]), Some("42"));
}

#[test]
fn timeline_is_attached_to_document_and_can_be_replaced() {
    let timeline = Timeline::new(19, 500);
    let mut subtitle = parse_srt_with_timeline(b"1\n00:00:01,000 --> 00:00:02,000\ntext", timeline)
        .expect("valid SRT");
    assert_eq!(subtitle.timeline, timeline);
    assert_eq!(
        subtitle.effective_times(&subtitle.cues[0]),
        Ok((1_500, 2_500))
    );

    subtitle.set_timeline(Timeline::new(20, -2_000));
    assert_eq!(
        subtitle.effective_times(&subtitle.cues[0]),
        Err(TimelineError::Underflow)
    );
}

#[test]
fn malformed_settings_and_timestamps_are_not_silently_accepted() {
    assert_eq!(
        parse_vtt(b"WEBVTT\n\n00:01.000 --> 00:02.000 not-a-setting\ntext"),
        Err(ParseError::InvalidSettings)
    );
    assert_eq!(
        parse_srt(b"1\n00:00:61,000 --> 00:01:02,000\ntext"),
        Err(ParseError::InvalidTimestamp)
    );
    assert_eq!(
        parse_vtt(b"WEBVTT\n\n00:00:01,000 --> 00:00:02,000\ntext"),
        Err(ParseError::InvalidTimestamp)
    );
}

#[test]
fn exact_size_and_cue_bounds_are_enforced() {
    assert_eq!(
        parse_srt(&vec![b' '; MAX_INPUT_BYTES + 1]),
        Err(ParseError::InputTooLarge)
    );

    let mut input = String::new();
    for index in 0..=MAX_CUES {
        input.push_str(&format!("{index}\n00:00:00,001 --> 00:00:00,002\nx\n\n"));
    }
    assert_eq!(
        parse_srt(input.as_bytes()),
        Err(ParseError::CueLimitExceeded)
    );
}

#[test]
fn ass_dialogue_is_bounded_and_converted_to_cues() {
    let source = b"[Script Info]\nTitle: test\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.50,Default,,0,0,0,,Hello\\N{\\i1}world\n";
    let subtitle = parse_ass(source).expect("valid ASS");
    assert_eq!(subtitle.cues.len(), 1);
    let cue = subtitle.cues[0];
    assert_eq!((cue.start_ms, cue.end_ms), (1_000, 3_500));
    assert_eq!(subtitle.text(&cue), Some("Hello\nworld"));
}

#[test]
fn pgs_keeps_an_explicit_decoder_boundary() {
    assert_eq!(
        parse(b"anything", SubtitleFormat::Ass),
        Err(ParseError::InvalidHeader)
    );
    assert_eq!(
        parse(b"anything", SubtitleFormat::Pgs),
        Err(ParseError::UnsupportedFormat(SubtitleFormat::Pgs))
    );
}
