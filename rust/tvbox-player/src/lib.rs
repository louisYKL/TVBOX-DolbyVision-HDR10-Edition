#![deny(unsafe_op_in_unsafe_fn)]

// Keep the existing C ABI and its regression tests during the JNI transition.
pub mod aspect;
pub mod codec;
pub mod extractor;
pub mod ffmpeg_demux;
mod hot_paths;
pub mod http_source;
pub mod native_audio;
pub mod ndk_media;
pub mod output;
pub mod pipeline;
pub mod range_cache;
pub mod session;

use tvbox_media::hdr::{Color, HdrEvidence};

/// # Safety
/// JNI supplies two fixed-size static descriptors, and `plus_len` readable bytes
/// of dynamic metadata. The stack buffers are borrowed only during this call.
#[no_mangle]
pub unsafe extern "C" fn tvbox_hdr_decide(
    generation: u64,
    track: u32,
    input_transfer: i32,
    output_transfer: i32,
    native_dv: i32,
    input: *const u8,
    output: *const u8,
    plus: *const u8,
    plus_len: usize,
) -> u32 {
    if input.is_null() || output.is_null() || plus.is_null() || plus_len > 4096 {
        return 0;
    }
    let input = Color {
        transfer: input_transfer,
        static_info: unsafe { std::slice::from_raw_parts(input, 25) },
        plus: &[],
    };
    let output = Color {
        transfer: output_transfer,
        static_info: unsafe { std::slice::from_raw_parts(output, 25) },
        plus: unsafe { std::slice::from_raw_parts(plus, plus_len) },
    };
    let evidence = HdrEvidence {
        playback_generation: generation,
        track,
        input,
        output: Some(output),
        native_dv: (native_dv != 0).then_some(((native_dv >> 8) as u8, native_dv as u8)),
        sei: None,
    };
    evidence.decide().packed()
}
