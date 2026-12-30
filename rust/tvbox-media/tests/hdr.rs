use tvbox_media::hdr::*;
use tvbox_media::metadata::*;
use Mode::*;

fn frame(a: i32, b: i32) -> HdrEvidence<'static> {
    HdrEvidence {
        playback_generation: 1,
        track: 4,
        input: Color {
            transfer: a,
            ..Color::default()
        },
        output: Some(Color {
            transfer: b,
            ..Color::default()
        }),
        native_dv: None,
        sei: None,
    }
}
fn descriptor() -> Vec<u8> {
    let mut data = vec![0];
    for v in [
        34000u16, 16000, 13250, 34500, 7500, 3000, 15635, 16450, 1000, 1, 1000, 400,
    ] {
        data.extend(v.to_le_bytes());
    }
    data
}
fn dynamic() -> Vec<u8> {
    let mut data = vec![0xb5, 0, 0x3c, 0, 1, 4, 1];
    let mut i = 0;
    for (v, len) in [
        (1u32, 2),
        (1000, 27),
        (0, 1),
        (100, 17),
        (200, 17),
        (300, 17),
        (100, 17),
        (1, 4),
        (99, 7),
        (300, 17),
        (12, 10),
        (0, 1),
        (0, 1),
        (0, 1),
    ] {
        for n in (0..len).rev() {
            if i % 8 == 0 {
                data.push(0);
            }
            *data.last_mut().unwrap() |= (((v >> n) & 1) << (7 - i % 8)) as u8;
            i += 1;
        }
    }
    data
}
#[test]
fn selected_video_and_output_required() {
    for (a, b, mode) in [
        (3, 3, Sdr),
        (0, 3, Sdr),
        (-1, 0, Unknown),
        (0, 0, Unknown),
        (6, 6, Hdr10),
        (0, 7, Hlg),
        (7, 7, Hlg),
        (6, 7, Unknown),
        (6, 3, Unknown),
        (3, 7, Unknown),
    ] {
        let mut e = frame(a, b);
        assert_eq!(e.decide().mode, mode);
        e.output = None;
        assert_eq!(e.decide().mode, Unknown);
    }
}
#[test]
fn descriptor_must_be_consistent_not_merely_25_bytes() {
    let data = descriptor();
    assert!(Mastering::android(&data).is_some());
    for n in 0..25 {
        assert_eq!(Mastering::android(&data[..n]), None);
    }
    for v in 0..=255 {
        assert_eq!(Mastering::android(&[v; 25]), None);
    }
    let mut broken = data.clone();
    broken[23..].copy_from_slice(&1001u16.to_le_bytes());
    assert_eq!(Mastering::android(&broken), None);
    let mut e = frame(0, 0);
    e.output.as_mut().unwrap().static_info = &data;
    assert_eq!(e.decide().mode, Hdr10);
    e.input.transfer = 3;
    assert_eq!(e.decide().confidence, Confidence::Conflict);
}
#[test]
fn validated_t35_and_hevc_rbsp() {
    let data = dynamic();
    assert!(hdr10_plus(&data));
    let mut e = frame(0, 6);
    e.output.as_mut().unwrap().plus = &data;
    assert_eq!(e.decide().mode, Hdr10Plus);
    for n in 0..data.len() {
        assert!(!hdr10_plus(&data[..n]));
    }
    let mut nal = vec![78, 1, 4, data.len() as u8];
    for &b in &data {
        if nal.ends_with(&[0, 0]) && b <= 3 {
            nal.push(3);
        }
        nal.push(b);
    }
    nal.push(0x80);
    assert!(hevc_sei(&nal).unwrap().dynamic);
    for n in 0..nal.len() {
        assert!(hevc_sei(&nal[..n]).is_none());
    }
    nal[0] = 2;
    assert!(hevc_sei(&nal).is_none());
}
#[test]
fn native_dv_requires_valid_profile_and_level() {
    for profile in [5, 7, 8] {
        let mut e = frame(0, 6);
        e.native_dv = Some((profile, 6));
        assert_eq!(e.decide().mode, DolbyVision);
        e.native_dv = None;
        assert_eq!(e.decide().mode, Hdr10);
        for level in [0, 14, 255] {
            e.native_dv = Some((profile, level));
            assert_eq!(e.decide().mode, Unknown);
        }
    }
}
#[test]
fn source_seek_and_surface_changes_discard_queued_events() {
    let mut old = frame(6, 6);
    for (n, t) in [6, 3, 7, 0, 6].into_iter().enumerate() {
        let mut d = HdrDecision::pending(n as u64 + 2, 4);
        assert!(!d.update(&old));
        assert_eq!(d.mode, Unknown);
        let mut e = frame(t, t);
        e.playback_generation = n as u64 + 2;
        e.track = 5;
        assert!(!d.update(&e));
        e.track = 4;
        assert!(d.update(&e));
        assert_eq!(d.mode, [Hdr10, Sdr, Hlg, Unknown, Hdr10][n]);
        assert!(!d.update(&old));
        old = e;
    }
}
#[test]
fn strict_hdr_evidence_matrix_rejects_weak_or_conflicting_sources() {
    // PQ and HLG are accepted only as selected video input/output transfer evidence.
    assert_eq!(frame(6, 6).decide().mode, Hdr10);
    assert_eq!(frame(7, 7).decide().mode, Hlg);

    // A BT.2020/codec/container/title hint has no representation in Color and
    // therefore cannot promote a missing transfer or output format.
    assert_eq!(frame(0, 0).decide().mode, Unknown);

    // Valid dynamic/static metadata is accepted only with a real decoder output,
    // while conflict with an explicit SDR transfer remains Unknown.
    let dynamic_data = dynamic();
    let static_data = descriptor();
    let mut metadata = frame(0, 0);
    metadata.output.as_mut().unwrap().plus = &dynamic_data;
    assert_eq!(metadata.decide().mode, Hdr10Plus);
    metadata.output.as_mut().unwrap().transfer = 3;
    assert_eq!(metadata.decide().mode, Unknown);
    metadata.output.as_mut().unwrap().plus = &[];
    metadata.output.as_mut().unwrap().static_info = &static_data;
    assert_eq!(metadata.decide().mode, Unknown);
    metadata.output.as_mut().unwrap().transfer = 0;
    assert_eq!(metadata.decide().mode, Hdr10);
    metadata.output.as_mut().unwrap().transfer = 3;
    assert_eq!(metadata.decide().mode, Unknown);

    // Audio/subtitle/text markers are outside this selected-video evidence DTO
    // and cannot alter the result; an old generation is rejected by update().
    let mut current = HdrDecision::pending(9, 4);
    let mut old = frame(6, 6);
    old.playback_generation = 8;
    assert!(!current.update(&old));
    assert_eq!(current.mode, Unknown);
}

#[test]
fn arbitrary_truncated_metadata_never_promotes_sdr() {
    let mut state = 123u32;
    let mut bytes = vec![0u8; 8193];
    for byte in &mut bytes {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *byte = (state >> 24) as u8;
    }
    bytes[..2].copy_from_slice(&[78, 1]);
    for len in 0..=bytes.len() {
        let data = &bytes[..len];
        let sei = hevc_sei(data);
        let mut e = frame(3, 3);
        e.sei = sei.as_ref();
        e.input.static_info = data;
        e.output.as_mut().unwrap().plus = data;
        assert_eq!(e.decide().required_capability(), 0);
    }
}
