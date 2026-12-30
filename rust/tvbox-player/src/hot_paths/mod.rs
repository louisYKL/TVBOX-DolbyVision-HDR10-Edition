#![deny(unsafe_op_in_unsafe_fn)]

mod audio;
mod hevc;
mod markers;

use std::slice;

#[no_mangle]
pub extern "C" fn tvbox_rust_scan(data: *const u8, length: usize) -> u64 {
    if data.is_null() || length == 0 {
        return ((0u64) << 32) | u32::MAX as u64;
    }
    // SAFETY: JNI validates the direct/array buffer and its length before this entry point.
    let bytes = unsafe { slice::from_raw_parts(data, length) };
    markers::scan(bytes).pack()
}

#[no_mangle]
pub extern "C" fn tvbox_rust_contains(data: *const u8, length: usize, marker: u32) -> bool {
    if data.is_null() || length == 0 {
        return false;
    }
    // SAFETY: JNI validates the direct/array buffer and its length before this entry point.
    let bytes = unsafe { slice::from_raw_parts(data, length) };
    markers::contains(bytes, marker)
}

#[no_mangle]
pub extern "C" fn tvbox_rust_filter_hevc(data: *mut u8, length: usize) -> u64 {
    if data.is_null() || length == 0 {
        return length as u64;
    }
    // SAFETY: JNI validates that the direct buffer contains `length` writable bytes.
    let bytes = unsafe { slice::from_raw_parts_mut(data, length) };
    let (output, removed) = hevc::filter(bytes);
    ((removed as u64) << 32) | output as u64
}

#[no_mangle]
pub extern "C" fn tvbox_rust_downmix(
    input: *const u8,
    input_length: usize,
    output: *mut u8,
    output_length: usize,
    channels: i32,
    encoding: i32,
    frames: i32,
) -> bool {
    if input.is_null() || output.is_null() || input_length == 0 || output_length == 0 {
        return false;
    }
    // DirectByteBuffer slices can share storage even if they are distinct Java objects.
    // Reject aliases before constructing either Rust reference.
    if input_length > isize::MAX as usize
        || output_length > isize::MAX as usize
        || ((input as usize) < (output as usize).saturating_add(output_length)
            && (output as usize) < (input as usize).saturating_add(input_length))
    {
        return false;
    }
    // SAFETY: JNI validates both direct buffers and their bounded lengths.
    let source = unsafe { slice::from_raw_parts(input, input_length) };
    // SAFETY: JNI validates both direct buffers and their bounded lengths.
    let target = unsafe { slice::from_raw_parts_mut(output, output_length) };
    audio::downmix(source, target, channels, encoding, frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_pcm_views_are_rejected_before_writing() {
        let mut data = [0xa5; 8];
        let p = data.as_mut_ptr();
        for (src, dst) in [(0, 0), (0, 2), (2, 0)] {
            assert!(!tvbox_rust_downmix(
                p.wrapping_add(src),
                4,
                p.wrapping_add(dst),
                4,
                2,
                2,
                1
            ));
            assert_eq!(data, [0xa5; 8]);
        }
        assert!(tvbox_rust_downmix(p, 4, p.wrapping_add(4), 4, 2, 2, 1));
    }

    #[test]
    fn null_ffi_inputs_are_safe() {
        assert_eq!(tvbox_rust_scan(std::ptr::null(), 0), u32::MAX as u64);
        assert!(!tvbox_rust_contains(std::ptr::null(), 1, 1));
        assert_eq!(tvbox_rust_filter_hevc(std::ptr::null_mut(), 12), 12);
        assert!(!tvbox_rust_downmix(
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            2,
            2,
            1
        ));
    }
}
