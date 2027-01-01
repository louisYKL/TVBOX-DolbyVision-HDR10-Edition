//! File-backed NDK demuxer with owned descriptor and bounded caller-provided
//! sample storage. The extractor is used by one demux thread; it allocates no
//! per-sample Vec. Network-backed custom data-source integration is separate.

#[repr(i32)]
#[derive(Clone, Copy, Debug)]
pub enum SeekMode {
    PreviousSync = 0,
    NextSync = 1,
    ClosestSync = 2,
}

#[cfg(target_os = "android")]
pub mod android {
    use super::SeekMode;
    use crate::codec::{android::NativeFormat, CodecError};
    use crate::http_source::OwnedHttpDataSource;
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::fs::File;
    use std::marker::PhantomData;
    use std::os::fd::AsRawFd;
    use std::ptr::NonNull;

    #[link(name = "mediandk")]
    extern "C" {
        fn AMediaExtractor_new() -> *mut c_void;
        fn AMediaExtractor_delete(extractor: *mut c_void) -> i32;
        fn AMediaExtractor_setDataSourceFd(
            extractor: *mut c_void,
            fd: i32,
            offset: i64,
            length: i64,
        ) -> i32;
        fn AMediaExtractor_setDataSourceCustom(extractor: *mut c_void, source: *mut c_void) -> i32;
        fn AMediaExtractor_getTrackCount(extractor: *mut c_void) -> usize;
        fn AMediaExtractor_getTrackFormat(extractor: *mut c_void, track: usize) -> *mut c_void;
        fn AMediaExtractor_selectTrack(extractor: *mut c_void, track: usize) -> i32;
        fn AMediaExtractor_readSampleData(
            extractor: *mut c_void,
            buffer: *mut u8,
            capacity: usize,
        ) -> isize;
        fn AMediaExtractor_getSampleSize(extractor: *mut c_void) -> isize;
        fn AMediaExtractor_getSampleTrackIndex(extractor: *mut c_void) -> i32;
        fn AMediaExtractor_getSampleTime(extractor: *mut c_void) -> i64;
        fn AMediaExtractor_getSampleFlags(extractor: *mut c_void) -> u32;
        fn AMediaExtractor_advance(extractor: *mut c_void) -> bool;
        fn AMediaExtractor_seekTo(extractor: *mut c_void, position: i64, mode: i32) -> i32;
    }

    #[derive(Debug)]
    pub enum ExtractorError {
        File(std::io::Error),
        Codec(CodecError),
        InvalidRange,
        SampleTooLarge { required: usize, available: usize },
        InvalidSample,
        MissingDataSource,
        Media(i32),
    }
    impl From<CodecError> for ExtractorError {
        fn from(error: CodecError) -> Self {
            Self::Codec(error)
        }
    }
    fn status(code: i32) -> Result<(), ExtractorError> {
        if code == 0 {
            Ok(())
        } else {
            Err(ExtractorError::Media(code))
        }
    }

    pub struct NativeExtractor {
        handle: NonNull<c_void>,
        _file: Option<File>,
        _http: Option<OwnedHttpDataSource>,
        _not_sync: PhantomData<Cell<()>>,
    }
    unsafe impl Send for NativeExtractor {}
    impl NativeExtractor {
        pub fn from_file(file: File, offset: u64, length: u64) -> Result<Self, ExtractorError> {
            let file_len = file.metadata().map_err(ExtractorError::File)?.len();
            if length == 0
                || offset
                    .checked_add(length)
                    .filter(|end| *end <= file_len)
                    .is_none()
            {
                return Err(ExtractorError::InvalidRange);
            }
            let offset = i64::try_from(offset).map_err(|_| ExtractorError::InvalidRange)?;
            let length = i64::try_from(length).map_err(|_| ExtractorError::InvalidRange)?;
            let handle = NonNull::new(unsafe { AMediaExtractor_new() })
                .ok_or(ExtractorError::Codec(CodecError::CreateFailed))?;
            let extractor = Self {
                handle,
                _file: Some(file),
                _http: None,
                _not_sync: PhantomData,
            };
            let file = extractor
                ._file
                .as_ref()
                .ok_or(ExtractorError::MissingDataSource)?;
            status(unsafe {
                AMediaExtractor_setDataSourceFd(
                    extractor.handle.as_ptr(),
                    file.as_raw_fd(),
                    offset,
                    length,
                )
            })?;
            Ok(extractor)
        }
        /// Own the custom HTTP source for longer than the extractor. Drop deletes
        /// AMediaExtractor first; only then is AMediaDataSource/context released.
        pub fn from_http(source: OwnedHttpDataSource) -> Result<Self, ExtractorError> {
            let handle = NonNull::new(unsafe { AMediaExtractor_new() })
                .ok_or(ExtractorError::Codec(CodecError::CreateFailed))?;
            let extractor = Self {
                handle,
                _file: None,
                _http: Some(source),
                _not_sync: PhantomData,
            };
            let source = extractor
                ._http
                .as_ref()
                .ok_or(ExtractorError::MissingDataSource)?;
            status(unsafe {
                AMediaExtractor_setDataSourceCustom(extractor.handle.as_ptr(), source.as_ptr())
            })?;
            Ok(extractor)
        }

        pub fn track_count(&self) -> usize {
            unsafe { AMediaExtractor_getTrackCount(self.handle.as_ptr()) }
        }
        pub fn track_format(&self, track: usize) -> Result<NativeFormat, ExtractorError> {
            if track >= self.track_count() {
                return Err(ExtractorError::InvalidRange);
            }
            Ok(NativeFormat::from_owned(unsafe {
                AMediaExtractor_getTrackFormat(self.handle.as_ptr(), track)
            })?)
        }
        pub fn select_track(&mut self, track: usize) -> Result<(), ExtractorError> {
            if track >= self.track_count() {
                return Err(ExtractorError::InvalidRange);
            }
            status(unsafe { AMediaExtractor_selectTrack(self.handle.as_ptr(), track) })
        }
        pub fn sample_track(&self) -> Option<usize> {
            usize::try_from(unsafe { AMediaExtractor_getSampleTrackIndex(self.handle.as_ptr()) })
                .ok()
        }
        pub fn sample_time_us(&self) -> i64 {
            unsafe { AMediaExtractor_getSampleTime(self.handle.as_ptr()) }
        }
        pub fn sample_flags(&self) -> u32 {
            unsafe { AMediaExtractor_getSampleFlags(self.handle.as_ptr()) }
        }
        pub fn read_sample(&mut self, storage: &mut [u8]) -> Result<Option<usize>, ExtractorError> {
            let required = unsafe { AMediaExtractor_getSampleSize(self.handle.as_ptr()) };
            if required < 0 {
                return Ok(None);
            }
            let required = required as usize;
            if required > storage.len() {
                return Err(ExtractorError::SampleTooLarge {
                    required,
                    available: storage.len(),
                });
            }
            let read = unsafe {
                AMediaExtractor_readSampleData(
                    self.handle.as_ptr(),
                    storage.as_mut_ptr(),
                    storage.len(),
                )
            };
            let read = usize::try_from(read).map_err(|_| ExtractorError::InvalidSample)?;
            if read > storage.len() || read != required {
                return Err(ExtractorError::InvalidSample);
            }
            Ok(Some(read))
        }
        pub fn advance(&mut self) -> bool {
            unsafe { AMediaExtractor_advance(self.handle.as_ptr()) }
        }
        pub fn seek(&mut self, position_us: i64, mode: SeekMode) -> Result<(), ExtractorError> {
            if position_us < 0 {
                return Err(ExtractorError::InvalidRange);
            }
            status(unsafe {
                AMediaExtractor_seekTo(self.handle.as_ptr(), position_us, mode as i32)
            })
        }
    }
    impl Drop for NativeExtractor {
        fn drop(&mut self) {
            unsafe { AMediaExtractor_delete(self.handle.as_ptr()) };
        }
    }
}
