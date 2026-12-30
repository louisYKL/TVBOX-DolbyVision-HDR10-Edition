use std::sync::OnceLock;

pub const DOLBY_VISION: u32 = 1;
pub const HEVC: u32 = 1 << 1;
pub const MATROSKA: u32 = 1 << 2;
pub const HDR10: u32 = 1 << 3;
pub const HDR10_PLUS: u32 = 1 << 4;
const DOVI: u32 = 1 << 5;
const PROFILE_BASE_BIT: u32 = 8;
const PROFILE_COUNT: usize = 12;
const PROFILE_5: u32 = 1 << 20;
const PROFILE_7: u32 = 1 << 21;
const PROFILE_8: u32 = 1 << 22;
const ALPHABET_SIZE: usize = 44;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanResult {
    pub flags: u32,
    pub dolby_vision_profile: i32,
}

impl ScanResult {
    pub const fn pack(self) -> u64 {
        ((self.flags as u64) << 32) | (self.dolby_vision_profile as u32 as u64)
    }
}

struct Automaton {
    transitions: Vec<[u16; ALPHABET_SIZE]>,
    outputs: Vec<u32>,
}

static AUTOMATON: OnceLock<Automaton> = OnceLock::new();

fn symbol(byte: u8) -> Option<usize> {
    match byte {
        b'a'..=b'z' => Some((byte - b'a') as usize),
        b'A'..=b'Z' => Some((byte - b'A') as usize),
        b'0'..=b'9' => Some(26 + (byte - b'0') as usize),
        b'.' => Some(36),
        b'+' => Some(37),
        b'_' => Some(38),
        b'-' => Some(39),
        b'=' => Some(40),
        b':' => Some(41),
        b'/' => Some(42),
        b' ' => Some(43),
        _ => None,
    }
}

fn add_pattern(automaton: &mut Automaton, flags: u32, pattern: &[u8]) {
    let mut state = 0usize;
    for &byte in pattern {
        let Some(sym) = symbol(byte) else { continue };
        let next = automaton.transitions[state][sym] as usize;
        if next == 0 {
            let next = automaton.transitions.len();
            automaton.transitions.push([0; ALPHABET_SIZE]);
            automaton.outputs.push(0);
            automaton.transitions[state][sym] = next as u16;
            state = next;
        } else {
            state = next;
        }
    }
    automaton.outputs[state] |= flags;
}

fn build_automaton() -> Automaton {
    let mut automaton = Automaton {
        transitions: vec![[0; ALPHABET_SIZE]],
        outputs: vec![0],
    };
    let groups: &[(u32, &[&[u8]])] = &[
        (
            DOLBY_VISION,
            &[
                b"video/dolby-vision",
                b"dovi configuration",
                b"dolby vision",
                b"dolby_vision",
                b"dolby-vision",
                b"dolbyvision",
                b"dv profile",
                b"dv_profile",
                b"dv-profile",
                b"dvhe",
                b"dvh1",
                b"dvav",
                b"dva1",
                b"dvc1",
                b"dvcc",
                b"dvvc",
                b"dvv1",
            ],
        ),
        (
            HEVC,
            &[
                b"video/hevc",
                b"hev1",
                b"hvc1",
                b"hevc",
                b"h265",
                b"v_mpegh/iso/hevc",
            ],
        ),
        (MATROSKA, &[b".mkv", b"matroska", b"webm"]),
        (
            HDR10,
            &[
                b"hdr10",
                b"smpte2084",
                b"smpte 2084",
                b"arib-std-b67",
                b"color-transfer=6",
                b"color-transfer=7",
                b"color_transfer=6",
                b"color_transfer=7",
                b"colortransfer=6",
                b"colortransfer=7",
                b"transfer=6",
                b"transfer=7",
                b"transfer:6",
                b"transfer:7",
                b"transfer=st2084",
                b"transfer=smpte2084",
                b"transfer=smpte-st-2084",
                b"transfer=pq",
                b"transfer=hlg",
                b"transfer:hlg",
                b"video-range=pq",
                b"video-range=hlg",
                b"video_range=pq",
                b"video_range=hlg",
                b"video range=pq",
                b"video range=hlg",
                b"smpte-st-2084",
                b"hdr-static-info",
                b"hdr vivid",
                b"hdr-vivid",
                b"hdrvivid",
                b"cuva",
            ],
        ),
        (
            HDR10_PLUS,
            &[
                b"hdr10+",
                b"hdr10plus",
                b"hdr10_plus",
                b"hdr10-plus",
                b"smpte2094",
                b"smpte 2094",
            ],
        ),
        (DOVI, &[b"dovi"]),
    ];
    for &(flags, patterns) in groups {
        for &pattern in patterns {
            add_pattern(&mut automaton, flags, pattern);
        }
    }
    let profile_markers: [&[u8]; PROFILE_COUNT] = [
        b"dv_profile",
        b"dv profile",
        b"dv-profile",
        b"profile=",
        b"dvhe.",
        b"dvh1.",
        b"dvav.",
        b"dva1.",
        b"dvc1.",
        b"dvcc.",
        b"dvvc.",
        b"dvv1.",
    ];
    for (index, marker) in profile_markers.iter().enumerate() {
        add_pattern(
            &mut automaton,
            1u32 << (PROFILE_BASE_BIT + index as u32),
            marker,
        );
    }
    add_pattern(&mut automaton, PROFILE_5, b"profile 5");
    add_pattern(&mut automaton, PROFILE_5, b"profile: 5");
    add_pattern(&mut automaton, PROFILE_7, b"profile 7");
    add_pattern(&mut automaton, PROFILE_7, b"profile: 7");
    add_pattern(&mut automaton, PROFILE_8, b"profile 8");
    add_pattern(&mut automaton, PROFILE_8, b"profile: 8");

    // Complete missing transitions and propagate suffix outputs (Aho-Corasick BFS).
    let mut fallback = vec![0usize; automaton.transitions.len()];
    let mut queue = Vec::with_capacity(automaton.transitions.len());
    for sym in 0..ALPHABET_SIZE {
        let next = automaton.transitions[0][sym] as usize;
        if next != 0 {
            queue.push(next);
        }
    }
    let mut head = 0;
    while head < queue.len() {
        let state = queue[head];
        head += 1;
        for sym in 0..ALPHABET_SIZE {
            let next = automaton.transitions[state][sym] as usize;
            if next == 0 {
                automaton.transitions[state][sym] = automaton.transitions[fallback[state]][sym];
            } else {
                fallback[next] = automaton.transitions[fallback[state]][sym] as usize;
                automaton.outputs[next] |= automaton.outputs[fallback[next]];
                queue.push(next);
            }
        }
    }
    automaton
}

fn first_int_after(data: &[u8], start: usize) -> i32 {
    let end = data.len().min(start.saturating_add(64));
    let mut value: i64 = -1;
    for &byte in &data[start..end] {
        if byte.is_ascii_digit() {
            if value < 0 {
                value = 0;
            }
            value = value * 10 + (byte - b'0') as i64;
            if value > i32::MAX as i64 {
                return -1;
            }
        } else if value >= 0 {
            return value as i32;
        } else if !matches!(byte, b' ' | b':' | b'=' | b'_' | b'-' | b'.') {
            return -1;
        }
    }
    value as i32
}

pub fn scan(data: &[u8]) -> ScanResult {
    if data.is_empty() {
        return ScanResult {
            flags: 0,
            dolby_vision_profile: -1,
        };
    }
    let mut flags = if data.len() >= 4 && data[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        MATROSKA
    } else {
        0
    };
    let automaton = AUTOMATON.get_or_init(build_automaton);
    let mut state = 0usize;
    let mut profiles = [-1i32; PROFILE_COUNT];
    for (offset, &byte) in data.iter().enumerate() {
        state = symbol(byte)
            .map(|sym| automaton.transitions[state][sym] as usize)
            .unwrap_or(0);
        let found = automaton.outputs[state];
        flags |= found;
        if found >> PROFILE_BASE_BIT == 0 {
            continue;
        }
        for profile in 0..PROFILE_COUNT {
            let bit = 1u32 << (PROFILE_BASE_BIT + profile as u32);
            if found & bit != 0 && profiles[profile] < 0 {
                profiles[profile] = first_int_after(data, offset + 1);
            }
        }
    }
    let mut profile = -1;
    for (index, &value) in profiles.iter().enumerate() {
        if index == 3 && flags & DOVI == 0 {
            continue;
        }
        if value > 0 {
            profile = value;
            break;
        }
    }
    if profile < 0 {
        profile = if flags & PROFILE_5 != 0 {
            5
        } else if flags & PROFILE_7 != 0 {
            7
        } else if flags & PROFILE_8 != 0 {
            8
        } else {
            -1
        };
    }
    ScanResult {
        flags,
        dolby_vision_profile: profile,
    }
}

pub fn contains(data: &[u8], marker: u32) -> bool {
    if marker & MATROSKA != 0 && data.len() >= 4 && data[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        return true;
    }
    // Match the original short-circuit path while JNI holds the primitive array.
    let automaton = AUTOMATON.get_or_init(build_automaton);
    let mut state = 0;
    data.iter().any(|&byte| {
        state = symbol(byte)
            .map(|sym| automaton.transitions[state][sym] as usize)
            .unwrap_or(0);
        automaton.outputs[state] & marker != 0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_mixed_case_hdr_and_dovi_profile() {
        let data = b"\0Matroska V_MPEGH/ISO/HEVC DOVI Configuration DV_PROFILE=8 COLOR-TRANSFER=6 SMPTE 2094";
        let result = scan(data);
        assert_eq!(result.dolby_vision_profile, 8);
        assert_ne!(
            result.flags & (MATROSKA | HEVC | DOLBY_VISION | HDR10 | HDR10_PLUS),
            0
        );
        assert!(result.flags & HEVC != 0);
    }

    #[test]
    fn profile_equals_needs_dovi() {
        assert_eq!(scan(b"hevc profile=10").dolby_vision_profile, -1);
        assert_eq!(scan(b"dovi profile=7").dolby_vision_profile, 7);
    }

    #[test]
    fn matroska_signature_is_binary_safe() {
        assert!(contains(&[0x1a, 0x45, 0xdf, 0xa3], MATROSKA));
    }
}
