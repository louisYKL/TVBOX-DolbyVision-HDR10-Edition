use tvbox_subtitle::{
    ass::{AssError, Rgba, UnsupportedFeature, MAX_RUNS, MAX_STYLES},
    parse_ass_track,
    pgs::{self, Packet, PgsError, Rect, Track, MAX_BITMAP_BYTES},
    IntervalIndex, SelectError, SubtitleFormat, TextTrack, Timeline, MAX_CUES, MAX_INPUT_BYTES,
};

fn ass(text: &str) -> Vec<u8> {
    format!("[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n[Events]\nFormat: Start,End,Text\nDialogue: 0:00:01.00,0:00:03.00,{text}\n").into_bytes()
}
#[test]
fn ass_styles_header_timer_and_event_formats_preserve_legacy_design() {
    let input = b"\xef\xbb\xbf[Script Info]\r\nTimer: 50,00\r\nPlayResX: 1280\r\nPlayResY: 720\r\nWrapStyle: 2\r\nScaledBorderAndShadow: yes\r\n[V4+ Styles]\r\nFormat: Fontname,Name,Fontsize,BackColour,PrimaryColour,Bold,Italic,Underline,StrikeOut,Alignment,MarginL,MarginR,MarginV,OutlineColour,Outline,Shadow,ScaleX,ScaleY,Spacing,Angle,BorderStyle\r\nStyle: Test Font,Default,24,&HFF000000,&H800000FF,-1,1,true,-1,7,11,12,13,&H00FF0000,2,3,110,90,1.5,10,3\r\n[Events]\r\nFormat: End,Style,Start,MarginR,Layer,MarginV,MarginL,Text\r\nDialogue: 0:00:03.50,Default,0:00:01.00,0,4,22,21, A,B \r\n";
    let track = parse_ass_track(input).unwrap();
    assert_eq!(track.header().timer_percent, 50.0);
    assert_eq!(
        (track.header().play_res_x, track.header().play_res_y),
        (Some(1280), Some(720))
    );
    assert!(track.header().scaled_border_and_shadow);
    let dto = track.render(0, 0).unwrap().unwrap();
    assert_eq!((dto.start_ms, dto.end_ms), (2000, 7000));
    assert_eq!(dto.text, " A,B ");
    assert_eq!(dto.cue.layer, 4);
    assert_eq!(dto.cue.layout.alignment, 7);
    assert_eq!(
        (
            dto.cue.layout.margins.left,
            dto.cue.layout.margins.right,
            dto.cue.layout.margins.vertical
        ),
        (21, 12, 22)
    );
    assert_eq!(dto.cue.layout.wrap_style, 2);
    let style = dto.runs[0].style;
    assert_eq!(dto.font(&dto.runs[0]), Some("Test Font"));
    assert_eq!(style.font_size, Some(24.0));
    assert_eq!(
        style.primary,
        Rgba {
            r: 255,
            g: 0,
            b: 0,
            a: 127
        }
    );
    assert_eq!(style.background.a, 0);
    assert!(style.bold && style.italic && style.underline && style.strikeout);
    assert_eq!(
        (style.border_x, style.shadow_y, style.scale_x, style.scale_y),
        (2.0, 3.0, 110.0, 90.0)
    );
    assert_eq!(style.border_style, 3);
}
#[test]
fn ssa_alignment_decimal_signed_colors_and_alpha_level() {
    let source = b"[V4 Styles]\nFormat: Name,Fontname,Fontsize,PrimaryColour,BackColour,Bold,Italic,Alignment,AlphaLevel\nStyle: Default,Arial,18,-16776961,0,-1,0,10,64\n[Events]\nFormat: Marked,Start,End,Style,Text\nDialogue: Marked=0,0:00:00.10,0:00:00.20,Default,ssa\n";
    let track = parse_ass_track(source).unwrap();
    let dto = track.render(0, 0).unwrap().unwrap();
    assert_eq!(dto.cue.layout.alignment, 2); // current ass_track.h SSA mapping
    assert_eq!(
        dto.runs[0].style.primary,
        Rgba {
            r: 255,
            g: 0,
            b: 0,
            a: 191
        }
    );
}
#[test]
fn ass_run_overrides_reset_colors_fonts_and_utf16_ranges() {
    let source = b"[V4+ Styles]\nFormat: Name,Fontname,Fontsize,PrimaryColour,Bold\nStyle: Default,Arial,20,&H000000FF,0\nStyle: Other,Mono,30,&H0000FF00,1\n[Events]\nFormat: Start,End,Style,Text\nDialogue: 0:00:01.00,0:00:03.00,Default,A{\\i1\\u1\\s1\\1c&HFF0000&\\1a&H80&}B{\\rOther}C{\\r}D\n";
    let track = parse_ass_track(source).unwrap();
    let dto = track.render(0, 0).unwrap().unwrap();
    assert_eq!(dto.text, "ABCD");
    assert_eq!(dto.runs.len(), 4);
    assert_eq!(
        dto.runs[1].style.primary,
        Rgba {
            r: 0,
            g: 0,
            b: 255,
            a: 127
        }
    );
    assert!(dto.runs[1].style.italic && dto.runs[1].style.underline && dto.runs[1].style.strikeout);
    assert_eq!(dto.font(&dto.runs[2]), Some("Mono"));
    assert!(dto.runs[2].style.bold);
    assert_eq!(dto.font(&dto.runs[3]), Some("Arial"));
    assert_eq!(dto.runs[3].style.primary.r, 255);

    let track = parse_ass_track(&ass("😀{\\b1}中\\Né\\hZ")).unwrap();
    let dto = track.render(0, 0).unwrap().unwrap();
    assert_eq!(dto.text, "😀中\né\u{a0}Z");
    assert_eq!((dto.runs[0].end_byte, dto.runs[0].end_utf16), (4, 2));
    assert_eq!((dto.runs[1].start_byte, dto.runs[1].start_utf16), (4, 2));
    assert_eq!(dto.run_text(&dto.runs[1]), Some("中\né\u{a0}Z"));
}

#[test]
fn ass_vector_paths_and_common_transforms_are_bounded_and_structured() {
    let vector = parse_ass_track(&ass(r#"{\p1}m 0 0 l 100 0 l 100 100 l 0 100 c"#)).unwrap();
    let dto = vector.render(0, 0).unwrap().unwrap();
    let path = dto.cue.effects.vector.as_ref().unwrap();
    assert_eq!(path.polygons.len(), 1);
    assert_eq!(path.polygons[0].first().unwrap().x, 0.0);
    assert_eq!(
        path.polygons[0].last().unwrap(),
        path.polygons[0].first().unwrap()
    );
    assert!(dto.text.is_empty());
    assert!(
        dto.cue
            .unsupported
            .contains(UnsupportedFeature::VectorDrawing)
            == false
    );

    let transformed = parse_ass_track(&ass(r#"{\t(0,100,\fs40\fscx120)}hello"#)).unwrap();
    let dto = transformed.render(0, 0).unwrap().unwrap();
    let transform = dto.cue.effects.transform.unwrap();
    assert_eq!((transform.start_ms, transform.end_ms), (0, 100));
    assert_eq!(transform.to.font_size, Some(40.0));
    assert_eq!(transform.to.scale_x, 120.0);
    assert!(!dto.cue.unsupported.contains(UnsupportedFeature::Transform));
}
#[test]
fn ass_drawing_static_position_and_complex_fallbacks_are_explicit() {
    let track = parse_ass_track(&ass("{\\an9\\pos(100,200)\\org(90,190)\\bord2\\shad-1\\fscx120\\frz15}Before{\\p1}m 0 0 l 10 10{\\p0}After{\\t(0,100,\\fs50)\\move(0,0,1,1)\\k20\\fad(1,2)\\clip(0,0,3,3)}!")).unwrap();
    let dto = track.render(0, 0).unwrap().unwrap();
    assert_eq!(dto.text, "BeforeAfter!");
    assert_eq!(dto.cue.layout.alignment, 9);
    // `\\move` retains its deterministic start point for the static renderer
    // while still reporting Motion for frame-aware callers.
    assert_eq!(dto.cue.layout.position.unwrap().x, 0.0);
    assert_eq!(dto.cue.layout.position.unwrap().y, 0.0);
    assert_eq!(dto.cue.layout.origin.unwrap().y, 190.0);
    assert_eq!(dto.runs[0].style.font_size, None); // nested transform does not leak
    assert_eq!(
        (dto.runs[0].style.border_x, dto.runs[0].style.shadow_x),
        (2.0, -1.0)
    );
    assert!(!dto
        .cue
        .unsupported
        .contains(UnsupportedFeature::VectorDrawing));
    assert!(!track
        .unsupported()
        .contains(UnsupportedFeature::VectorDrawing));
    assert!(!dto.cue.unsupported.contains(UnsupportedFeature::Transform));
    assert!(!track.unsupported().contains(UnsupportedFeature::Transform));
    for feature in [
        UnsupportedFeature::Motion,
        UnsupportedFeature::Karaoke,
        UnsupportedFeature::Fade,
        UnsupportedFeature::Clip,
        UnsupportedFeature::Blur,
    ] {
        assert!(!dto.cue.unsupported.contains(feature));
        assert!(!track.unsupported().contains(feature));
    }
    let vector_only = parse_ass_track(&ass("{\\p1}m 0 0 l 1 1")).unwrap();
    assert!(vector_only.cues()[0].effects.vector.is_some());
    assert_eq!(
        parse_ass_track(&ass("{\\pbo2}literal"))
            .unwrap()
            .render(0, 0)
            .unwrap()
            .unwrap()
            .text,
        "literal"
    );
}

#[test]
fn ass_effects_are_parsed_for_frame_aware_renderers() {
    let source = ass("{\\fad(120,340)\\fade(0,255,0,100,200,300,400)\\k20\\kf30\\clip(1,2,30,40)\\iclip(2,3,20,30)\\frx15\\fry-20\\blur2\\move(1,2,30,40,50,150)}hello");
    let track = parse_ass_track(&source).unwrap();
    let effects = &track.cues()[0].effects;
    assert_eq!((effects.fade_in_ms, effects.fade_out_ms), (120, 340));
    assert_eq!(effects.fade, Some([0, 255, 0, 100, 200, 300, 400]));
    assert_eq!(effects.karaoke, vec![(0, 20), (2, 30)]);
    assert_eq!(effects.clip.unwrap().x2, 20.0);
    assert!(effects.inverse_clip);
    assert_eq!(effects.motion.unwrap().start_ms, Some(50));
    assert_eq!(effects.rotation_x, 15.0);
    assert_eq!(effects.rotation_y, -20.0);
    assert_eq!(effects.blur, 2.0);
}
#[test]
fn ass_unknown_and_malformed_overrides_do_not_eat_text_or_panic() {
    let track = parse_ass_track(&ass("{comment}{\\unknown42}a{unclosed\\N\\z")).unwrap();
    let dto = track.render(0, 0).unwrap().unwrap();
    assert_eq!(dto.text, "a{unclosed\n\\z");
    assert!(track
        .unsupported()
        .contains(UnsupportedFeature::UnknownOverride));
    for source in [
        "{\\pos(NaN,1)}a",
        "{\\an10}a",
        "{\\1a&H100&}a",
        "{\\c&Hbadhex&}a",
        "{\\t(1,\\fs20}a",
        "{\\move(0,0,1)}a",
    ] {
        assert_eq!(
            parse_ass_track(&ass(source)).unwrap_err(),
            AssError::InvalidOverride,
            "{source}"
        );
    }
    assert_eq!(
        parse_ass_track(b"[Script Info]\nTimer: 0\n[Events]").unwrap_err(),
        AssError::InvalidHeader
    );
    assert_eq!(
        parse_ass_track(b"[Events]\nFormat: Text,Start,End").unwrap_err(),
        AssError::InvalidFormat
    );
    assert_eq!(parse_ass_track(&[255]).unwrap_err(), AssError::InvalidUtf8);
    assert_eq!(
        parse_ass_track(&vec![0; MAX_INPUT_BYTES + 1]).unwrap_err(),
        AssError::InputTooLarge
    );
}
#[test]
fn ass_limits_and_timer_rounding_are_bounded() {
    let track = parse_ass_track(b"[Script Info]\nTimer: 200\n[Events]\nFormat: Start,End,Text\nDialogue: 0:00:01.001,0:00:02.003,x").unwrap();
    assert_eq!(
        (track.cues()[0].start_ms, track.cues()[0].end_ms),
        (500, 1001)
    );
    let mut source = String::from("[V4+ Styles]\nFormat: Name\n");
    for i in 0..=MAX_STYLES {
        source.push_str(&format!("Style: S{i}\n"));
    }
    source.push_str("[Events]\n");
    assert_eq!(
        parse_ass_track(source.as_bytes()).unwrap_err(),
        AssError::StyleLimit
    );
    let mut text = String::new();
    for _ in 0..MAX_RUNS / 2 + 1 {
        text.push_str("a{\\b1}b{\\b0}");
    }
    assert_eq!(
        parse_ass_track(&ass(&text)).unwrap_err(),
        AssError::RunLimit
    );
}
#[test]
fn ass_reset_restores_style_alignment_wrap_but_preserves_cue_placement() {
    let prefix = "[Script Info]\nWrapStyle: 2\n[V4+ Styles]\nFormat: Name,Alignment,MarginL,MarginR,MarginV\nStyle: Default,2,10,20,30\nStyle: Other,7,40,50,60\n[Events]\nFormat: Start,End,Style,MarginL,Text\nDialogue: 0:00:01.00,0:00:02.00,Default,99,";
    for (tag, expected) in [("\\r", 2), ("\\rOther", 7)] {
        let source = format!("{prefix}{{\\an9\\q0\\pos(5,6)\\org(3,4)}}A{{{tag}}}B");
        let track = parse_ass_track(source.as_bytes()).unwrap();
        let dto = track.render(0, 0).unwrap().unwrap();
        assert_eq!(dto.cue.layout.alignment, expected);
        assert_eq!(dto.cue.layout.wrap_style, 2);
        assert_eq!(dto.cue.layout.position.unwrap().x, 5.0);
        assert_eq!(dto.cue.layout.origin.unwrap().y, 4.0);
        assert_eq!(dto.cue.layout.margins.left, 99);
    }
}
#[test]
fn ass_dialogue_count_is_bounded_even_for_drawing_only_sources() {
    let mut input = String::from("[Events]\nFormat: Start,End,Text\n");
    for _ in 0..=MAX_CUES {
        input.push_str("Dialogue: 0:00:00.00,0:00:01.00,{\\p1}m\n");
    }
    assert_eq!(
        parse_ass_track(input.as_bytes()).unwrap_err(),
        AssError::CueLimit
    );
}
#[test]
fn interval_index_overlaps_end_exclusive_offsets_and_extreme_times() {
    let index = IntervalIndex::new([(100, 200), (0, 1000), (150, 250), (200, 201)]).unwrap();
    let mut result = Vec::new();
    index
        .select_into(200, Timeline::new(5, 0), 5, &mut result)
        .unwrap();
    assert_eq!(result, [1, 2, 3]);
    index
        .select_into(0, Timeline::new(5, -150), 5, &mut result)
        .unwrap();
    assert_eq!(result, [1, 0, 2]);
    index
        .select_into(10, Timeline::new(5, 100), 5, &mut result)
        .unwrap();
    assert!(result.is_empty());
    assert_eq!(
        index.select_into(10, Timeline::new(5, 0), 4, &mut result),
        Err(SelectError::StaleGeneration)
    );
    assert!(result.is_empty());
    index
        .select_into(u64::MAX, Timeline::new(5, i64::MIN), 5, &mut result)
        .unwrap();
    assert!(result.is_empty());
    assert_eq!(
        IntervalIndex::new([(1, 1)]).unwrap_err(),
        SelectError::InvalidInterval
    );
    assert_eq!(
        IntervalIndex::new(std::iter::repeat_n((0, 1), MAX_CUES + 1)).unwrap_err(),
        SelectError::CueLimitExceeded
    );
}
#[test]
fn interval_tree_agrees_with_linear_reference_under_seek_and_overlap_stress() {
    let ranges: Vec<_> = (0..5000u64)
        .map(|i| {
            (
                i * 3,
                i * 3 + if i % 29 == 0 { 10_000 } else { i % 101 + 1 },
            )
        })
        .collect();
    let index = IntervalIndex::new(ranges.iter().copied()).unwrap();
    let mut found = Vec::new();
    for position in (0..20_000u32).step_by(37).rev().map(u64::from) {
        index
            .select_into(position, Timeline::default(), 0, &mut found)
            .unwrap();
        let expected: Vec<_> = ranges
            .iter()
            .enumerate()
            .filter_map(|(i, &(s, e))| (s <= position && position < e).then_some(i))
            .collect();
        assert_eq!(found, expected);
    }
}
#[test]
fn ass_and_text_tracks_reuse_borrowed_payloads_and_check_generations() {
    let mut track = parse_ass_track(b"[Events]\nFormat: Layer,Start,End,Text\nDialogue: 2,0:00:00.00,0:00:04.00,top\nDialogue: 0,0:00:01.00,0:00:03.00,bottom").unwrap();
    let mut ids = Vec::new();
    track.select_into(1000, 0, &mut ids).unwrap();
    assert_eq!(ids, [1, 0]);
    let pointer = track.render(0, 0).unwrap().unwrap().text.as_ptr();
    assert_eq!(pointer, track.render(0, 0).unwrap().unwrap().text.as_ptr());
    track.set_timeline(Timeline::new(9, -2000));
    track.select_into(0, 9, &mut ids).unwrap();
    assert_eq!(ids, [1, 0]);
    assert_eq!(track.render(1, 9).unwrap().unwrap().start_ms, 0);
    assert_eq!(
        track.render(0, 0).unwrap_err(),
        SelectError::StaleGeneration
    );
    let text = TextTrack::load(
        b"00:00:01,000 --> 00:00:02,000\n<b>styled</b>",
        SubtitleFormat::Srt,
        Timeline::new(3, 0),
    )
    .unwrap();
    assert_eq!(text.render(0, 3).unwrap().unwrap().text, "<b>styled</b>");
    text.select_into(2000, 3, &mut ids).unwrap();
    assert!(ids.is_empty());
}

fn segment(out: &mut Vec<u8>, pts: u32, kind: u8, body: &[u8]) {
    out.extend_from_slice(b"PG");
    out.extend_from_slice(&pts.to_be_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(kind);
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
}
fn pcs(
    width: u16,
    height: u16,
    state: u8,
    objects: &[(u16, u8, u16, u16, Option<Rect>)],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&[0x10, 0, 1, state, 0, 0, objects.len() as u8]);
    for &(id, window, x, y, crop) in objects {
        out.extend_from_slice(&id.to_be_bytes());
        out.push(window);
        out.push(0x40 | if crop.is_some() { 0x80 } else { 0 });
        out.extend_from_slice(&x.to_be_bytes());
        out.extend_from_slice(&y.to_be_bytes());
        if let Some(crop) = crop {
            for n in [crop.x, crop.y, crop.width, crop.height] {
                out.extend_from_slice(&n.to_be_bytes());
            }
        }
    }
    out
}
fn ods(
    id: u16,
    version: u8,
    flags: u8,
    width: u16,
    height: u16,
    total: usize,
    rle: &[u8],
) -> Vec<u8> {
    let mut out = id.to_be_bytes().to_vec();
    out.extend_from_slice(&[version, flags]);
    if flags & 0x80 != 0 {
        let length = (total + 4) as u32;
        out.extend_from_slice(&length.to_be_bytes()[1..]);
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
    }
    out.extend_from_slice(rle);
    out
}
fn palette(out: &mut Vec<u8>, pts: u32, version: u8, y: u8, alpha: u8) {
    segment(out, pts, 0x14, &[0, version, 1, y, 128, 128, alpha]);
}
fn simple_pgs() -> Vec<u8> {
    let mut out = Vec::new();
    segment(
        &mut out,
        90_000,
        0x16,
        &pcs(1920, 1080, 0x80, &[(1, 0, 100, 200, None)]),
    );
    palette(&mut out, 90_000, 0, 255, 128);
    segment(&mut out, 90_000, 0x15, &ods(1, 0, 0xc0, 2, 1, 2, &[1, 1]));
    segment(&mut out, 90_000, 0x80, &[]);
    segment(&mut out, 180_000, 0x16, &pcs(1920, 1080, 0, &[]));
    segment(&mut out, 180_000, 0x80, &[]);
    out
}
#[test]
fn pgs_full_segment_stream_load_select_render_and_clear() {
    let source = simple_pgs();
    let mut track = Track::load(&source, Timeline::new(7, -500)).unwrap();
    assert_eq!(track.len(), 1);
    assert_eq!(track.source_bytes(), source.len());
    let mut ids = Vec::new();
    track.select_into(500, 7, &mut ids).unwrap();
    assert_eq!(ids, [0]);
    let dto = track.render(0, 7).unwrap();
    assert_eq!((dto.start_ms, dto.end_ms), (500, 1500));
    let plane = dto.planes().next().unwrap();
    assert_eq!(plane.pixels, [128, 128, 128, 128, 128, 128, 128, 128]);
    assert_eq!((plane.destination.x, plane.destination.y), (100, 200));
    assert!(plane.forced);
    let pointer = plane.pixels.as_ptr();
    assert_eq!(
        track
            .render(0, 7)
            .unwrap()
            .planes()
            .next()
            .unwrap()
            .pixels
            .as_ptr(),
        pointer
    );
    track.select_into(1500, 7, &mut ids).unwrap();
    assert!(ids.is_empty());
    assert_eq!(track.render(0, 6).unwrap_err(), PgsError::StaleGeneration);
}
#[test]
fn pgs_fragments_windows_crops_and_palette_snapshots() {
    let mut source = Vec::new();
    let pts = 90_000;
    let crop = Rect {
        x: 1,
        y: 0,
        width: 3,
        height: 1,
    };
    segment(
        &mut source,
        pts,
        0x16,
        &pcs(20, 10, 0x80, &[(3, 2, 4, 4, Some(crop))]),
    );
    let mut wds = vec![1, 2];
    for n in [5u16, 4, 2, 1] {
        wds.extend_from_slice(&n.to_be_bytes());
    }
    segment(&mut source, pts, 0x17, &wds);
    palette(&mut source, pts, 0, 255, 255);
    segment(
        &mut source,
        pts,
        0x15,
        &ods(3, 0, 0x80, 4, 1, 3, &[0, 0x84]),
    );
    segment(&mut source, pts, 0x15, &ods(3, 0, 0x40, 0, 0, 0, &[1]));
    segment(&mut source, pts, 0x80, &[]);
    segment(
        &mut source,
        pts * 2,
        0x16,
        &pcs(20, 10, 0, &[(3, 2, 4, 4, Some(crop))]),
    );
    palette(&mut source, pts * 2, 1, 0, 255);
    segment(&mut source, pts * 2, 0x80, &[]);
    let mut track = Track::load(&source, Timeline::default()).unwrap();
    let plane = track.render(0, 0).unwrap().planes().next().unwrap();
    assert_eq!(
        plane.source,
        Rect {
            x: 2,
            y: 0,
            width: 2,
            height: 1
        }
    );
    assert_eq!(
        plane.destination,
        Rect {
            x: 5,
            y: 4,
            width: 2,
            height: 1
        }
    );
    assert_eq!(plane.pixels, &[255; 16]);
    assert_eq!(
        track.render(1, 0).unwrap().planes().next().unwrap().pixels,
        [0, 0, 0, 255].repeat(4)
    );
    assert_eq!(
        track.render(0, 0).unwrap().planes().next().unwrap().pixels,
        &[255; 16]
    );
    assert_eq!(track.cached_frame_count(), 2);
}
#[test]
fn pgs_raw_demuxed_packet_load_and_pts_wrap() {
    let mut packet = Vec::new();
    let sup = simple_pgs();
    let mut offset = 0;
    let mut packets = Vec::<(u32, Vec<u8>)>::new();
    while offset < sup.len() {
        let pts = u32::from_be_bytes(sup[offset + 2..offset + 6].try_into().unwrap());
        let len = u16::from_be_bytes(sup[offset + 11..offset + 13].try_into().unwrap()) as usize;
        packet.extend_from_slice(&sup[offset + 10..offset + 13 + len]);
        packets.push((pts, std::mem::take(&mut packet)));
        offset += 13 + len;
    }
    let refs: Vec<_> = packets
        .iter()
        .map(|(pts, data)| Packet {
            pts_90khz: *pts,
            data,
        })
        .collect();
    let mut track = Track::load_packets(&refs, Timeline::default()).unwrap();
    assert_eq!(track.render(0, 0).unwrap().plane_count(), 1);
    let mut wrapped = Vec::new();
    segment(
        &mut wrapped,
        u32::MAX - 90,
        0x16,
        &pcs(10, 10, 0x80, &[(1, 0, 0, 0, None)]),
    );
    palette(&mut wrapped, u32::MAX - 90, 0, 255, 255);
    segment(&mut wrapped, 0, 0x15, &ods(1, 0, 0xc0, 1, 1, 1, &[1]));
    segment(&mut wrapped, 0, 0x80, &[]);
    segment(&mut wrapped, 90, 0x16, &pcs(10, 10, 0, &[]));
    segment(&mut wrapped, 90, 0x80, &[]);
    let track = Track::load(&wrapped, Timeline::default()).unwrap();
    assert_eq!(track.frames()[0].end_ms, ((1u64 << 32) + 90) / 90);
}
#[test]
fn pgs_cache_is_two_frames_and_eight_mib_not_two_unbounded_bitmaps() {
    let mut source = Vec::new();
    let mut rle = Vec::new();
    for _ in 0..1000 {
        rle.extend_from_slice(&[0, 0xc6, 0x40, 1, 0, 0]);
    } // 1600 pixels per row
    for i in 0..3u32 {
        let pts = (i + 1) * 90_000;
        segment(
            &mut source,
            pts,
            0x16,
            &pcs(
                1920,
                1080,
                if i == 0 { 0x80 } else { 0 },
                &[(1, 0, 0, 0, None)],
            ),
        );
        if i == 0 {
            palette(&mut source, pts, 0, 255, 255);
            segment(
                &mut source,
                pts,
                0x15,
                &ods(1, 0, 0xc0, 1600, 1000, rle.len(), &rle),
            );
        }
        segment(&mut source, pts, 0x80, &[]);
    }
    let mut track = Track::load(&source, Timeline::default()).unwrap();
    for i in [0, 1, 2, 0] {
        assert_eq!(
            track
                .render(i, 0)
                .unwrap()
                .planes()
                .next()
                .unwrap()
                .pixels
                .len(),
            6_400_000
        );
        assert!(track.cached_bitmap_bytes() <= MAX_BITMAP_BYTES);
        assert_eq!(track.cached_frame_count(), 1);
    }
    track.clear_cache();
    assert_eq!(track.cached_bitmap_bytes(), 0);
}
#[test]
fn pgs_missing_and_malformed_data_has_explicit_errors() {
    assert_eq!(
        Track::load(&[], Timeline::default()).unwrap_err(),
        PgsError::NoFrames
    );
    assert_eq!(
        Track::load(&[0x78, 0x9c], Timeline::default()).unwrap_err(),
        PgsError::UnsupportedCompression
    );
    assert_eq!(
        Track::load(&vec![0; MAX_INPUT_BYTES + 1], Timeline::default()).unwrap_err(),
        PgsError::InputTooLarge
    );
    let mut source = Vec::new();
    segment(&mut source, 0, 0x99, &[]);
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::UnsupportedSegment(0x99)
    );
    let mut source = Vec::new();
    segment(
        &mut source,
        0,
        0x16,
        &pcs(10, 10, 0x80, &[(1, 0, 0, 0, None)]),
    );
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::MissingEnd
    );
    segment(&mut source, 0, 0x80, &[]);
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::MissingPalette
    );
    let mut source = Vec::new();
    segment(
        &mut source,
        0,
        0x16,
        &pcs(10, 10, 0x80, &[(1, 0, 0, 0, None)]),
    );
    palette(&mut source, 0, 0, 255, 255);
    segment(&mut source, 0, 0x80, &[]);
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::MissingObject
    );
    for (flags, width, height, total, rle, expected) in [
        (0x80, 1, 1, 1, vec![1], PgsError::IncompleteObject),
        (0xc0, 1, 1, 2, vec![1], PgsError::IncompleteObject),
        (0xc0, 1, 1, 2, vec![1, 1], PgsError::InvalidRle),
        (0xc0, 8192, 8192, 1, vec![1], PgsError::MemoryLimit),
        (0xc0, 1, 1, 1, vec![2], PgsError::InvalidPalette),
    ] {
        let mut source = Vec::new();
        segment(
            &mut source,
            0,
            0x16,
            &pcs(10, 10, 0x80, &[(1, 0, 0, 0, None)]),
        );
        palette(&mut source, 0, 0, 255, 255);
        segment(
            &mut source,
            0,
            0x15,
            &ods(1, 0, flags, width, height, total, &rle),
        );
        segment(&mut source, 0, 0x80, &[]);
        assert_eq!(
            Track::load(&source, Timeline::default()).unwrap_err(),
            expected
        );
    }
}
#[test]
fn pgs_rle_empty_lines_terminal_markers_and_trailing_garbage() {
    let mut out = [9u8; 8];
    let palette = [0; 256];
    assert!(pgs::decode_pgs_rgba(
        &[0, 0, 0, 0],
        &palette,
        &mut out,
        4,
        1,
        2
    ));
    assert_eq!(out, [0; 8]);
    assert!(pgs::decode_pgs_rgba(
        &[1, 0, 0],
        &palette,
        &mut out,
        4,
        1,
        1
    ));
    assert!(!pgs::decode_pgs_rgba(&[1, 0], &palette, &mut out, 4, 1, 1));
    assert!(!pgs::decode_pgs_rgba(&[1, 1], &palette, &mut out, 4, 1, 1));
    assert!(!pgs::decode_pgs_rgba(
        &[1, 0, 0, 0, 0],
        &palette,
        &mut out,
        4,
        1,
        1
    ));
}
#[test]
fn pgs_palette_segment_and_metadata_limits_are_bounded() {
    let mut source = Vec::new();
    for i in 0..=pgs::MAX_PALETTE_VERSIONS {
        palette(&mut source, 0, i as u8, 255, 255);
    }
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::PaletteLimit
    );
    let mut source = Vec::new();
    for i in 0..=pgs::MAX_SEGMENTS / 2 {
        segment(&mut source, i as u32 * 90, 0x16, &pcs(10, 10, 0, &[]));
        segment(&mut source, i as u32 * 90, 0x80, &[]);
    }
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::SegmentLimit
    );
    let mut source = Vec::new();
    for i in 0..2048 {
        palette(&mut source, 0, i as u8, 255, 255);
    }
    for i in 0..40_000u32 {
        let pts = i * 90;
        segment(
            &mut source,
            pts,
            0x16,
            &pcs(10, 10, if i == 0 { 0x80 } else { 0 }, &[(1, 0, 0, 0, None)]),
        );
        if i == 0 {
            palette(&mut source, 0, 0, 255, 255);
            segment(&mut source, 0, 0x15, &ods(1, 0, 0xc0, 1, 1, 1, &[1]));
        }
        segment(&mut source, pts, 0x80, &[]);
    }
    assert_eq!(
        Track::load(&source, Timeline::default()).err(),
        Some(PgsError::MemoryLimit)
    );
}
#[test]
fn pgs_invalid_window_crop_epoch_and_timestamp_are_explicit() {
    let mut source = Vec::new();
    segment(
        &mut source,
        90_000,
        0x16,
        &pcs(
            10,
            10,
            0x80,
            &[(
                1,
                0,
                0,
                0,
                Some(Rect {
                    x: 1,
                    y: 0,
                    width: 1,
                    height: 1,
                }),
            )],
        ),
    );
    palette(&mut source, 0, 0, 255, 255);
    segment(&mut source, 0, 0x15, &ods(1, 0, 0xc0, 1, 1, 1, &[1]));
    segment(&mut source, 0, 0x80, &[]);
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::InvalidObject
    );
    let mut source = simple_pgs();
    segment(
        &mut source,
        270_000,
        0x16,
        &pcs(1920, 1080, 0x80, &[(1, 0, 0, 0, None)]),
    );
    segment(&mut source, 0, 0x80, &[]);
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::MissingPalette
    );
    let mut source = simple_pgs();
    segment(&mut source, 90_000, 0x16, &pcs(1920, 1080, 0, &[]));
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::NonMonotonicTimestamp
    );
    let mut source = Vec::new();
    segment(
        &mut source,
        0,
        0x16,
        &pcs(10, 10, 0x80, &[(1, 1, 0, 0, None)]),
    );
    let mut window = vec![1, 0];
    for n in [0u16, 0, 10, 10] {
        window.extend_from_slice(&n.to_be_bytes());
    }
    segment(&mut source, 0, 0x17, &window);
    palette(&mut source, 0, 0, 255, 255);
    segment(&mut source, 0, 0x15, &ods(1, 0, 0xc0, 1, 1, 1, &[1]));
    segment(&mut source, 0, 0x80, &[]);
    assert_eq!(
        Track::load(&source, Timeline::default()).unwrap_err(),
        PgsError::MissingWindow
    );
}
#[test]
fn malformed_prefixes_and_mutated_binary_sources_never_panic() {
    let source = simple_pgs();
    for len in 0..source.len() {
        let _ = Track::load(&source[..len], Timeline::default());
    }
    let mut seed = 1u32;
    for _ in 0..1000 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let mut mutated = source.clone();
        let i = seed as usize % mutated.len();
        mutated[i] = (seed >> 24) as u8;
        let _ = Track::load(&mutated, Timeline::default());
    }
    let text = ass("😀{\\b1\\pos(3,4)}字\\Nend");
    for len in 0..text.len() {
        let _ = parse_ass_track(&text[..len]);
    }
}
