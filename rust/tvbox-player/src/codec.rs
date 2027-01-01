//! MediaCodec synchronous NDK ownership (Android API 29+).
//!
//! Real configure/start/queue/dequeue/flush/stop operations, not a mock codec.
//! Output leases borrow the decoder so an index cannot survive a flush or stop.
//! This backend is not yet the application's default ExoPlayer replacement.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecState {
    Created,
    Configured,
    Started,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecError {
    InvalidState,
    InvalidArgument,
    CreateFailed,
    Media(i32),
    InputTooLarge,
    InvalidOutput,
}

/// Bounded FFmpeg/container extradata translated to Android codec CSD. The
/// framing width applies only to length-prefixed AVC/HEVC samples.
#[derive(Debug, Default)]
pub struct CodecInitialization {
    pub csd: Vec<Vec<u8>>,
    pub nal_length_bytes: Option<u8>,
}
impl CodecInitialization {
    pub fn parse(mime: &str, extra: &[u8]) -> Result<Self, CodecError> {
        if extra.len() > 1024 * 1024 {
            return Err(CodecError::InvalidArgument);
        }
        let mut result = Self::default();
        if extra.is_empty() {
            if matches!(mime, "audio/mp4a-latm" | "audio/opus" | "audio/vorbis") {
                return Err(CodecError::InvalidArgument);
            }
            return Ok(result);
        }
        let mut at;
        let u16_at = |data: &[u8], at: &mut usize| -> Result<usize, CodecError> {
            let pair = data.get(*at..*at + 2).ok_or(CodecError::InvalidArgument)?;
            *at += 2;
            Ok(u16::from_be_bytes([pair[0], pair[1]]) as usize)
        };
        let nal = |data: &[u8], at: &mut usize, target: &mut Vec<u8>| -> Result<(), CodecError> {
            let len = u16_at(data, at)?;
            if len == 0 {
                return Err(CodecError::InvalidArgument);
            }
            let bytes = data
                .get(*at..*at + len)
                .ok_or(CodecError::InvalidArgument)?;
            target.extend_from_slice(&[0, 0, 0, 1]);
            target.extend_from_slice(bytes);
            *at += len;
            Ok(())
        };
        let annex = extra.starts_with(&[0, 0, 1]) || extra.starts_with(&[0, 0, 0, 1]);
        match mime {
            "video/avc" if !annex => {
                if extra.len() < 7
                    || extra[0] != 1
                    || extra[4] & 0xfc != 0xfc
                    || extra[5] & 0xe0 != 0xe0
                {
                    return Err(CodecError::InvalidArgument);
                }
                let width = (extra[4] & 3) + 1;
                if width == 3 {
                    return Err(CodecError::InvalidArgument);
                }
                result.nal_length_bytes = Some(width);
                at = 6;
                let mut sps = Vec::new();
                let mut pps = Vec::new();
                for _ in 0..extra[5] & 31 {
                    nal(extra, &mut at, &mut sps)?;
                }
                let count = *extra.get(at).ok_or(CodecError::InvalidArgument)?;
                at += 1;
                for _ in 0..count {
                    nal(extra, &mut at, &mut pps)?;
                }
                if sps.is_empty() || pps.is_empty() {
                    return Err(CodecError::InvalidArgument);
                }
                result.csd = vec![sps, pps];
            }
            "video/hevc" | "video/dolby-vision" if !annex => {
                if extra.len() < 23 || extra[0] != 1 {
                    return Err(CodecError::InvalidArgument);
                }
                let width = (extra[21] & 3) + 1;
                if width == 3 {
                    return Err(CodecError::InvalidArgument);
                }
                result.nal_length_bytes = Some(width);
                at = 23;
                let mut csd = Vec::new();
                let mut parameter_sets = 0_u8;
                for _ in 0..extra[22] {
                    let kind = *extra.get(at).ok_or(CodecError::InvalidArgument)? & 63;
                    if kind == 0 {
                        return Err(CodecError::InvalidArgument);
                    }
                    at += 1;
                    let count = u16_at(extra, &mut at)?;
                    if matches!(kind, 32..=34) && count != 0 {
                        parameter_sets |= 1 << (kind - 32);
                    }
                    for _ in 0..count {
                        nal(extra, &mut at, &mut csd)?;
                    }
                }
                if at != extra.len() || parameter_sets != 7 {
                    return Err(CodecError::InvalidArgument);
                }
                result.csd.push(csd);
            }
            "video/avc" if annex => {
                let mut sps = Vec::new();
                let mut pps = Vec::new();
                let mut cursor = 0;
                while cursor < extra.len() {
                    let width = if extra[cursor..].starts_with(&[0, 0, 0, 1]) {
                        4
                    } else if extra[cursor..].starts_with(&[0, 0, 1]) {
                        3
                    } else {
                        return Err(CodecError::InvalidArgument);
                    };
                    let start = cursor + width;
                    let header = *extra.get(start).ok_or(CodecError::InvalidArgument)?;
                    let end = (start + 1..extra.len())
                        .find(|&i| {
                            extra[i..].starts_with(&[0, 0, 1])
                                || extra[i..].starts_with(&[0, 0, 0, 1])
                        })
                        .unwrap_or(extra.len());
                    let target = match header & 31 {
                        7 => &mut sps,
                        8 => &mut pps,
                        _ => {
                            cursor = end;
                            continue;
                        }
                    };
                    target.extend_from_slice(&[0, 0, 0, 1]);
                    target.extend_from_slice(&extra[start..end]);
                    cursor = end;
                }
                if sps.is_empty() || pps.is_empty() {
                    return Err(CodecError::InvalidArgument);
                }
                result.csd = vec![sps, pps];
            }
            "audio/opus" => {
                if extra.len() < 19 || !extra.starts_with(b"OpusHead") {
                    return Err(CodecError::InvalidArgument);
                }
                let delay =
                    u16::from_le_bytes([extra[10], extra[11]]) as u64 * 1_000_000_000 / 48_000;
                result.csd = vec![
                    extra.to_vec(),
                    delay.to_le_bytes().to_vec(),
                    80_000_000_u64.to_le_bytes().to_vec(),
                ];
            }
            "audio/vorbis" => {
                if extra[0] != 2 {
                    return Err(CodecError::InvalidArgument);
                }
                at = 1;
                let mut lengths = [0_usize; 2];
                for len in &mut lengths {
                    loop {
                        let b = *extra.get(at).ok_or(CodecError::InvalidArgument)?;
                        at += 1;
                        *len += b as usize;
                        if b != 255 {
                            break;
                        }
                    }
                }
                let first = extra
                    .get(at..at + lengths[0])
                    .ok_or(CodecError::InvalidArgument)?;
                at += lengths[0] + lengths[1];
                let last = extra.get(at..).ok_or(CodecError::InvalidArgument)?;
                if !first.starts_with(b"\x01vorbis") || !last.starts_with(b"\x05vorbis") {
                    return Err(CodecError::InvalidArgument);
                }
                result.csd = vec![first.to_vec(), last.to_vec()];
            }
            "audio/flac" if extra.len() == 34 => {
                let mut csd = b"fLaC\x80\0\0\x22".to_vec();
                csd.extend_from_slice(extra);
                result.csd.push(csd);
            }
            _ => result.csd.push(extra.to_vec()),
        }
        if result.csd.iter().map(Vec::len).sum::<usize>() > 1024 * 1024 {
            return Err(CodecError::InvalidArgument);
        }
        Ok(result)
    }
    /// Reframe a sample in its existing slot; expansion must fit that byte
    /// budget. Validation precedes all writes. Annex-B inputs are unchanged.
    pub fn annex_b(storage: &mut [u8], len: usize, width: Option<u8>) -> Result<usize, CodecError> {
        if len > storage.len() {
            return Err(CodecError::InputTooLarge);
        }
        let annex =
            storage[..len].starts_with(&[0, 0, 1]) || storage[..len].starts_with(&[0, 0, 0, 1]);
        let Some(width) = width else { return Ok(len) };
        let width = width as usize;
        if !matches!(width, 1 | 2 | 4) {
            return Err(CodecError::InvalidArgument);
        }
        let read_len = |data: &[u8], at: usize| -> Result<usize, CodecError> {
            Ok(data
                .get(at..at + width)
                .ok_or(CodecError::InvalidArgument)?
                .iter()
                .fold(0_usize, |v, b| (v << 8) | *b as usize))
        };
        let count = match (|| -> Result<usize, CodecError> {
            let mut at = 0;
            let mut count = 0_usize;
            while at < len {
                let n = read_len(&storage[..len], at)?;
                if n == 0 || n > len.saturating_sub(at + width) {
                    return Err(CodecError::InvalidArgument);
                }
                at += width + n;
                count += 1;
            }
            Ok(count)
        })() {
            Ok(count) => count,
            Err(_) if annex => return Ok(len),
            Err(error) => return Err(error),
        };
        let delta = count
            .checked_mul(4 - width)
            .ok_or(CodecError::InputTooLarge)?;
        let total = len
            .checked_add(delta)
            .filter(|n| *n <= storage.len())
            .ok_or(CodecError::InputTooLarge)?;
        storage.copy_within(0..len, delta);
        let mut read = delta;
        let mut write = 0;
        while read < total {
            let n = read_len(&storage[..total], read)?;
            read += width;
            storage[write..write + 4].copy_from_slice(&[0, 0, 0, 1]);
            write += 4;
            storage.copy_within(read..read + n, write);
            read += n;
            write += n;
        }
        Ok(total)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct BufferInfo {
    pub offset: i32,
    pub size: i32,
    pub presentation_time_us: i64,
    pub flags: u32,
}

impl BufferInfo {
    pub fn byte_range(self, capacity: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(self.offset).ok()?;
        let size = usize::try_from(self.size).ok()?;
        let end = start.checked_add(size)?;
        (end <= capacity).then_some(start..end)
    }
}

#[cfg(target_os = "android")]
pub mod android {
    use super::{BufferInfo, CodecError, CodecState};
    use std::cell::Cell;
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::marker::PhantomData;
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    #[link(name = "mediandk")]
    extern "C" {
        fn AMediaFormat_new() -> *mut c_void;
        fn AMediaFormat_delete(format: *mut c_void) -> i32;
        fn AMediaFormat_setString(format: *mut c_void, key: *const c_char, value: *const c_char);
        fn AMediaFormat_setInt32(format: *mut c_void, key: *const c_char, value: i32);
        fn AMediaFormat_setBuffer(
            format: *mut c_void,
            key: *const c_char,
            data: *const c_void,
            size: usize,
        );
        fn AMediaFormat_getInt32(format: *mut c_void, key: *const c_char, value: *mut i32) -> bool;
        fn AMediaFormat_getInt64(format: *mut c_void, key: *const c_char, value: *mut i64) -> bool;
        fn AMediaFormat_getBuffer(
            format: *mut c_void,
            key: *const c_char,
            data: *mut *mut c_void,
            size: *mut usize,
        ) -> bool;
        fn AMediaFormat_getString(
            format: *mut c_void,
            key: *const c_char,
            value: *mut *const c_char,
        ) -> bool;
        fn AMediaCodec_createDecoderByType(mime: *const c_char) -> *mut c_void;
        fn AMediaCodec_delete(codec: *mut c_void) -> i32;
        fn AMediaCodec_configure(
            codec: *mut c_void,
            format: *const c_void,
            surface: *mut c_void,
            crypto: *mut c_void,
            flags: u32,
        ) -> i32;
        fn AMediaCodec_start(codec: *mut c_void) -> i32;
        fn AMediaCodec_stop(codec: *mut c_void) -> i32;
        fn AMediaCodec_flush(codec: *mut c_void) -> i32;
        fn AMediaCodec_dequeueInputBuffer(codec: *mut c_void, timeout_us: i64) -> isize;
        fn AMediaCodec_getInputBuffer(
            codec: *mut c_void,
            index: usize,
            size: *mut usize,
        ) -> *mut u8;
        // NDK _off_t_compat is pointer-sized (32-bit on ARMv7, 64-bit on ARM64).
        fn AMediaCodec_queueInputBuffer(
            codec: *mut c_void,
            index: usize,
            offset: isize,
            size: usize,
            time: u64,
            flags: u32,
        ) -> i32;
        fn AMediaCodec_dequeueOutputBuffer(
            codec: *mut c_void,
            info: *mut BufferInfo,
            timeout_us: i64,
        ) -> isize;
        fn AMediaCodec_getOutputBuffer(
            codec: *mut c_void,
            index: usize,
            size: *mut usize,
        ) -> *mut u8;
        fn AMediaCodec_getOutputFormat(codec: *mut c_void) -> *mut c_void;
        fn AMediaCodec_releaseOutputBuffer(codec: *mut c_void, index: usize, render: bool) -> i32;
    }
    #[link(name = "dl")]
    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    #[link(name = "nativewindow")]
    extern "C" {
        fn ANativeWindow_acquire(window: *mut c_void);
        fn ANativeWindow_release(window: *mut c_void);
    }

    fn status(code: i32) -> Result<(), CodecError> {
        if code == 0 {
            Ok(())
        } else {
            Err(CodecError::Media(code))
        }
    }
    fn cstring(value: &str) -> Result<CString, CodecError> {
        CString::new(value).map_err(|_| CodecError::InvalidArgument)
    }

    type SetVideoScalingMode = unsafe extern "C" fn(*mut c_void, u32) -> i32;

    /// `AMediaCodec_setVideoScalingMode` is absent from some vendor
    /// `libmediandk.so` builds even when the rest of the MediaCodec API is
    /// present. Resolve it at runtime so the loader can still start the app
    /// and the decoder can keep its platform default scaling policy.
    fn set_video_scaling_mode_symbol() -> Option<SetVideoScalingMode> {
        static SYMBOL: OnceLock<Option<SetVideoScalingMode>> = OnceLock::new();
        *SYMBOL.get_or_init(|| unsafe {
            const RTLD_NOW: c_int = 2;
            let library = dlopen(b"libmediandk.so\0".as_ptr().cast(), RTLD_NOW);
            if library.is_null() {
                return None;
            }
            let symbol = dlsym(
                library,
                b"AMediaCodec_setVideoScalingMode\0".as_ptr().cast(),
            );
            // Keep the library handle open for the lifetime of the process so
            // a resolved function pointer can never outlive its DSO.
            NonNull::new(symbol).map(|symbol| {
                std::mem::transmute::<*mut c_void, SetVideoScalingMode>(symbol.as_ptr())
            })
        })
    }

    pub struct NativeFormat {
        handle: NonNull<c_void>,
        _not_sync: PhantomData<Cell<()>>,
    }
    // Format ownership can move to a decode thread, but cannot be shared concurrently.
    unsafe impl Send for NativeFormat {}
    impl NativeFormat {
        pub fn new() -> Result<Self, CodecError> {
            Self::from_owned(unsafe { AMediaFormat_new() })
        }
        pub(crate) fn from_owned(handle: *mut c_void) -> Result<Self, CodecError> {
            Ok(Self {
                handle: NonNull::new(handle).ok_or(CodecError::CreateFailed)?,
                _not_sync: PhantomData,
            })
        }
        pub fn set_string(&mut self, key: &str, value: &str) -> Result<(), CodecError> {
            let (key, value) = (cstring(key)?, cstring(value)?);
            unsafe { AMediaFormat_setString(self.handle.as_ptr(), key.as_ptr(), value.as_ptr()) };
            Ok(())
        }
        pub fn set_i32(&mut self, key: &str, value: i32) -> Result<(), CodecError> {
            let key = cstring(key)?;
            unsafe { AMediaFormat_setInt32(self.handle.as_ptr(), key.as_ptr(), value) };
            Ok(())
        }
        pub fn set_buffer(&mut self, key: &str, value: &[u8]) -> Result<(), CodecError> {
            let key = cstring(key)?;
            unsafe {
                AMediaFormat_setBuffer(
                    self.handle.as_ptr(),
                    key.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                )
            };
            Ok(())
        }
        pub fn set_codec_initialization(
            &mut self,
            mime: &str,
            extra: &[u8],
        ) -> Result<Option<u8>, CodecError> {
            let initialization = super::CodecInitialization::parse(mime, extra)?;
            for (index, bytes) in initialization.csd.iter().enumerate() {
                self.set_buffer(&format!("csd-{index}"), bytes)?;
            }
            Ok(initialization.nal_length_bytes)
        }
        /// Copy bounded codec metadata; caller supplies 25 for static HDR and
        /// 4096 for HDR10+ payloads. Never expose an NDK-owned buffer past a call.
        pub fn get_buffer(&self, key: &str, limit: usize) -> Result<Option<Vec<u8>>, CodecError> {
            if limit > 1024 * 1024 {
                return Err(CodecError::InvalidArgument);
            }
            let key = cstring(key)?;
            let mut data = std::ptr::null_mut();
            let mut size = 0;
            if !unsafe {
                AMediaFormat_getBuffer(self.handle.as_ptr(), key.as_ptr(), &mut data, &mut size)
            } {
                return Ok(None);
            }
            if size == 0 {
                return Ok(Some(Vec::new()));
            }
            if data.is_null() || size > limit {
                return Err(CodecError::InvalidOutput);
            }
            Ok(Some(
                unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) }.to_vec(),
            ))
        }

        pub fn get_i32(&self, key: &str) -> Result<Option<i32>, CodecError> {
            let key = cstring(key)?;
            let mut value = 0;
            Ok(
                unsafe { AMediaFormat_getInt32(self.handle.as_ptr(), key.as_ptr(), &mut value) }
                    .then_some(value),
            )
        }
        pub fn get_i64(&self, key: &str) -> Result<Option<i64>, CodecError> {
            let key = cstring(key)?;
            let mut value = 0;
            Ok(
                unsafe { AMediaFormat_getInt64(self.handle.as_ptr(), key.as_ptr(), &mut value) }
                    .then_some(value),
            )
        }
        pub fn get_string(&self, key: &str) -> Result<Option<String>, CodecError> {
            let key = cstring(key)?;
            let mut value = std::ptr::null();
            if !unsafe { AMediaFormat_getString(self.handle.as_ptr(), key.as_ptr(), &mut value) }
                || value.is_null()
            {
                return Ok(None);
            }
            Ok(Some(
                unsafe { CStr::from_ptr(value) }
                    .to_string_lossy()
                    .into_owned(),
            ))
        }
    }
    impl Drop for NativeFormat {
        fn drop(&mut self) {
            unsafe { AMediaFormat_delete(self.handle.as_ptr()) };
        }
    }

    struct WindowReference(NonNull<c_void>);
    unsafe impl Send for WindowReference {}
    impl Drop for WindowReference {
        fn drop(&mut self) {
            unsafe { ANativeWindow_release(self.0.as_ptr()) };
        }
    }

    pub struct NativeDecoder {
        handle: NonNull<c_void>,
        state: CodecState,
        surface: Option<WindowReference>,
        _not_sync: PhantomData<Cell<()>>,
    }
    // Synchronous codec mode only: no callback can retain a reference after transfer.
    unsafe impl Send for NativeDecoder {}
    impl NativeDecoder {
        pub fn create_by_mime(mime: &str) -> Result<Self, CodecError> {
            let mime = cstring(mime)?;
            let handle = NonNull::new(unsafe { AMediaCodec_createDecoderByType(mime.as_ptr()) })
                .ok_or(CodecError::CreateFailed)?;
            Ok(Self {
                handle,
                state: CodecState::Created,
                surface: None,
                _not_sync: PhantomData,
            })
        }
        pub fn raw(&self) -> *mut c_void {
            self.handle.as_ptr()
        }
        pub fn state(&self) -> CodecState {
            self.state
        }
        pub fn configure_audio(&mut self, format: &NativeFormat) -> Result<(), CodecError> {
            unsafe { self.configure(format, std::ptr::null_mut()) }
        }
        /// # Safety
        /// `surface` is null for byte output or a live ANativeWindow for video.
        /// Rust retains a window reference until the codec is stopped/deleted.
        pub unsafe fn configure(
            &mut self,
            format: &NativeFormat,
            surface: *mut c_void,
        ) -> Result<(), CodecError> {
            if self.state != CodecState::Created {
                return Err(CodecError::InvalidState);
            }
            let reference = NonNull::new(surface).map(|window| {
                unsafe { ANativeWindow_acquire(window.as_ptr()) };
                WindowReference(window)
            });
            status(unsafe {
                AMediaCodec_configure(
                    self.handle.as_ptr(),
                    format.handle.as_ptr(),
                    surface,
                    std::ptr::null_mut(),
                    0,
                )
            })?;
            self.surface = reference;
            self.state = CodecState::Configured;
            Ok(())
        }
        pub fn start(&mut self) -> Result<(), CodecError> {
            if self.state != CodecState::Configured {
                return Err(CodecError::InvalidState);
            }
            status(unsafe { AMediaCodec_start(self.handle.as_ptr()) })?;
            self.state = CodecState::Started;
            Ok(())
        }
        /// Apply the platform video scaling policy before the decoder starts.
        /// NDK mode 1 preserves the source inside the surface, while mode 2
        /// crops to fill the surface. The call is deliberately limited to the
        /// two Android defined modes so malformed settings cannot reach JNI.
        pub fn set_video_scaling_mode(&mut self, mode: u32) -> Result<(), CodecError> {
            if self.state != CodecState::Configured || !(1..=2).contains(&mode) {
                return Err(CodecError::InvalidState);
            }
            match set_video_scaling_mode_symbol() {
                Some(set_scaling_mode) => {
                    status(unsafe { set_scaling_mode(self.handle.as_ptr(), mode) })
                }
                None => Ok(()),
            }
        }
        pub fn flush(&mut self) -> Result<(), CodecError> {
            if self.state != CodecState::Started {
                return Err(CodecError::InvalidState);
            }
            status(unsafe { AMediaCodec_flush(self.handle.as_ptr()) })
        }
        pub fn stop(&mut self) -> Result<(), CodecError> {
            if self.state != CodecState::Started {
                return Err(CodecError::InvalidState);
            }
            status(unsafe { AMediaCodec_stop(self.handle.as_ptr()) })?;
            self.state = CodecState::Created;
            self.surface.take();
            Ok(())
        }
        /// Timeout must be finite/nonnegative so cancellation can be observed by
        /// the caller between iterations. Returns false for TRY_AGAIN_LATER.
        pub fn queue_input(
            &mut self,
            data: &[u8],
            pts_us: u64,
            flags: u32,
            timeout_us: i64,
        ) -> Result<bool, CodecError> {
            if self.state != CodecState::Started {
                return Err(CodecError::InvalidState);
            }
            if !(0..=1_000_000).contains(&timeout_us) {
                return Err(CodecError::InvalidArgument);
            }
            let index = unsafe { AMediaCodec_dequeueInputBuffer(self.handle.as_ptr(), timeout_us) };
            if index == -1 {
                return Ok(false);
            }
            if index < 0 {
                return Err(CodecError::Media(index as i32));
            }
            let mut size = 0;
            let buffer = unsafe {
                AMediaCodec_getInputBuffer(self.handle.as_ptr(), index as usize, &mut size)
            };
            if buffer.is_null() || data.len() > size {
                // Release the reserved input index; callers must abandon this
                // generation after the error, since flush invalidates buffered work.
                self.flush()?;
                return Err(CodecError::InputTooLarge);
            }
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buffer, data.len()) };
            if let Err(error) = status(unsafe {
                AMediaCodec_queueInputBuffer(
                    self.handle.as_ptr(),
                    index as usize,
                    0,
                    data.len(),
                    pts_us,
                    flags,
                )
            }) {
                let _ = self.flush();
                return Err(error);
            }
            Ok(true)
        }
        pub fn dequeue_output(&mut self, timeout_us: i64) -> Result<OutputEvent<'_>, CodecError> {
            if self.state != CodecState::Started {
                return Err(CodecError::InvalidState);
            }
            if !(0..=1_000_000).contains(&timeout_us) {
                return Err(CodecError::InvalidArgument);
            }
            let mut info = BufferInfo::default();
            let index = unsafe {
                AMediaCodec_dequeueOutputBuffer(self.handle.as_ptr(), &mut info, timeout_us)
            };
            match index {
                -1 | -3 => Ok(OutputEvent::TryAgain),
                -2 => Ok(OutputEvent::FormatChanged(NativeFormat::from_owned(
                    unsafe { AMediaCodec_getOutputFormat(self.handle.as_ptr()) },
                )?)),
                index if index >= 0 => Ok(OutputEvent::Buffer(OutputBuffer {
                    decoder: self,
                    index: index as usize,
                    info,
                    released: false,
                })),
                other => Err(CodecError::Media(other as i32)),
            }
        }
    }
    impl Drop for NativeDecoder {
        fn drop(&mut self) {
            if self.state == CodecState::Started {
                let _ = unsafe { AMediaCodec_stop(self.handle.as_ptr()) };
            }
            unsafe { AMediaCodec_delete(self.handle.as_ptr()) };
            // Surface reference is dropped AFTER codec deletion.
        }
    }

    pub enum OutputEvent<'a> {
        TryAgain,
        FormatChanged(NativeFormat),
        Buffer(OutputBuffer<'a>),
    }
    pub struct OutputBuffer<'a> {
        decoder: &'a mut NativeDecoder,
        index: usize,
        pub info: BufferInfo,
        released: bool,
    }
    impl OutputBuffer<'_> {
        /// Snapshot the decoder's actual current format while this owner retains
        /// the lease. Useful after flush, which need not repeat FORMAT_CHANGED.
        pub fn output_format(&self) -> Result<NativeFormat, CodecError> {
            NativeFormat::from_owned(unsafe {
                AMediaCodec_getOutputFormat(self.decoder.handle.as_ptr())
            })
        }
        pub fn bytes(&self) -> Result<&[u8], CodecError> {
            if self.info.size == 0 {
                return Ok(&[]);
            }
            let mut capacity = 0;
            let data = unsafe {
                AMediaCodec_getOutputBuffer(self.decoder.handle.as_ptr(), self.index, &mut capacity)
            };
            let range = self
                .info
                .byte_range(capacity)
                .ok_or(CodecError::InvalidOutput)?;
            if data.is_null() || capacity > isize::MAX as usize {
                return Err(CodecError::InvalidOutput);
            }
            Ok(unsafe { std::slice::from_raw_parts(data.add(range.start), range.len()) })
        }
        pub fn release(mut self, render: bool) -> Result<(), CodecError> {
            self.released = true; // An attempted release is never retried by Drop.
            status(unsafe {
                AMediaCodec_releaseOutputBuffer(self.decoder.handle.as_ptr(), self.index, render)
            })
        }
    }
    impl Drop for OutputBuffer<'_> {
        fn drop(&mut self) {
            if !self.released {
                let _ = unsafe {
                    AMediaCodec_releaseOutputBuffer(self.decoder.handle.as_ptr(), self.index, false)
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn avcc_and_hvcc_become_android_parameter_set_csd() {
        let avcc = [
            1, 100, 0, 31, 255, 225, 0, 2, 0x67, 0x64, 1, 0, 2, 0x68, 0xee,
        ];
        let init = CodecInitialization::parse("video/avc", &avcc).unwrap();
        assert_eq!(init.nal_length_bytes, Some(4));
        assert_eq!(
            init.csd,
            vec![vec![0, 0, 0, 1, 0x67, 0x64], vec![0, 0, 0, 1, 0x68, 0xee]]
        );
        for end in 0..avcc.len() {
            if end != 0 {
                assert!(CodecInitialization::parse("video/avc", &avcc[..end]).is_err());
            }
        }
        let mut hvcc = vec![0; 23];
        hvcc[0] = 1;
        hvcc[21] = 3;
        hvcc[22] = 3;
        for kind in [32_u8, 33, 34] {
            hvcc.extend_from_slice(&[kind, 0, 1, 0, 2, kind << 1, 1]);
        }
        let init = CodecInitialization::parse("video/hevc", &hvcc).unwrap();
        assert_eq!(init.nal_length_bytes, Some(4));
        assert_eq!(
            init.csd[0],
            vec![0, 0, 0, 1, 64, 1, 0, 0, 0, 1, 66, 1, 0, 0, 0, 1, 68, 1]
        );
        assert!(CodecInitialization::parse("video/hevc", &hvcc[..hvcc.len() - 1]).is_err());
    }
    #[test]
    fn packet_annex_b_expansion_is_in_place_bounded_and_unambiguous() {
        let mut storage = [0_u8; 16];
        storage[..6].copy_from_slice(&[2, 0x65, 9, 2, 0x41, 8]);
        assert_eq!(
            CodecInitialization::annex_b(&mut storage, 6, Some(1)),
            Ok(12)
        );
        assert_eq!(&storage[..12], &[0, 0, 0, 1, 0x65, 9, 0, 0, 0, 1, 0x41, 8]);
        let mut ambiguous = vec![0x65; 260];
        ambiguous[..4].copy_from_slice(&256_u32.to_be_bytes());
        assert_eq!(
            CodecInitialization::annex_b(&mut ambiguous, 260, Some(4)),
            Ok(260)
        );
        assert_eq!(&ambiguous[..4], &[0, 0, 0, 1]);
        let mut small = [2, 0x65, 9];
        assert_eq!(
            CodecInitialization::annex_b(&mut small, 3, Some(1)),
            Err(CodecError::InputTooLarge)
        );
        assert_eq!(small, [2, 0x65, 9]);
        let mut malformed = [5, 0x65, 9];
        assert_eq!(
            CodecInitialization::annex_b(&mut malformed, 3, Some(1)),
            Err(CodecError::InvalidArgument)
        );
        assert_eq!(malformed, [5, 0x65, 9]);
    }
    #[test]
    fn audio_csd_uses_actual_config_and_opus_delay_units() {
        assert!(CodecInitialization::parse("audio/mp4a-latm", &[]).is_err());
        assert_eq!(
            CodecInitialization::parse("audio/mp4a-latm", &[0x12, 0x10])
                .unwrap()
                .csd,
            vec![vec![0x12, 0x10]]
        );
        let mut opus = b"OpusHead\x01\x02\0\0\x80\xbb\0\0\0\0\0".to_vec();
        opus[10..12].copy_from_slice(&312_u16.to_le_bytes());
        let init = CodecInitialization::parse("audio/opus", &opus).unwrap();
        assert_eq!(init.csd[1], 6_500_000_u64.to_le_bytes());
        assert_eq!(init.csd[2], 80_000_000_u64.to_le_bytes());
    }
    #[test]
    fn validates_codec_output_offsets_without_pointer_arithmetic() {
        let valid = BufferInfo {
            offset: 16,
            size: 32,
            ..BufferInfo::default()
        };
        assert_eq!(valid.byte_range(48), Some(16..48));
        assert_eq!(valid.byte_range(47), None);
        assert_eq!(
            BufferInfo {
                offset: -1,
                ..valid
            }
            .byte_range(48),
            None
        );
        assert_eq!(BufferInfo { size: -1, ..valid }.byte_range(48), None);
        assert_eq!(std::mem::size_of::<BufferInfo>(), 24);
    }
}
