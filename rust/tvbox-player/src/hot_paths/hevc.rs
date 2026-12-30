#[inline]
fn nal_length(data: &[u8], width: usize) -> usize {
    data[..width]
        .iter()
        .fold(0usize, |value, &byte| (value << 8) | byte as usize)
}

#[inline]
fn is_dolby_nal(header: u8) -> bool {
    matches!((header >> 1) & 0x3f, 62 | 63)
}

#[inline]
fn length_prefixed(data: &[u8], cursor: usize, width: usize) -> Option<(usize, bool)> {
    if data.len() - cursor < width {
        return None;
    }
    let length = nal_length(&data[cursor..], width);
    let payload = cursor + width;
    if length < 2 || length > data.len() - payload {
        return None;
    }
    Some((payload + length, is_dolby_nal(data[payload])))
}

#[inline]
fn start_code(data: &[u8], from: usize) -> Option<usize> {
    let len = data.len();
    let mut index = from;
    while index + 2 < len {
        let b2 = data[index + 2];
        if b2 > 1 {
            // Neither 0x00 0x00 0x01 nor 0x00 0x00 0x00 0x01 can cover index+2.
            index += 3;
            continue;
        }
        if data[index] == 0 && data[index + 1] == 0 {
            if b2 == 1 {
                return Some(index);
            }
            if index + 3 < len && data[index + 3] == 1 {
                return Some(index);
            }
        }
        index += 1;
    }
    None
}

#[inline]
fn start_code_width(data: &[u8], at: usize) -> usize {
    if at + 3 < data.len() && data[at + 2] == 0 && data[at + 3] == 1 {
        4
    } else {
        3
    }
}

fn annex_b(data: &[u8], cursor: usize) -> Option<(usize, bool)> {
    let payload = cursor + start_code_width(data, cursor);
    if payload + 2 > data.len() {
        return None;
    }
    let end = start_code(data, payload + 2).unwrap_or(data.len());
    Some((end, is_dolby_nal(data[payload])))
}

// Validate before writing so a failed length probe leaves the next framing probe intact.
// Keep only the span containing discarded units, without allocating a per-frame index.
fn filter_units(
    data: &mut [u8],
    next_unit: impl Fn(&[u8], usize) -> Option<(usize, bool)>,
) -> Option<(usize, u32)> {
    let mut first = data.len();
    let mut last_end = 0;
    let mut removed_bytes = 0;
    let mut removed = 0;
    let mut cursor = 0;
    while cursor < data.len() {
        let (end, discard) = next_unit(data, cursor)?;
        if discard {
            first = first.min(cursor);
            last_end = end;
            removed_bytes += end - cursor;
            removed += 1;
        }
        cursor = end;
    }
    if removed == 0 || removed_bytes == data.len() {
        return Some((data.len(), 0));
    }

    // Consecutive RPU/EL units need no rescan. A trailing block only shortens the buffer.
    if last_end - first > removed_bytes {
        let mut read = first;
        let mut write = first;
        while read < last_end {
            let (end, discard) = next_unit(data, read)?;
            if !discard {
                data.copy_within(read..end, write);
                write += end - read;
            }
            read = end;
        }
    }
    if last_end < data.len() {
        data.copy_within(last_end.., last_end - removed_bytes);
    }
    Some((data.len() - removed_bytes, removed))
}

pub fn filter(data: &mut [u8]) -> (usize, u32) {
    if data.len() < 5 {
        return (data.len(), 0);
    }
    if let Some(result) = filter_units(data, |bytes, at| length_prefixed(bytes, at, 4)) {
        return result;
    }
    if let Some(result) = filter_units(data, |bytes, at| length_prefixed(bytes, at, 2)) {
        return result;
    }
    // A start code inside a truncated length-prefixed sample is not an Annex-B boundary.
    if !data.starts_with(&[0, 0, 1]) && !data.starts_with(&[0, 0, 0, 1]) {
        return (data.len(), 0);
    }
    filter_units(data, annex_b).unwrap_or((data.len(), 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_mixed_annex_b_units() {
        let mut data = vec![
            0, 0, 1, 0x40, 1, 0, 0, 0, 1, 0x7c, 2, 3, 0, 0, 1, 0x7e, 3, 0, 0, 1, 0x42, 4,
        ];
        let result = filter(&mut data);
        assert_eq!(result, (10, 2));
        assert_eq!(&data[..10], &[0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 4]);
    }

    #[test]
    fn strips_length_prefixed_units() {
        let mut data = vec![
            0, 0, 0, 3, 0x40, 1, 2, 0, 0, 0, 4, 0x7c, 2, 3, 4, 0, 0, 0, 3, 0x42, 4, 5,
        ];
        assert_eq!(filter(&mut data), (14, 1));
        assert_eq!(
            &data[..14],
            &[0, 0, 0, 3, 0x40, 1, 2, 0, 0, 0, 3, 0x42, 4, 5]
        );
    }

    #[test]
    fn handles_every_placement_of_rpu_and_enhancement_units() {
        // Six NALs cover single, adjacent, separated, leading and trailing discards.
        for prefix in [&[0, 3][..], &[0, 0, 0, 3], &[0, 0, 1], &[0, 0, 0, 1]] {
            for mask in 0_u32..64 {
                let mut data = Vec::new();
                let mut expected = Vec::new();
                for index in 0..6 {
                    let discard = mask & (1 << index) != 0;
                    let header = if discard {
                        0x7c | (index & 1) * 2
                    } else {
                        0x40
                    };
                    let start = data.len();
                    data.extend_from_slice(prefix);
                    data.extend_from_slice(&[header, 1, index + 1]);
                    if !discard {
                        expected.extend_from_slice(&data[start..]);
                    }
                }
                if expected.is_empty() {
                    let original = data.clone();
                    assert_eq!(filter(&mut data), (original.len(), 0));
                    assert_eq!(data, original);
                } else {
                    assert_eq!(filter(&mut data), (expected.len(), mask.count_ones()));
                    assert_eq!(&data[..expected.len()], expected);
                }
            }
        }
    }

    #[test]
    fn malformed_input_is_unchanged() {
        let mut data = vec![0, 0, 1, 0x7c, 1, 0, 0, 1];
        let original = data.clone();
        assert_eq!(filter(&mut data), (original.len(), 0));
        assert_eq!(data, original);
    }
}
