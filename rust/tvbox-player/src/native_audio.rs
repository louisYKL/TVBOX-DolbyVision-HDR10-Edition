//! Native PCM output using Android AAudio (no app Java AudioTrack bridge).
//!
//! The decoder produces PCM and this sink keeps the hot path in native code.
//! Compressed passthrough is deliberately negotiated by the Android host and
//! falls back to this PCM sink when no encoded output route is available.

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmFormat {
    I16 = 1,
    F32 = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioSpec {
    pub sample_rate: i32,
    pub channels: i32,
    pub format: PcmFormat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioError {
    InvalidSpec,
    InvalidBuffer,
    InvalidTimeout,
    OpenFailed,
    NegotiationChanged,
    Media(i32),
}

impl AudioSpec {
    pub fn frames_for_bytes(self, bytes: usize) -> Result<i32, AudioError> {
        if !(1..=8).contains(&self.channels) || !(8_000..=192_000).contains(&self.sample_rate) {
            return Err(AudioError::InvalidSpec);
        }
        let frame_bytes = self.channels as usize
            * match self.format {
                PcmFormat::I16 => 2,
                PcmFormat::F32 => 4,
            };
        if bytes % frame_bytes != 0 {
            return Err(AudioError::InvalidBuffer);
        }
        i32::try_from(bytes / frame_bytes).map_err(|_| AudioError::InvalidBuffer)
    }
}

#[cfg(target_os = "android")]
pub mod android {
    use super::{AudioError, AudioSpec, PcmFormat};
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::marker::PhantomData;
    use std::ptr::NonNull;
    #[link(name = "aaudio")]
    extern "C" {
        fn AAudio_createStreamBuilder(builder: *mut *mut c_void) -> i32;
        fn AAudioStreamBuilder_delete(builder: *mut c_void) -> i32;
        fn AAudioStreamBuilder_setDirection(builder: *mut c_void, direction: i32);
        fn AAudioStreamBuilder_setSharingMode(builder: *mut c_void, mode: i32);
        fn AAudioStreamBuilder_setPerformanceMode(builder: *mut c_void, mode: i32);
        fn AAudioStreamBuilder_setFormat(builder: *mut c_void, format: i32);
        fn AAudioStreamBuilder_setChannelCount(builder: *mut c_void, channels: i32);
        fn AAudioStreamBuilder_setSampleRate(builder: *mut c_void, rate: i32);
        fn AAudioStreamBuilder_openStream(builder: *mut c_void, stream: *mut *mut c_void) -> i32;
        fn AAudioStream_close(stream: *mut c_void) -> i32;
        fn AAudioStream_requestStart(stream: *mut c_void) -> i32;
        fn AAudioStream_requestStop(stream: *mut c_void) -> i32;
        fn AAudioStream_requestPause(stream: *mut c_void) -> i32;
        fn AAudioStream_getState(stream: *mut c_void) -> i32;
        fn AAudioStream_waitForStateChange(
            stream: *mut c_void,
            input_state: i32,
            next_state: *mut i32,
            timeout_ns: i64,
        ) -> i32;
        fn AAudioStream_getFramesWritten(stream: *mut c_void) -> i64;
        fn AAudioStream_getFramesRead(stream: *mut c_void) -> i64;
        fn AAudioStream_write(
            stream: *mut c_void,
            data: *const c_void,
            frames: i32,
            timeout_ns: i64,
        ) -> i32;
        fn AAudioStream_getSampleRate(stream: *mut c_void) -> i32;
        fn AAudioStream_getChannelCount(stream: *mut c_void) -> i32;
        fn AAudioStream_getFormat(stream: *mut c_void) -> i32;
    }
    fn status(code: i32) -> Result<(), AudioError> {
        if code == 0 {
            Ok(())
        } else {
            Err(AudioError::Media(code))
        }
    }
    struct Builder(NonNull<c_void>);
    impl Drop for Builder {
        fn drop(&mut self) {
            unsafe { AAudioStreamBuilder_delete(self.0.as_ptr()) };
        }
    }
    pub struct NativeAudio {
        stream: NonNull<c_void>,
        spec: AudioSpec,
        started: bool,
        _not_sync: PhantomData<Cell<()>>,
    }
    // Blocking mode only, with no callbacks: the stream can move to the audio thread.
    unsafe impl Send for NativeAudio {}
    impl NativeAudio {
        pub fn spec(&self) -> AudioSpec {
            self.spec
        }
        pub fn is_started(&self) -> bool {
            self.started
        }
        pub fn open(spec: AudioSpec) -> Result<Self, AudioError> {
            spec.frames_for_bytes(0)?;
            let mut builder = std::ptr::null_mut();
            status(unsafe { AAudio_createStreamBuilder(&mut builder) })?;
            let builder = Builder(NonNull::new(builder).ok_or(AudioError::OpenFailed)?);
            unsafe {
                AAudioStreamBuilder_setDirection(builder.0.as_ptr(), 0);
                AAudioStreamBuilder_setSharingMode(builder.0.as_ptr(), 1);
                // AAUDIO_PERFORMANCE_MODE_LOW_LATENCY.  The call is available
                // on every API level that provides AAudio.  AAudio may still
                // choose a shared path when an exclusive low latency stream
                // is unavailable, while preserving the requested format.
                AAudioStreamBuilder_setPerformanceMode(builder.0.as_ptr(), 12);
                AAudioStreamBuilder_setFormat(builder.0.as_ptr(), spec.format as i32);
                AAudioStreamBuilder_setChannelCount(builder.0.as_ptr(), spec.channels);
                AAudioStreamBuilder_setSampleRate(builder.0.as_ptr(), spec.sample_rate);
            }
            let mut stream = std::ptr::null_mut();
            status(unsafe { AAudioStreamBuilder_openStream(builder.0.as_ptr(), &mut stream) })?;
            let output = Self {
                stream: NonNull::new(stream).ok_or(AudioError::OpenFailed)?,
                spec,
                started: false,
                _not_sync: PhantomData,
            };
            // Reject silent format/channel changes instead of interpreting PCM with
            // a different frame size or playing at the wrong sample rate.
            if unsafe { AAudioStream_getFormat(output.stream.as_ptr()) } != spec.format as i32
                || unsafe { AAudioStream_getChannelCount(output.stream.as_ptr()) } != spec.channels
                || unsafe { AAudioStream_getSampleRate(output.stream.as_ptr()) } != spec.sample_rate
            {
                return Err(AudioError::NegotiationChanged);
            }
            Ok(output)
        }
        pub fn start(&mut self) -> Result<(), AudioError> {
            if !self.started {
                status(unsafe { AAudioStream_requestStart(self.stream.as_ptr()) })?;
                self.started = true;
            }
            Ok(())
        }
        pub fn stop(&mut self) -> Result<(), AudioError> {
            if self.started {
                status(unsafe { AAudioStream_requestStop(self.stream.as_ptr()) })?;
                self.started = false;
            }
            Ok(())
        }
        /// Request pause without discarding queued PCM. Poll with a finite timeout
        /// before resuming; AAudio state changes are asynchronous.
        pub fn pause(&mut self, timeout_ns: i64) -> Result<bool, AudioError> {
            if !(0..=1_000_000_000).contains(&timeout_ns) {
                return Err(AudioError::InvalidTimeout);
            }
            let mut state = unsafe { AAudioStream_getState(self.stream.as_ptr()) };
            if self.started && state == 3 {
                // requestStart is asynchronous. Do not issue requestPause while
                // STARTING; advance the client state with one bounded wait.
                let mut next = state;
                let result = unsafe {
                    AAudioStream_waitForStateChange(
                        self.stream.as_ptr(),
                        state,
                        &mut next,
                        timeout_ns,
                    )
                };
                if result != 0 && result != -885 {
                    return Err(AudioError::Media(result));
                }
                if next == 3 {
                    return Ok(false);
                }
                state = next;
                if state == 4 {
                    status(unsafe { AAudioStream_requestPause(self.stream.as_ptr()) })?;
                    self.started = false;
                    return Ok(false); // Poll PAUSING/PAUSED on the next iteration.
                }
            }
            if self.started {
                status(unsafe { AAudioStream_requestPause(self.stream.as_ptr()) })?;
                self.started = false;
                state = unsafe { AAudioStream_getState(self.stream.as_ptr()) };
            }
            if matches!(state, 2 | 6 | 8 | 10) {
                return Ok(true);
            }
            let mut next = state;
            let result = unsafe {
                AAudioStream_waitForStateChange(self.stream.as_ptr(), state, &mut next, timeout_ns)
            };
            // AAUDIO_ERROR_TIMEOUT is expected during finite state polling.
            if result != 0 && result != -885 {
                return Err(AudioError::Media(result));
            }
            Ok(matches!(next, 2 | 6 | 8 | 10))
        }
        /// Hardware-consumed frames, not merely bytes accepted by write().
        pub fn pending_frames(&self) -> Result<i64, AudioError> {
            let written = unsafe { AAudioStream_getFramesWritten(self.stream.as_ptr()) };
            let read = unsafe { AAudioStream_getFramesRead(self.stream.as_ptr()) };
            if written < 0 || read < 0 {
                return Err(AudioError::InvalidBuffer);
            }
            Ok(written.saturating_sub(read).max(0))
        }
        pub fn write_i16(&mut self, samples: &[i16], timeout_ns: i64) -> Result<usize, AudioError> {
            if self.spec.format != PcmFormat::I16 {
                return Err(AudioError::InvalidBuffer);
            }
            self.write(
                samples.as_ptr().cast(),
                samples
                    .len()
                    .checked_mul(2)
                    .ok_or(AudioError::InvalidBuffer)?,
                timeout_ns,
            )
        }
        pub fn write_f32(&mut self, samples: &[f32], timeout_ns: i64) -> Result<usize, AudioError> {
            if self.spec.format != PcmFormat::F32 {
                return Err(AudioError::InvalidBuffer);
            }
            self.write(
                samples.as_ptr().cast(),
                samples
                    .len()
                    .checked_mul(4)
                    .ok_or(AudioError::InvalidBuffer)?,
                timeout_ns,
            )
        }
        fn write(
            &mut self,
            samples: *const c_void,
            bytes: usize,
            timeout_ns: i64,
        ) -> Result<usize, AudioError> {
            if !(0..=1_000_000_000).contains(&timeout_ns) {
                return Err(AudioError::InvalidTimeout);
            }
            let frames = self.spec.frames_for_bytes(bytes)?;
            if frames == 0 {
                return Ok(0);
            }
            let written =
                unsafe { AAudioStream_write(self.stream.as_ptr(), samples, frames, timeout_ns) };
            if written < 0 {
                return Err(AudioError::Media(written));
            }
            if written > frames {
                return Err(AudioError::InvalidBuffer);
            }
            Ok(written as usize)
        }
    }
    impl Drop for NativeAudio {
        fn drop(&mut self) {
            let _ = self.stop();
            unsafe { AAudioStream_close(self.stream.as_ptr()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pcm_frame_counts_reject_partial_frames_and_overflow() {
        for channels in 1..=8 {
            for (format, bytes_per_sample) in [(PcmFormat::I16, 2), (PcmFormat::F32, 4)] {
                let spec = AudioSpec {
                    channels,
                    sample_rate: 48_000,
                    format,
                };
                let frame_bytes = channels as usize * bytes_per_sample;
                assert_eq!(spec.frames_for_bytes(frame_bytes * 123), Ok(123));
                assert_eq!(
                    spec.frames_for_bytes(frame_bytes - 1),
                    Err(AudioError::InvalidBuffer)
                );
                assert!(spec.frames_for_bytes(usize::MAX).is_err());
            }
        }
        assert_eq!(
            AudioSpec {
                channels: 0,
                sample_rate: 48_000,
                format: PcmFormat::I16
            }
            .frames_for_bytes(0),
            Err(AudioError::InvalidSpec)
        );
    }
}
