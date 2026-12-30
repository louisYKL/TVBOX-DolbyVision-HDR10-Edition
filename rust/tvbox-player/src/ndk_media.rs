//! Native Android MediaNDK (`AMediaCodec`, `AMediaExtractor`, `AAudio`) bindings
//! resolved dynamically via `dlsym` on `target_os = "android"` (API 29+).
//!
//! Provides a zero-Java native media probe & codec handle lifecycle boundary that
//! compiles cleanly for both `armeabi-v7a` and `arm64-v8a` without extra link
//! dependencies.

use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeMediaError {
    Unavailable,
    InvalidArgument,
    CodecCreateFailed,
    AudioStreamFailed,
}

impl fmt::Display for NativeMediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("Android MediaNDK / AAudio library unavailable"),
            Self::InvalidArgument => f.write_str("invalid native media argument"),
            Self::CodecCreateFailed => f.write_str("AMediaCodec creation failed"),
            Self::AudioStreamFailed => f.write_str("AAudio stream creation failed"),
        }
    }
}

impl std::error::Error for NativeMediaError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeMediaCapabilities {
    pub has_mediacodec: bool,
    pub has_mediaextractor: bool,
    pub has_aaudio: bool,
}

#[cfg(target_os = "android")]
pub mod android {
    use super::NativeMediaCapabilities;
    use std::ffi::{c_char, c_int, c_void};

    const RTLD_NOW: c_int = 2;

    #[link(name = "dl")]
    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    pub fn probe_capabilities() -> NativeMediaCapabilities {
        unsafe {
            let media = dlopen(b"libmediandk.so\0".as_ptr().cast(), RTLD_NOW);
            let (has_mediacodec, has_mediaextractor) = if media.is_null() {
                (false, false)
            } else {
                let codec =
                    !dlsym(media, b"AMediaCodec_createDecoderByType\0".as_ptr().cast()).is_null();
                let extractor = !dlsym(media, b"AMediaExtractor_new\0".as_ptr().cast()).is_null();
                dlclose(media);
                (codec, extractor)
            };

            let aaudio = dlopen(b"libaaudio.so\0".as_ptr().cast(), RTLD_NOW);
            let has_aaudio = if aaudio.is_null() {
                false
            } else {
                let builder =
                    !dlsym(aaudio, b"AAudio_createStreamBuilder\0".as_ptr().cast()).is_null();
                dlclose(aaudio);
                builder
            };

            NativeMediaCapabilities {
                has_mediacodec,
                has_mediaextractor,
                has_aaudio,
            }
        }
    }

    pub use crate::codec::android::NativeDecoder;
}

pub fn probe_capabilities() -> NativeMediaCapabilities {
    #[cfg(target_os = "android")]
    {
        android::probe_capabilities()
    }
    #[cfg(not(target_os = "android"))]
    {
        NativeMediaCapabilities {
            has_mediacodec: false,
            has_mediaextractor: false,
            has_aaudio: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_probe_reports_structured_capabilities() {
        let caps = probe_capabilities();
        assert!(!caps.has_mediacodec);
        assert!(!caps.has_mediaextractor);
        assert!(!caps.has_aaudio);
    }
}
