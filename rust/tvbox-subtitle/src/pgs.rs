//! Bounded PGS RLE decoding and indexed SUP segment-stream scenes.
//!
//! Track rendering produces borrowed premultiplied RGBA bitmap DTOs. It keeps
//! at most two decoded frames and 8 MiB of decoded pixels across both frames.

#[path = "pgs_track.rs"]
mod track;
pub use track::*;

/// Maximum pixel count accepted in a single PGS object (matches Android bitmap bound).
pub const MAX_PGS_PIXELS: usize = 8 * 1024 * 1024;

#[inline]
pub fn premultiply_argb_to_rgba(color: u32) -> [u8; 4] {
    let alpha = color >> 24;
    if alpha == 0 {
        return [0, 0, 0, 0];
    }
    let r = (((color >> 16) & 0xff) * alpha + 127) / 255;
    let g = (((color >> 8) & 0xff) * alpha + 127) / 255;
    let b = ((color & 0xff) * alpha + 127) / 255;
    [r as u8, g as u8, b as u8, alpha as u8]
}

#[inline]
fn fill_rgba_run(row: &mut [u8], run: usize, rgba: [u8; 4]) {
    let total_bytes = run * 4;
    let slice = &mut row[..total_bytes];
    if rgba == [0, 0, 0, 0] {
        slice.fill(0);
        return;
    }
    for pixel in slice.chunks_exact_mut(4) {
        pixel.copy_from_slice(&rgba);
    }
}

/// Decode a PGS RLE bitmap into a premultiplied `RGBA_8888` buffer.
///
/// Returns `true` if and only if the RLE stream validly fills all `width * height`
/// pixels without overflowing a row, exceeding `MAX_PGS_PIXELS`, or truncating.
pub fn decode_pgs_rgba(
    input: &[u8],
    palette: &[u32; 256],
    output: &mut [u8],
    stride: usize,
    width: usize,
    height: usize,
) -> bool {
    decode_rgba_iter(
        input.iter().copied(),
        palette,
        output,
        stride,
        width,
        height,
    )
}

/// Fragment-aware decoder shared by SUP tracks; no concatenation buffer.
fn decode_rgba_iter<I: Iterator<Item = u8>>(
    input: I,
    palette: &[u32; 256],
    output: &mut [u8],
    stride: usize,
    width: usize,
    height: usize,
) -> bool {
    let Some(row_bytes) = width.checked_mul(4) else {
        return false;
    };
    let Some(required) = stride.checked_mul(height) else {
        return false;
    };
    if stride < row_bytes || output.len() < required {
        return false;
    }
    let mut premul = [[0u8; 4]; 256];
    for (dst, &src) in premul.iter_mut().zip(palette) {
        *dst = premultiply_argb_to_rgba(src);
    }
    walk_rle(input, width, height, |cursor, run, index| {
        let offset = cursor / width * stride + cursor % width * 4;
        let rgba = index.map(|i| premul[i as usize]).unwrap_or([0; 4]);
        fill_rgba_run(&mut output[offset..], run, rgba);
    })
}
fn walk_rle<I: Iterator<Item = u8>, F: FnMut(usize, usize, Option<u8>)>(
    mut input: I,
    width: usize,
    height: usize,
    mut fill: F,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let Some(pixels) = width.checked_mul(height) else {
        return false;
    };
    if pixels > MAX_PGS_PIXELS {
        return false;
    }
    let mut cursor = 0usize;
    let mut row_complete = false;
    while let Some(index) = input.next() {
        let (run, color, ended_line) = if index != 0 {
            (1, Some(index), false)
        } else {
            let Some(flags) = input.next() else {
                return false;
            };
            if flags == 0 {
                if row_complete {
                    row_complete = false;
                    continue;
                }
                if cursor == pixels {
                    return false;
                }
                (width - cursor % width, None, true)
            } else {
                let mut length = usize::from(flags & 0x3f);
                if flags & 0x40 != 0 {
                    let Some(low) = input.next() else {
                        return false;
                    };
                    length = (length << 8) | usize::from(low);
                }
                let color = if flags & 0x80 != 0 {
                    let Some(color) = input.next() else {
                        return false;
                    };
                    Some(color)
                } else {
                    None
                };
                if length == 0 {
                    return false;
                }
                (length, color, false)
            }
        };
        if cursor >= pixels || run > pixels - cursor || run > width - cursor % width {
            return false;
        }
        fill(cursor, run, color);
        cursor += run;
        row_complete = cursor % width == 0 && !ended_line;
    }
    cursor == pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_palette() -> [u32; 256] {
        let mut p = [0u32; 256];
        // Opaque red: ARGB = 0xFFFF0000
        p[1] = 0xFFFF_0000;
        // Half-alpha white: ARGB = 0x80FFFFFF -> premul RGB = (255*128+127)/255 = 128
        p[2] = 0x80FF_FFFF;
        // Fully transparent with non-zero RGB must become [0,0,0,0]
        p[3] = 0x0012_3456;
        p
    }

    #[test]
    fn decodes_literals_runs_long_runs_and_eol() {
        let palette = test_palette();
        // 4x3 image (stride 20 to test non-tight stride):
        // Row 0: pixel 1, 2x transparent (0x00, 0x02), pixel 2
        // Row 1: pixel 1, EOL (0x00, 0x00) -> pads 3 transparent
        // Row 2: 4x pixel 2 using 14-bit colored run (0x00, 0xC0, 0x04, 0x02)
        let rle = [
            1, 0x00, 0x02, 2, // row 0
            1, 0x00, 0x00, // row 1
            0x00, 0xC0, 0x04, 2, // row 2
        ];
        let stride = 20;
        let mut out = vec![0xAAu8; stride * 3];
        assert!(decode_pgs_rgba(&rle, &palette, &mut out, stride, 4, 3));

        // Row 0
        assert_eq!(&out[0..4], &[255, 0, 0, 255]);
        assert_eq!(&out[4..8], &[0, 0, 0, 0]);
        assert_eq!(&out[8..12], &[0, 0, 0, 0]);
        assert_eq!(&out[12..16], &[128, 128, 128, 128]);
        // Padding bytes untouched
        assert_eq!(&out[16..20], &[0xAA; 4]);

        // Row 1
        assert_eq!(&out[20..24], &[255, 0, 0, 255]);
        assert_eq!(&out[24..36], &[0; 12]);

        // Row 2
        for x in 0..4 {
            let off = 40 + x * 4;
            assert_eq!(&out[off..off + 4], &[128, 128, 128, 128]);
        }
    }

    #[test]
    fn rejects_row_overflow_truncated_stream_and_invalid_bounds() {
        let palette = test_palette();
        let mut out = vec![0u8; 4 * 4 * 2];
        // Row overflow: 5 transparent pixels on width 4
        assert!(!decode_pgs_rgba(
            &[0x00, 0x05],
            &palette,
            &mut out,
            16,
            4,
            2
        ));
        // Truncated escape
        assert!(!decode_pgs_rgba(&[0x00], &palette, &mut out, 16, 4, 2));
        // Zero-length run
        assert!(!decode_pgs_rgba(
            &[0x00, 0x40, 0x00],
            &palette,
            &mut out,
            16,
            4,
            2
        ));
        // Stride too small
        assert!(!decode_pgs_rgba(
            &[1, 1, 1, 1],
            &palette,
            &mut out,
            12,
            4,
            1
        ));
        // Zero dimensions
        assert!(!decode_pgs_rgba(&[], &palette, &mut out, 16, 0, 1));
    }

    #[test]
    fn premultiply_zero_alpha_clears_rgb() {
        assert_eq!(premultiply_argb_to_rgba(0x00FF_FFFF), [0, 0, 0, 0]);
        assert_eq!(
            premultiply_argb_to_rgba(0xFF10_2030),
            [0x10, 0x20, 0x30, 0xFF]
        );
    }
}
