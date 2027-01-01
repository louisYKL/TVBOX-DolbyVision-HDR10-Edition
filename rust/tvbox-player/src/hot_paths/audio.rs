const PCM8: i32 = 3;
const PCM16: i32 = 2;
const PCM24: i32 = 0x2000_0000;
const PCM32: i32 = 0x3000_0000;
const PCM_FLOAT: i32 = 4;

fn sample_bytes(encoding: i32) -> Option<usize> {
    match encoding {
        PCM8 => Some(1),
        PCM16 => Some(2),
        PCM24 => Some(3),
        PCM32 | PCM_FLOAT => Some(4),
        _ => None,
    }
}

#[inline]
fn read_sample(data: &[u8], encoding: i32) -> f64 {
    let required = sample_bytes(encoding).unwrap_or(0);
    if required == 0 || data.len() < required {
        return 0.0;
    }
    match encoding {
        PCM8 => ((data[0] as i32 - 128) * 256) as f64,
        PCM16 => i16::from_le_bytes([data[0], data[1]]) as f64,
        // The Java/ExoPlayer PCM24 path takes the high 16 bits of the signed 24-bit sample.
        PCM24 => i16::from_le_bytes([data[1], data[2]]) as f64,
        PCM32 => (i32::from_le_bytes([data[0], data[1], data[2], data[3]]) >> 16) as f64,
        PCM_FLOAT => {
            let value = f32::from_le_bytes([data[0], data[1], data[2], data[3]]);
            if value.is_nan() {
                0.0
            } else if value >= 1.0 {
                i16::MAX as f64
            } else if value <= -1.0 {
                i16::MIN as f64
            } else {
                // Match Math.round(float): scale in f32, then round before mixing.
                (f64::from(value * 32767.0_f32) + 0.5).floor()
            }
        }
        _ => 0.0,
    }
}

#[inline]
fn clamp_sample(value: f64) -> i16 {
    if value >= i16::MAX as f64 {
        i16::MAX
    } else if value <= i16::MIN as f64 {
        i16::MIN
    } else {
        (value + 0.5).floor() as i16
    }
}

pub fn downmix(input: &[u8], output: &mut [u8], channels: i32, encoding: i32, frames: i32) -> bool {
    let Some(bytes_per_sample) = sample_bytes(encoding) else {
        return false;
    };
    if channels <= 0 || frames <= 0 {
        return false;
    }
    let channels = channels as usize;
    let frames = frames as usize;
    let input_frame_bytes = match channels.checked_mul(bytes_per_sample) {
        Some(value) => value,
        None => return false,
    };
    let required_input = match frames.checked_mul(input_frame_bytes) {
        Some(value) => value,
        None => return false,
    };
    let required_output = match frames.checked_mul(4) {
        Some(value) => value,
        None => return false,
    };
    if required_input > input.len() || required_output > output.len() {
        return false;
    }

    for frame in 0..frames {
        let source = &input[frame * input_frame_bytes..(frame + 1) * input_frame_bytes];
        let left = read_sample(&source[..bytes_per_sample], encoding);
        let right = if channels == 1 {
            left
        } else {
            read_sample(&source[bytes_per_sample..2 * bytes_per_sample], encoding)
        };
        let mut left = left;
        let mut right = right;
        if channels > 2 {
            let center = read_sample(
                &source[2 * bytes_per_sample..3 * bytes_per_sample],
                encoding,
            ) * 0.70710678;
            left += center;
            right += center;
        }
        if channels > 3 {
            let lfe = read_sample(
                &source[3 * bytes_per_sample..4 * bytes_per_sample],
                encoding,
            ) * 0.25;
            left += lfe;
            right += lfe;
        }
        if channels > 4 {
            left += read_sample(
                &source[4 * bytes_per_sample..5 * bytes_per_sample],
                encoding,
            ) * 0.5;
        }
        if channels > 5 {
            right += read_sample(
                &source[5 * bytes_per_sample..6 * bytes_per_sample],
                encoding,
            ) * 0.5;
        }
        if channels > 6 {
            left += read_sample(
                &source[6 * bytes_per_sample..7 * bytes_per_sample],
                encoding,
            ) * 0.5;
        }
        if channels > 7 {
            right += read_sample(
                &source[7 * bytes_per_sample..8 * bytes_per_sample],
                encoding,
            ) * 0.5;
        }
        for channel in 8..channels {
            let value = read_sample(
                &source[channel * bytes_per_sample..(channel + 1) * bytes_per_sample],
                encoding,
            ) * 0.35;
            if channel & 1 == 0 {
                left += value;
            } else {
                right += value;
            }
        }
        let destination = &mut output[frame * 4..frame * 4 + 4];
        destination[..2].copy_from_slice(&clamp_sample(left).to_le_bytes());
        destination[2..].copy_from_slice(&clamp_sample(right).to_le_bytes());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(value: f64) -> i16 {
        if value >= 32767.0 {
            32767
        } else if value <= -32768.0 {
            -32768
        } else {
            (value + 0.5).floor() as i16
        }
    }

    #[test]
    fn pcm16_six_channel_matches_matrix() {
        let input: [i16; 6] = [1000, -2000, 3000, 4000, -5000, 6000];
        let mut bytes = Vec::new();
        for sample in input {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let mut output = [0u8; 4];
        assert!(downmix(&bytes, &mut output, 6, PCM16, 1));
        let left = 1000.0 + 3000.0 * 0.70710678 + 4000.0 * 0.25 - 5000.0 * 0.5;
        let right = -2000.0 + 3000.0 * 0.70710678 + 4000.0 * 0.25 + 6000.0 * 0.5;
        assert_eq!(
            i16::from_le_bytes(output[..2].try_into().unwrap()),
            reference(left)
        );
        assert_eq!(
            i16::from_le_bytes(output[2..].try_into().unwrap()),
            reference(right)
        );
    }

    #[test]
    fn invalid_bounds_do_not_write() {
        let mut output = [0xa5u8; 4];
        assert!(!downmix(&[0; 2], &mut output, 2, PCM16, 2));
        assert_eq!(output, [0xa5; 4]);
    }

    #[test]
    fn float_rounds_each_sample_before_stereo_mix() {
        for channels in [1, 2, 6, 8] {
            let mut input = vec![0; channels * 4];
            let mut output = [0xff; 4];
            assert!(downmix(&input, &mut output, channels as i32, PCM_FLOAT, 1));
            assert_eq!(output, [0; 4], "silence with {channels} channels");
            input[..4].copy_from_slice(&(-0.5_f32).to_le_bytes());
            if channels > 2 {
                input[8..12].copy_from_slice(&(1.4_f32 / 32767.0).to_le_bytes());
            }
            assert!(downmix(&input, &mut output, channels as i32, PCM_FLOAT, 1));
            let center = i16::from(channels > 2);
            assert_eq!(i16::from_le_bytes([output[0], output[1]]), -16383 + center);
            assert_eq!(
                i16::from_le_bytes([output[2], output[3]]),
                if channels == 1 { -16383 } else { center }
            );
        }
    }

    #[test]
    fn float_half_steps_match_java_fallback() {
        // The product is exactly 0.5 in f32 but slightly below it if scaled in f64.
        let half = 0.5_f32 / 32767.0;
        let samples = [
            half.next_down(),
            (-half).next_up(),
            half,
            -half,
            half.next_up(),
            (-half).next_down(),
            0.5,
            -0.5,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ];
        let input: Vec<_> = samples.into_iter().flat_map(f32::to_le_bytes).collect();
        let expected = [0_i16, 0, 1, 0, 1, -1, 16384, -16383, 32767, -32768];
        let mut output = [0; 20];
        assert!(downmix(&input, &mut output, 2, PCM_FLOAT, 5));
        for (pair, value) in output.chunks_exact(2).zip(expected) {
            assert_eq!(pair, value.to_le_bytes());
        }
    }

    #[test]
    fn float_nan_and_saturation_are_stable() {
        let mut input = Vec::new();
        input.extend_from_slice(&f32::NAN.to_le_bytes());
        input.extend_from_slice(&2.0f32.to_le_bytes());
        let mut output = [0u8; 4];
        assert!(downmix(&input, &mut output, 2, PCM_FLOAT, 1));
        assert_eq!(i16::from_le_bytes(output[..2].try_into().unwrap()), 0);
        assert_eq!(i16::from_le_bytes(output[2..].try_into().unwrap()), 32767);
    }
}
